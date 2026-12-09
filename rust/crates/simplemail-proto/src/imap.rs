use std::{collections::HashSet, sync::Arc};

use async_imap::{Client, Session, types::NameAttribute};
use base64::{Engine, engine::general_purpose::STANDARD_NO_PAD};
use futures_util::TryStreamExt;
use mail_parser::MessageParser;
use simplemail_core::{Endpoint, Folder, HEADER_LIMIT, Header, TlsMode};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::{net::TcpStream, time::timeout};
use tokio_rustls::{client::TlsStream, rustls::ClientConfig};

use crate::{
    Result,
    transport::{self, Proxy, TIMEOUT},
};

mod provider;
pub(crate) use provider::ImapPool;
pub use provider::ImapProvider;

const HEADER_QUERY: &str = "(UID BODY.PEEK[HEADER.FIELDS (MESSAGE-ID SUBJECT FROM DATE)])";

pub async fn connect(
    endpoint: &Endpoint,
    proxy: &Proxy,
    login: &str,
    password: &str,
    send_id: bool,
    tls: Arc<ClientConfig>,
) -> Result<Session<TlsStream<TcpStream>>> {
    timeout(TIMEOUT, async {
        let mut stream = transport::connect_stream(&endpoint.host, endpoint.port, proxy).await?;
        socket2::SockRef::from(&stream).set_tcp_keepalive(
            &socket2::TcpKeepalive::new().with_time(std::time::Duration::from_secs(60)),
        )?;
        let starttls = endpoint.tls == TlsMode::StartTls;
        if starttls {
            let mut client = Client::new(stream);
            if client.read_response().await?.is_none() {
                return Err("IMAP server disconnected before greeting".into());
            }
            client.run_command_and_check_ok("STARTTLS", None).await?;
            // Discard any data buffered before TLS. The peer cannot send a TLS response before ClientHello.
            stream = client.into_inner();
        }
        let mut client = Client::new(transport::upgrade_tls(stream, &endpoint.host, tls).await?);
        if !starttls && client.read_response().await?.is_none() {
            return Err("IMAP server disconnected before greeting".into());
        }
        login_and_identify(client, login, password, send_id).await
    })
    .await?
}

async fn login_and_identify<T: AsyncRead + AsyncWrite + std::fmt::Debug + Unpin + Send>(
    client: Client<T>,
    login: &str,
    password: &str,
    send_id: bool,
) -> Result<Session<T>> {
    let mut session = client
        .login(login, password)
        .await
        .map_err(|(error, _)| match error {
            async_imap::error::Error::No(_) | async_imap::error::Error::Bad(_) => {
                "IMAP login rejected; check IMAP access and your app password"
            }
            _ => "IMAP login failed; check the network and account settings",
        })?;
    if send_id {
        session
            .id([
                ("name", Some("SimpleMail")),
                ("version", Some("1.0")),
                ("vendor", Some("SimpleMail")),
            ])
            .await?;
    }
    Ok(session)
}

pub async fn folders(session: &mut Session<TlsStream<TcpStream>>) -> Result<Vec<Folder>> {
    let mut names = session.list(None, Some("*")).await?;
    let mut folders = Vec::new();
    while let Some(name) = names.try_next().await? {
        if !name.attributes().contains(&NameAttribute::NoSelect) {
            folders.push(Folder {
                id: name.name().into(),
                name: display_name(name.name()).unwrap_or_else(|| name.name().into()),
            });
        }
    }
    Ok(folders)
}

pub async fn headers(
    session: &mut Session<TlsStream<TcpStream>>,
    folder: &str,
) -> Result<Vec<Header>> {
    let mailbox = session.examine(folder).await?;
    if mailbox.exists == 0 {
        return Ok(Vec::new());
    }
    let start = mailbox.exists.saturating_sub(HEADER_LIMIT - 1).max(1);
    let end = mailbox.exists;
    let mut fetched = session
        .fetch(format!("{start}:{end}"), HEADER_QUERY)
        .await?;
    let mut headers = Vec::new();
    let parser = MessageParser::default();
    while let Some(item) = fetched.try_next().await? {
        let (Some(uid), Some(header)) = (item.uid, item.header()) else {
            continue;
        };
        if let Some(mail) = parser.parse_headers(header) {
            headers.push((
                item.message,
                Header {
                    id: uid.to_string(),
                    message_id: mail.message_id().unwrap_or_default().into(),
                    subject: mail.subject().unwrap_or_default().into(),
                    from: mail
                        .from()
                        .and_then(|from| from.first())
                        .and_then(|from| from.address())
                        .unwrap_or_default()
                        .into(),
                    date: mail
                        .date()
                        .map(|date| date.to_rfc3339())
                        .unwrap_or_default(),
                },
            ));
        }
    }
    headers.sort_unstable_by_key(|(sequence, _)| std::cmp::Reverse(*sequence));
    Ok(headers.into_iter().map(|(_, header)| header).collect())
}

pub async fn sent_folder(session: &mut Session<TlsStream<TcpStream>>) -> Result<String> {
    let mut names = session.list(None, Some("*")).await?;
    let mut named = None;
    let mut special_use = None;
    while let Some(name) = names.try_next().await? {
        if name.attributes().contains(&NameAttribute::NoSelect) {
            continue;
        }
        if name.attributes().contains(&NameAttribute::Sent) {
            special_use = Some(name.name().to_owned());
        } else if matches!(
            display_name(
                name.name()
                    .rsplit(name.delimiter().unwrap_or("/"))
                    .next()
                    .unwrap_or_default()
            )
            .unwrap_or_default()
            .to_ascii_lowercase()
            .as_str(),
            "sent" | "sent mail" | "sent messages" | "sent items" | "已发送" | "已发送邮件"
        ) {
            named.get_or_insert_with(|| name.name().to_owned());
        }
    }
    special_use.or(named).ok_or_else(|| {
        "no Sent mailbox found; create or enable it on the server before sending".into()
    })
}

#[derive(Clone, Copy)]
pub(crate) enum SentSubject<'a> {
    Unique(&'a str),
    After(&'a str, u32, u32),
    Unavailable,
}

pub(crate) async fn sent_copies(
    session: &mut Session<TlsStream<TcpStream>>,
    folder: &str,
    message_id: &str,
    subject: Option<SentSubject<'_>>,
) -> Result<u32> {
    let mailbox = session.examine(folder).await?;
    let mut matches: HashSet<_> = provider::search_rfc_matches(session, message_id)
        .await?
        .into_iter()
        .collect();
    let subject = match subject {
        Some(SentSubject::Unique(subject)) => Some((subject, 0)),
        Some(SentSubject::After(subject, validity, next_uid))
            if mailbox.uid_validity == Some(validity) =>
        {
            Some((subject, next_uid))
        }
        _ => None,
    };
    if let Some((subject, min_uid)) = subject
        && mailbox.exists > 0
    {
        // shortcut: read the newest 50 Sent headers; expand the window if other clients can fill it during one probe.
        let start = mailbox.exists.saturating_sub(HEADER_LIMIT - 1).max(1);
        let mut fetched = session
            .fetch(
                format!("{start}:{}", mailbox.exists),
                "(UID BODY.PEEK[HEADER.FIELDS (SUBJECT)])",
            )
            .await?;
        let parser = MessageParser::default();
        while let Some(item) = fetched.try_next().await? {
            if let (Some(uid), Some(header)) = (item.uid, item.header())
                && uid >= min_uid
                && let Some(message) = parser.parse_headers(header)
                && message.subject() == Some(subject)
            {
                matches.insert(uid);
            }
        }
    }
    Ok(matches.len().try_into()?)
}

// Mailboxes retain their wire names for commands; display the decoded RFC 3501 name.
fn display_name(mut wire_name: &str) -> Option<String> {
    let mut name = String::new();
    while let Some((plain, tail)) = wire_name.split_once('&') {
        name.push_str(plain);
        let (encoded, rest) = tail.split_once('-')?;
        if encoded.is_empty() {
            name.push('&');
        } else {
            let bytes = STANDARD_NO_PAD.decode(encoded.replace(',', "/")).ok()?;
            let (pairs, remainder) = bytes.as_chunks::<2>();
            if !remainder.is_empty() {
                return None;
            }
            name.push_str(
                &String::from_utf16(
                    &pairs
                        .iter()
                        .copied()
                        .map(u16::from_be_bytes)
                        .collect::<Vec<_>>(),
                )
                .ok()?,
            );
        }
        wire_name = rest;
    }
    name.push_str(wire_name);
    Some(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    #[test]
    fn display_name_rejects_incomplete_utf16_code_units() {
        assert_eq!(
            display_name("Archive/&ZeVnLIqe-").as_deref(),
            Some("Archive/日本語")
        );
        assert_eq!(display_name("Archive/&AEEA-"), None);
    }

    #[tokio::test]
    async fn netease_id_is_sent_after_login_before_select() -> Result<()> {
        timeout(std::time::Duration::from_secs(2), async {
            let (client, server) = tokio::io::duplex(2048);
            let server = tokio::spawn(async move {
                let mut server = BufReader::new(server);
                for (command, response) in [
                    ("LOGIN ", ""),
                    ("ID (\"name\" \"SimpleMail\" \"version\" \"1.0\" \"vendor\" \"SimpleMail\")", "* ID NIL\r\n"),
                    ("SELECT ", "* 0 EXISTS\r\n"),
                ] {
                    let mut line = String::new();
                    server.read_line(&mut line).await.unwrap();
                    let (tag, sent) = line.split_once(' ').unwrap();
                    assert!(sent.starts_with(command), "expected {command}");
                    server.write_all(format!("{response}{tag} OK complete\r\n").as_bytes()).await.unwrap();
                }
            });
            let mut session = login_and_identify(Client::new(client), "test@example.test", "dummy", true).await?;
            session.select("INBOX").await?;
            server.await?;
            Ok(())
        }).await?
    }
}
