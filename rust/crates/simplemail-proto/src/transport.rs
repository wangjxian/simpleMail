use std::{
    io,
    net::IpAddr,
    sync::{Arc, OnceLock},
    time::Duration,
};

use base64::{Engine, engine::general_purpose::STANDARD};
use reqwest::Url;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};
use tokio_rustls::{
    TlsConnector,
    client::TlsStream,
    rustls::{self, pki_types::ServerName},
};
use tokio_socks::tcp::Socks5Stream;

use crate::Result;

pub const TIMEOUT: Duration = Duration::from_secs(30);
pub(crate) const BULK_TIMEOUT: Duration = Duration::from_secs(15 * 60);

#[derive(Clone, Default, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Proxy {
    #[default]
    Direct,
    Socks5 {
        host: String,
        port: u16,
        #[serde(skip)]
        credentials: Option<(String, String)>,
    },
    HttpConnect {
        host: String,
        port: u16,
        #[serde(skip)]
        credentials: Option<(String, String)>,
    },
}

fn authority(host: &str, port: u16) -> String {
    if matches!(host.parse::<IpAddr>(), Ok(IpAddr::V6(_))) {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

fn validate_host(host: &str, port: u16) -> Result<()> {
    if port == 0
        || host.is_empty()
        || (!host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b))
            && host.parse::<IpAddr>().is_err())
    {
        return Err("invalid host or port".into());
    }
    Ok(())
}

pub fn valid_mail_server(host: &str, port: u16) -> bool {
    if validate_host(host, port).is_err() {
        return false;
    }
    if host.parse::<IpAddr>().is_ok() {
        return true;
    }
    let name = host.strip_suffix('.').unwrap_or(host);
    name.len() <= 253
        && name.bytes().any(|b| b.is_ascii_alphabetic())
        && name.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

pub async fn connect_stream(host: &str, port: u16, proxy: &Proxy) -> Result<TcpStream> {
    validate_host(host, port)?;
    tokio::time::timeout(TIMEOUT, async {
        let stream = match proxy {
            Proxy::Direct => TcpStream::connect((host, port)).await?,
            Proxy::Socks5 {
                host: proxy_host,
                port: proxy_port,
                credentials,
            } => {
                let socket = TcpStream::connect((proxy_host.as_str(), *proxy_port)).await?;
                let target = (host, port);
                match credentials {
                    Some((user, password)) => {
                        Socks5Stream::connect_with_password_and_socket(
                            socket, target, user, password,
                        )
                        .await?
                    }
                    None => Socks5Stream::connect_with_socket(socket, target).await?,
                }
                .into_inner()
            }
            Proxy::HttpConnect {
                host: proxy_host,
                port: proxy_port,
                credentials,
            } => {
                let mut stream = TcpStream::connect((proxy_host.as_str(), *proxy_port)).await?;
                let target = authority(host, port);
                let mut request = format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n");
                if let Some((user, password)) = credentials {
                    let basic = STANDARD.encode(format!("{user}:{password}"));
                    request.push_str(&format!("Proxy-Authorization: Basic {basic}\r\n"));
                }
                request.push_str("\r\n");
                stream.write_all(request.as_bytes()).await?;
                // Leave any SMTP/IMAP greeting in the socket for the protocol client.
                let mut head = Vec::new();
                while !head.ends_with(b"\r\n\r\n") {
                    if head.len() == 16 * 1024 {
                        return Err("HTTP CONNECT response is too large".into());
                    }
                    head.push(stream.read_u8().await?);
                }
                let line = head.split(|&b| b == b'\r').next().unwrap_or_default();
                if !(line.starts_with(b"HTTP/1.0 ") || line.starts_with(b"HTTP/1.1 "))
                    || !matches!(line.get(9..12), Some([b'2', b'0'..=b'9', b'0'..=b'9']))
                    || !matches!(line.get(12), None | Some(b' '))
                {
                    return Err(
                        "HTTP CONNECT refused the tunnel (check proxy and credentials)".into(),
                    );
                }
                stream
            }
        };
        Ok::<_, crate::Error>(stream)
    })
    .await?
}

pub fn tls_config() -> Arc<rustls::ClientConfig> {
    static CONFIG: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    CONFIG
        .get_or_init(|| {
            let roots =
                rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            Arc::new(
                rustls::ClientConfig::builder()
                    .with_root_certificates(roots)
                    .with_no_client_auth(),
            )
        })
        .clone()
}

pub async fn upgrade_tls(
    stream: TcpStream,
    host: &str,
    config: Arc<rustls::ClientConfig>,
) -> Result<TlsStream<TcpStream>> {
    let name = ServerName::try_from(host.to_owned())?;
    Ok(tokio::time::timeout(TIMEOUT, TlsConnector::from(config).connect(name, stream)).await??)
}

impl Proxy {
    pub fn from_url(value: &str) -> Result<Self> {
        if value.is_empty() || value == "direct" {
            return Ok(Self::Direct);
        }
        let url = Url::parse(value).map_err(|_| "invalid proxy URL")?;
        if !matches!(url.path(), "" | "/") || url.query().is_some() || url.fragment().is_some() {
            return Err("proxy URL must contain only host and port".into());
        }
        if url.password().is_some() || !url.username().is_empty() {
            return Err("supply proxy credentials separately".into());
        }
        let host = url
            .host_str()
            .ok_or("proxy host is required")?
            .trim_matches(['[', ']'])
            .to_owned();
        let port = url
            .port_or_known_default()
            .ok_or("proxy port is required")?;
        validate_host(&host, port)?;
        match url.scheme() {
            "socks5" | "socks5h" => Ok(Self::Socks5 {
                host,
                port,
                credentials: None,
            }),
            "http" => Ok(Self::HttpConnect {
                host,
                port,
                credentials: None,
            }),
            _ => Err("use direct, socks5://, or http:// for an explicit proxy".into()),
        }
    }

    pub fn http_client(&self) -> Result<reqwest::Client> {
        self.http_client_with_timeout(TIMEOUT)
    }

    pub fn http_client_with_timeout(&self, timeout: Duration) -> Result<reqwest::Client> {
        // reqwest uses the rustls process provider when built with rustls-no-provider.
        let _ = tls_config();
        let builder = reqwest::Client::builder()
            .no_proxy()
            .timeout(timeout)
            .connect_timeout(TIMEOUT)
            .read_timeout(timeout)
            .redirect(reqwest::redirect::Policy::none());
        let (scheme, host, port, credentials) = match self {
            Self::Direct => return Ok(builder.build()?),
            Self::Socks5 {
                host,
                port,
                credentials,
            } => ("socks5h", host, port, credentials),
            Self::HttpConnect {
                host,
                port,
                credentials,
            } => ("http", host, port, credentials),
        };
        validate_host(host, *port)?;
        let mut url = Url::parse(&format!("{scheme}://{}", authority(host, *port)))?;
        if let Some((user, password)) = credentials {
            url.set_username(user)
                .map_err(|_| io::Error::other("invalid proxy username"))?;
            url.set_password(Some(password))
                .map_err(|_| io::Error::other("invalid proxy password"))?;
        }
        Ok(builder.proxy(reqwest::Proxy::all(url)?).build()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn direct_preserves_server_greeting() -> Result<()> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let server = tokio::spawn(async move {
            let (mut tcp, _) = listener.accept().await?;
            tcp.write_all(b"220 ready\r\n").await
        });
        let mut tcp = connect_stream("127.0.0.1", port, &Proxy::Direct).await?;
        let mut reply = [0; 11];
        tcp.read_exact(&mut reply).await?;
        assert_eq!(&reply, b"220 ready\r\n");
        server.await??;
        Ok(())
    }

    #[tokio::test]
    async fn socks_delegates_dns_and_leaves_stream_open() -> Result<()> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let server = tokio::spawn(async move {
            let (mut tcp, _) = listener.accept().await?;
            let mut greeting = [0; 3];
            tcp.read_exact(&mut greeting).await?;
            assert_eq!(greeting, [5, 1, 0]);
            tcp.write_all(&[5, 0]).await?;
            let mut request = [0; 5];
            tcp.read_exact(&mut request).await?;
            assert_eq!(request, [5, 1, 0, 3, 12]);
            let mut host = [0; 12];
            tcp.read_exact(&mut host).await?;
            assert_eq!(&host, b"example.test");
            assert_eq!(tcp.read_u16().await?, 587);
            tcp.write_all(b"\x05\x00\x00\x01\x7f\x00\x00\x01\x00\x00ready")
                .await
        });
        let proxy = Proxy::Socks5 {
            host: "127.0.0.1".into(),
            port,
            credentials: None,
        };
        let mut tcp = connect_stream("example.test", 587, &proxy).await?;
        let mut reply = [0; 5];
        tcp.read_exact(&mut reply).await?;
        assert_eq!(&reply, b"ready");
        server.await??;
        Ok(())
    }

    #[tokio::test]
    async fn connect_sends_basic_auth_and_preserves_tunnel_bytes() -> Result<()> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let server = tokio::spawn(async move {
            let (mut tcp, _) = listener.accept().await?;
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") && head.len() < 1024 {
                head.push(tcp.read_u8().await?);
            }
            assert_eq!(&head, b"CONNECT example.test:587 HTTP/1.1\r\nHost: example.test:587\r\nProxy-Authorization: Basic dTpw\r\n\r\n");
            tcp.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n220 ready\r\n")
                .await
        });
        let proxy = Proxy::HttpConnect {
            host: "127.0.0.1".into(),
            port,
            credentials: Some(("u".into(), "p".into())),
        };
        let mut tcp = connect_stream("example.test", 587, &proxy).await?;
        let mut reply = [0; 11];
        tcp.read_exact(&mut reply).await?;
        assert_eq!(&reply, b"220 ready\r\n");
        server.await??;
        Ok(())
    }
}
