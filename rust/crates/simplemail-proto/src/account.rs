use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use lettre::{
    Address, Message,
    message::{Mailbox, header::Subject},
    transport::smtp::{
        authentication::{Credentials, Mechanism},
        client::AsyncSmtpConnection,
    },
};
use simplemail_core::{Endpoint, Folder, Header, SentReceipt};
use tokio::{
    sync::{Mutex, Semaphore},
    time::{sleep, timeout},
};
use tokio_rustls::rustls::ClientConfig;

use crate::{
    Result, imap,
    profiles::Profile,
    smtp,
    transport::{self, Proxy, TIMEOUT},
};

pub struct DirectConfig {
    pub email: String,
    pub sender_name: String,
    pub imap_login: String,
    pub password: String,
    pub imap: Endpoint,
    pub smtp: Endpoint,
    pub imap_id: bool,
    pub sent_subject_fallback: bool,
    pub imap_proxy: Proxy,
    pub smtp_proxy: Proxy,
}

impl DirectConfig {
    pub fn preset(profile: &Profile, email: String, password: String, proxy: Proxy) -> Self {
        let imap_login = if profile.id == "icloud" {
            email.split('@').next().unwrap_or_default().to_owned()
        } else {
            email.clone()
        };
        Self {
            email,
            sender_name: String::new(),
            imap_login,
            password,
            imap: profile.imap(),
            smtp: profile.smtp(),
            imap_id: profile.imap_id,
            sent_subject_fallback: profile.id == "qq",
            imap_proxy: proxy.clone(),
            smtp_proxy: proxy,
        }
    }
}

pub struct AccountBudget {
    connections: Semaphore,
    sent_autosave: Mutex<Option<bool>>,
}

impl AccountBudget {
    pub fn new(limit: usize) -> Self {
        Self {
            connections: Semaphore::new(limit),
            sent_autosave: Mutex::new(None),
        }
    }
}

pub struct DirectAccount {
    config: DirectConfig,
    budget: Arc<AccountBudget>,
    tls: Arc<ClientConfig>,
    ca_pem: Option<Vec<u8>>,
}

impl DirectAccount {
    pub fn new(config: DirectConfig, budget: Arc<AccountBudget>) -> Result<Self> {
        config
            .email
            .parse::<Address>()
            .map_err(|_| "invalid email address")?;
        if config.password.is_empty() {
            return Err("app password is required".into());
        }
        Ok(Self {
            config,
            budget,
            tls: transport::tls_config(),
            ca_pem: None,
        })
    }

    #[cfg(test)]
    fn with_test_ca(mut self, pem: Vec<u8>) -> Self {
        use tokio_rustls::rustls::{
            RootCertStore,
            pki_types::{CertificateDer, pem::PemObject},
        };
        let mut roots = RootCertStore::empty();
        roots
            .add(CertificateDer::from_pem_slice(&pem).unwrap())
            .unwrap();
        self.tls = Arc::new(
            ClientConfig::builder()
                .with_root_certificates(roots)
                .with_no_client_auth(),
        );
        self.ca_pem = Some(pem);
        self
    }

    async fn imap(
        &self,
    ) -> Result<async_imap::Session<tokio_rustls::client::TlsStream<tokio::net::TcpStream>>> {
        let c = &self.config;
        imap::connect(
            &c.imap,
            &c.imap_proxy,
            &c.imap_login,
            &c.password,
            c.imap_id,
            self.tls.clone(),
        )
        .await
    }

    async fn smtp(&self) -> Result<AsyncSmtpConnection> {
        let c = &self.config;
        let mut connection = smtp::connect_with_ca(
            &c.smtp.host,
            c.smtp.port,
            c.smtp.tls == simplemail_core::TlsMode::StartTls,
            &c.smtp_proxy,
            self.ca_pem.as_deref(),
        )
        .await?;
        let credentials = Credentials::new(c.email.clone(), c.password.clone());
        timeout(
            TIMEOUT,
            connection.auth(&[Mechanism::Plain, Mechanism::Login], &credentials),
        )
        .await?
        .map_err(|error| match error.status() {
            Some(status) => format!(
                "SMTP authentication rejected ({status}); check SMTP access and your app password"
            ),
            None => "SMTP authentication failed; check the network and account settings".into(),
        })?;
        Ok(connection)
    }

    pub async fn test_imap(&self) -> Result<u64> {
        let _permit = self.budget.connections.acquire().await?;
        let start = Instant::now();
        self.imap().await?;
        Ok(start.elapsed().as_millis() as u64)
    }

    pub async fn test_smtp(&self) -> Result<u64> {
        let _permit = self.budget.connections.acquire().await?;
        let start = Instant::now();
        self.smtp().await?;
        Ok(start.elapsed().as_millis() as u64)
    }

    pub async fn folders(&self) -> Result<Vec<Folder>> {
        let _permit = self.budget.connections.acquire().await?;
        let mut session = self.imap().await?;
        timeout(TIMEOUT, imap::folders(&mut session)).await?
    }

    pub async fn headers(&self, folder: &str) -> Result<Vec<Header>> {
        let _permit = self.budget.connections.acquire().await?;
        let mut session = self.imap().await?;
        timeout(TIMEOUT, imap::headers(&mut session, folder)).await?
    }

    pub async fn send_test(&self) -> Result<SentReceipt> {
        let mut autosave = self.budget.sent_autosave.lock().await;
        let mut mail = test_message(&self.config.email, &self.config.sender_name)?;
        let message_id = message_id(&mail)?;
        // QQ rewrites Message-ID but preserves the subject on its server-generated Sent copy.
        let subject = self
            .config
            .sent_subject_fallback
            .then(|| format!("SimpleMail M1 test {message_id}"));
        if let Some(subject) = &subject {
            mail.headers_mut().set(Subject::from(subject.clone()));
        }
        let raw = mail.formatted();

        // Resolve the Sent mailbox before an irreversible SMTP submission.
        let sent = {
            let _permit = self.budget.connections.acquire().await?;
            let mut session = self.imap().await?;
            let sent = timeout(TIMEOUT, imap::sent_folder(&mut session)).await??;
            timeout(TIMEOUT, session.examine(&sent)).await??;
            sent
        };
        {
            let _permit = self.budget.connections.acquire().await?;
            let mut smtp = self.smtp().await?;
            timeout(TIMEOUT, smtp.send(mail.envelope(), &raw))
                .await
                .map_err(|_| {
                    format!("SMTP submission timed out; check Sent before retrying ({message_id})")
                })?
                .map_err(|error| match error.status() {
                    Some(status) => format!("SMTP submission rejected ({status})"),
                    None => format!(
                        "SMTP submission outcome unknown; check Sent before retrying ({message_id})"
                    ),
                })?;
        }
        let check = self
            .confirm_sent(&sent, &raw, &message_id, subject.as_deref(), &mut autosave)
            .await;
        check.map_err(|error| {
            format!("SMTP accepted {message_id}, but Sent verification failed: {error}").into()
        })
    }

    async fn confirm_sent(
        &self,
        sent: &str,
        raw: &[u8],
        message_id: &str,
        subject: Option<&str>,
        autosave: &mut Option<bool>,
    ) -> Result<SentReceipt> {
        let _permit = self.budget.connections.acquire().await?;
        let mut session = self.imap().await?;
        let (attempts, pause, deadline) = if subject.is_some() {
            (40, Duration::from_secs(3), Duration::from_secs(150))
        } else {
            (5, Duration::from_secs(1), TIMEOUT)
        };
        timeout(deadline, async {
            let mut copies = imap::sent_copies(&mut session, sent, message_id, subject).await?;
            // shortcut: servers saving after five seconds may need a longer observation window once measured.
            if subject.is_some() || *autosave != Some(false) {
                for _ in 0..attempts {
                    if copies > 0 {
                        break;
                    }
                    sleep(pause).await;
                    copies = imap::sent_copies(&mut session, sent, message_id, subject).await?;
                }
            }

            // QQ can expose the Sent copy well after SMTP acceptance.
            if copies == 0 && subject.is_some() {
                return Err("QQ Sent copy is not visible yet; check Sent before retrying".into());
            }
            if copies == 0 && *autosave != Some(true) {
                session.append(sent, Some("(\\Seen)"), None, raw).await?;
                copies = imap::sent_copies(&mut session, sent, message_id, subject).await?;
                if copies == 1 {
                    *autosave = Some(false);
                }
            } else if copies == 1 {
                *autosave = Some(true);
            }
            if copies != 1 {
                return Err(format!("expected 1 Sent copy, found {copies}").into());
            }
            Ok(SentReceipt {
                message_id: message_id.into(),
                copies,
            })
        })
        .await?
    }
}

pub(crate) fn test_message(email: &str, sender_name: &str) -> Result<Message> {
    let address = email.parse().map_err(|_| "invalid email address")?;
    let recipient = Mailbox::new(None, address);
    let mut sender = recipient.clone();
    if !sender_name.is_empty() {
        if sender_name.contains(['\r', '\n']) {
            return Err("invalid sender name".into());
        }
        sender.name = Some(sender_name.to_owned());
    }
    Ok(Message::builder()
        .from(sender)
        .to(recipient)
        .message_id(None)
        .subject("SimpleMail M1 test")
        .body(String::from("SimpleMail connectivity test."))?)
}

pub(crate) fn message_id(mail: &Message) -> Result<String> {
    let id = mail
        .headers()
        .get_raw("Message-ID")
        .and_then(|value| value.strip_prefix('<')?.strip_suffix('>'))
        .ok_or("missing Message-ID")?;
    if id.is_empty()
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b".-_@+".contains(&byte))
    {
        return Err("unsupported Message-ID".into());
    }
    Ok(format!("<{id}>"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use simplemail_core::TlsMode;

    #[tokio::test]
    #[ignore = "run rust/test-greenmail.sh"]
    async fn greenmail_starttls_headers_and_sent_copy() -> Result<()> {
        let endpoint = |variable: &str| Endpoint {
            host: "127.0.0.1".into(),
            port: std::env::var(variable).unwrap().parse().unwrap(),
            tls: TlsMode::StartTls,
        };
        let account = DirectAccount::new(
            DirectConfig {
                email: "m1@example.test".into(),
                sender_name: String::new(),
                imap_login: "m1@example.test".into(),
                password: std::env::var("SM_TEST_PASSWORD")?,
                imap: endpoint("SM_TEST_IMAP"),
                smtp: endpoint("SM_TEST_SMTP"),
                imap_id: false,
                sent_subject_fallback: false,
                imap_proxy: Proxy::Direct,
                smtp_proxy: Proxy::Direct,
            },
            Arc::new(AccountBudget::new(3)),
        )?
        .with_test_ca(std::fs::read(std::env::var("SM_TEST_CA")?)?);
        account.test_smtp().await?;
        let mut imap = account.imap().await?;
        imap.create("Sent").await?;
        assert!(
            account
                .folders()
                .await?
                .iter()
                .any(|folder| folder.id == "Sent")
        );
        for n in 0..51 {
            let raw = format!(
                "From: m1@example.test\r\nTo: m1@example.test\r\nSubject: Fixture {n}\r\n\r\nbody\r\n"
            );
            imap.append("INBOX", None, None, raw).await?;
        }
        let headers = account.headers("INBOX").await?;
        assert_eq!(headers.len(), 50);
        assert_eq!(headers.first().unwrap().subject, "Fixture 50");
        assert_eq!(headers.last().unwrap().subject, "Fixture 1");
        drop(imap);
        for _ in 0..2 {
            let receipt = account.send_test().await?;
            assert_eq!(receipt.copies, 1);
        }
        let headers = account.headers("INBOX").await?;
        assert_eq!(
            headers
                .iter()
                .filter(|h| h.subject == "SimpleMail M1 test")
                .count(),
            2
        );
        assert_eq!(account.headers("Sent").await?.len(), 2);

        let mut submitted = test_message("m1@example.test", "")?;
        let submitted_id = message_id(&submitted)?;
        let subject = format!("SimpleMail M1 test {submitted_id}");
        submitted.headers_mut().set(Subject::from(subject.clone()));
        let mut saved = submitted.clone();
        saved
            .headers_mut()
            .set(lettre::message::header::MessageId::from(
                "<rewritten@example.test>".to_owned(),
            ));
        let mut reply = saved.clone();
        reply
            .headers_mut()
            .set(Subject::from(format!("Re: {subject}")));

        let mut imap = account.imap().await?;
        imap.create("QQ Sent").await?;
        imap.append("QQ Sent", None, None, reply.formatted())
            .await?;

        let mut autosave = None;
        let raw = submitted.formatted();
        let server_saves_later = async {
            sleep(Duration::from_secs(1)).await;
            imap.append("QQ Sent", None, None, saved.formatted())
                .await?;
            Ok::<(), crate::Error>(())
        };
        let (receipt, ()) = tokio::try_join!(
            account.confirm_sent(
                "QQ Sent",
                &raw,
                &submitted_id,
                Some(&subject),
                &mut autosave,
            ),
            server_saves_later,
        )?;
        assert_eq!(receipt.copies, 1);
        assert_eq!(autosave, Some(true));
        assert_eq!(account.headers("QQ Sent").await?.len(), 2);

        imap.append("QQ Sent", None, None, &raw).await?;
        let error = account
            .confirm_sent(
                "QQ Sent",
                &raw,
                &submitted_id,
                Some(&subject),
                &mut autosave,
            )
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), "expected 1 Sent copy, found 2");
        Ok(())
    }
}
