use std::{
    io,
    net::SocketAddr,
    pin::Pin,
    task::{Context, Poll},
};

use lettre::transport::smtp::{
    client::{AsyncSmtpConnection, AsyncTokioStream, TlsParameters},
    extension::ClientId,
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::TcpStream,
};
use tokio_rustls::client::TlsStream;

use crate::{
    Result,
    transport::{self, Proxy, TIMEOUT},
};

// lettre accepts TcpStream directly, and needs peer_addr for a pre-encrypted stream.
#[derive(Debug)]
struct ImplicitTls(TlsStream<TcpStream>);

impl AsyncRead for ImplicitTls {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_read(cx, buf)
    }
}

impl AsyncWrite for ImplicitTls {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

impl AsyncTokioStream for ImplicitTls {
    fn peer_addr(&self) -> io::Result<SocketAddr> {
        self.0.get_ref().0.peer_addr()
    }
}

pub async fn connect(
    host: &str,
    port: u16,
    starttls: bool,
    proxy: &Proxy,
) -> Result<AsyncSmtpConnection> {
    connect_with_ca(host, port, starttls, proxy, None).await
}

pub async fn connect_with_ca(
    host: &str,
    port: u16,
    starttls: bool,
    proxy: &Proxy,
    ca_pem: Option<&[u8]>,
) -> Result<AsyncSmtpConnection> {
    tokio::time::timeout(TIMEOUT, async {
        let tcp = transport::connect_stream(host, port, proxy).await?;
        let hello = ClientId::Domain("localhost".into());
        if starttls {
            let mut parameters = TlsParameters::builder(host.to_owned());
            if let Some(pem) = ca_pem {
                parameters = parameters.add_root_certificate(
                    lettre::transport::smtp::client::Certificate::from_pem(pem)?,
                );
            }
            let mut connection =
                AsyncSmtpConnection::connect_with_transport(Box::new(tcp), &hello).await?;
            connection
                .starttls(parameters.build_rustls()?, &hello)
                .await?;
            if !connection.is_encrypted() {
                return Err("SMTP STARTTLS did not encrypt the connection".into());
            }
            Ok(connection)
        } else {
            let tls = transport::upgrade_tls(tcp, host, transport::tls_config()).await?;
            Ok(
                AsyncSmtpConnection::connect_with_transport(Box::new(ImplicitTls(tls)), &hello)
                    .await?,
            )
        }
    })
    .await?
}
