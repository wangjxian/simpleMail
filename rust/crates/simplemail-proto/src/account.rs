use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use lettre::{
    Address, Message,
    address::Envelope,
    message::{Mailbox, header::Subject},
    transport::smtp::{
        authentication::{Credentials, Mechanism},
        client::AsyncSmtpConnection,
    },
};
use simplemail_core::provider::{ProviderError, ProviderResult, SendOutcome, SentCopyStatus};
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
    transport::{self, BULK_TIMEOUT, Proxy, TIMEOUT},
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
    pub(crate) connections: Arc<Semaphore>,
    sent_autosave: Mutex<Option<bool>>,
}

impl AccountBudget {
    pub fn new(limit: usize) -> Self {
        Self {
            connections: Arc::new(Semaphore::new(limit)),
            sent_autosave: Mutex::new(None),
        }
    }
}

pub type PasswordProvider = Arc<dyn Fn() -> ProviderResult<String> + Send + Sync>;

pub struct DirectAccount {
    config: DirectConfig,
    password_provider: Option<PasswordProvider>,
    pub(crate) budget: Arc<AccountBudget>,
    pub(crate) imap_workers: imap::ImapPool,
    tls: Arc<ClientConfig>,
    ca_pem: Option<Vec<u8>>,
}

impl DirectAccount {
    pub(crate) async fn submit_mail(
        &self,
        envelope: Envelope,
        raw: &[u8],
        message_id: &str,
        subject: Option<&str>,
        sent_autosave: Option<bool>,
    ) -> ProviderResult<SendOutcome> {
        if message_id.is_empty() || message_id.chars().any(char::is_control) {
            return Err(ProviderError::Permanent(
                "Invalid outgoing Message-ID".into(),
            ));
        }
        let mut known = self.budget.sent_autosave.lock().await;
        let mut autosave = sent_autosave.or(*known);
        let sent = if autosave == Some(true) {
            None
        } else {
            let _permit = self
                .budget
                .connections
                .acquire()
                .await
                .map_err(|_| smtp_unavailable())?;
            let mut session = self.imap().await.map_err(|_| smtp_unavailable())?;
            let folder = timeout(TIMEOUT, imap::sent_folder(&mut session))
                .await
                .map_err(|_| smtp_unavailable())?
                .map_err(|_| {
                    ProviderError::MailboxUnavailable("No accessible Sent mailbox".into())
                })?;
            let mailbox = timeout(TIMEOUT, session.examine(&folder))
                .await
                .map_err(|_| smtp_unavailable())?
                .map_err(|_| {
                    ProviderError::MailboxUnavailable("No accessible Sent mailbox".into())
                })?;
            Some((folder, mailbox.uid_validity.zip(mailbox.uid_next)))
        };
        {
            let _permit = self
                .budget
                .connections
                .acquire()
                .await
                .map_err(|_| smtp_unavailable())?;
            let mut smtp = self.smtp().await.map_err(|_| smtp_unavailable())?;
            timeout(BULK_TIMEOUT, smtp.send(&envelope, raw))
                .await
                .map_err(|_| smtp_uncertain())?
                .map_err(|error| match error.status() {
                    Some(status) => {
                        ProviderError::Permanent(format!("SMTP submission rejected ({status})"))
                    }
                    None => smtp_uncertain(),
                })?;
        }
        let copy_result: Result<()> = async {
            let Some((sent, watermark)) = sent else {
                return Ok(());
            };
            if autosave == Some(false) {
                let _permit = self.budget.connections.acquire().await?;
                let mut session = self.imap().await?;
                timeout(
                    BULK_TIMEOUT,
                    session.append(sent, Some("(\\Seen)"), None, raw),
                )
                .await??;
            } else {
                let probe = self.config.sent_subject_fallback.then(|| {
                    match subject.filter(|subject| !subject.is_empty()).zip(watermark) {
                        Some((subject, (validity, next_uid))) => {
                            imap::SentSubject::After(subject, validity, next_uid)
                        }
                        None => imap::SentSubject::Unavailable,
                    }
                });
                self.confirm_sent(&sent, raw, message_id, probe, &mut autosave)
                    .await?;
            }
            Ok(())
        }
        .await;
        let sent_copy = if copy_result.is_ok() {
            *known = autosave;
            SentCopyStatus::Confirmed
        } else {
            autosave = None;
            SentCopyStatus::Unconfirmed(
                "Message sent. A copy in the Sent mailbox could not be confirmed.".into(),
            )
        };
        Ok(SendOutcome {
            rfc_message_id: message_id.into(),
            detected_sent_autosave: autosave,
            sent_copy,
        })
    }

    pub fn new(config: DirectConfig, budget: Arc<AccountBudget>) -> Result<Self> {
        Self::with_credentials(config, budget, None)
    }

    pub fn with_password_provider(
        config: DirectConfig,
        budget: Arc<AccountBudget>,
        password_provider: PasswordProvider,
    ) -> Result<Self> {
        Self::with_credentials(config, budget, Some(password_provider))
    }

    fn with_credentials(
        config: DirectConfig,
        budget: Arc<AccountBudget>,
        password_provider: Option<PasswordProvider>,
    ) -> Result<Self> {
        config
            .email
            .parse::<Address>()
            .map_err(|_| "invalid email address")?;
        if config.password.is_empty() && password_provider.is_none() {
            return Err("app password is required".into());
        }
        Ok(Self {
            config,
            password_provider,
            budget,
            imap_workers: imap::ImapPool::default(),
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

    fn password(&self) -> ProviderResult<String> {
        match &self.password_provider {
            Some(provide) => provide(),
            None => Ok(self.config.password.clone()),
        }
    }

    pub(crate) async fn imap(
        &self,
    ) -> Result<async_imap::Session<tokio_rustls::client::TlsStream<tokio::net::TcpStream>>> {
        let c = &self.config;
        imap::connect(
            &c.imap,
            &c.imap_proxy,
            &c.imap_login,
            &self.password()?,
            c.imap_id,
            self.tls.clone(),
        )
        .await
    }

    async fn smtp(&self) -> Result<AsyncSmtpConnection> {
        let c = &self.config;
        let credentials = Credentials::new(c.email.clone(), self.password()?);
        let mut connection = smtp::connect_with_ca(
            &c.smtp.host,
            c.smtp.port,
            c.smtp.tls == simplemail_core::TlsMode::StartTls,
            &c.smtp_proxy,
            self.ca_pem.as_deref(),
        )
        .await?;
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
            timeout(BULK_TIMEOUT, smtp.send(mail.envelope(), &raw))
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
            .confirm_sent(
                &sent,
                &raw,
                &message_id,
                subject.as_deref().map(imap::SentSubject::Unique),
                &mut autosave,
            )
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
        subject: Option<imap::SentSubject<'_>>,
        autosave: &mut Option<bool>,
    ) -> Result<SentReceipt> {
        if matches!(subject, Some(imap::SentSubject::Unavailable)) {
            return Err("QQ Sent confirmation requires a subject and mailbox watermark".into());
        }
        let _permit = self.budget.connections.acquire().await?;
        let mut session = self.imap().await?;
        let (attempts, pause, deadline) = if subject.is_some() {
            (40, Duration::from_secs(3), Duration::from_secs(150))
        } else {
            (5, Duration::from_secs(1), TIMEOUT)
        };
        let mut copies = timeout(deadline, async {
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

            Ok::<_, crate::Error>(copies)
        })
        .await??;

        // QQ can expose the Sent copy well after SMTP acceptance.
        if copies == 0 && subject.is_some() {
            return Err("QQ Sent copy is not visible yet".into());
        }
        let appended = copies == 0 && *autosave != Some(true);
        if appended {
            timeout(
                BULK_TIMEOUT,
                session.append(sent, Some("(\\Seen)"), None, raw),
            )
            .await??;
            copies = timeout(
                TIMEOUT,
                imap::sent_copies(&mut session, sent, message_id, subject),
            )
            .await??;
        }
        if copies != 1 {
            return Err(format!("expected 1 Sent copy, found {copies}").into());
        }
        *autosave = Some(!appended);
        Ok(SentReceipt {
            message_id: message_id.into(),
            copies,
        })
    }
}

fn smtp_unavailable() -> ProviderError {
    ProviderError::Transient("Could not connect to send mail; check the account and network".into())
}

fn smtp_uncertain() -> ProviderError {
    ProviderError::AmbiguousMessage(
        "Mail submission could not be confirmed; check Sent before retrying".into(),
    )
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
    #[path = "m23_greenmail.rs"]
    mod m23_greenmail;

    fn greenmail_account(email: &str) -> Result<DirectAccount> {
        let endpoint = |variable: &str| Endpoint {
            host: "127.0.0.1".into(),
            port: std::env::var(variable).unwrap().parse().unwrap(),
            tls: TlsMode::StartTls,
        };
        Ok(DirectAccount::new(
            DirectConfig {
                email: email.into(),
                sender_name: String::new(),
                imap_login: email.into(),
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
        .with_test_ca(std::fs::read(std::env::var("SM_TEST_CA")?)?))
    }

    #[tokio::test]
    #[ignore = "run rust/test-greenmail.sh"]
    async fn greenmail_starttls_headers_and_sent_copy() -> Result<()> {
        let account = greenmail_account("m1@example.test")?;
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
                Some(imap::SentSubject::Unique(&subject)),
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
                Some(imap::SentSubject::Unique(&subject)),
                &mut autosave,
            )
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), "expected 1 Sent copy, found 2");
        Ok(())
    }

    async fn append_fixture(
        imap: &mut async_imap::Session<tokio_rustls::client::TlsStream<tokio::net::TcpStream>>,
        n: u32,
    ) -> Result<()> {
        let raw = format!(
            "From: Tester <m2@example.test>\r\nTo: m2@example.test\r\nMessage-ID: <m2-{n}@example.test>\r\nSubject: M2 fixture {n}\r\n\r\nbody\r\n"
        );
        imap.append("INBOX", None, None, raw).await?;
        Ok(())
    }

    #[tokio::test]
    #[ignore = "run rust/test-greenmail.sh"]
    async fn greenmail_m31_creates_snoozed_and_archive_moves_and_wakes_unread() -> Result<()> {
        use simplemail_core::{
            provider::{FolderRole, MailProvider, SNOOZED_FOLDER},
            queue::{ArchiveError, Operation, QueueProcessor},
            snooze::SnoozeScheduler,
            store::{Account, FolderCounts, MailStore},
            sync::SyncCoordinator,
        };
        use std::time::{SystemTime, UNIX_EPOCH};

        let email = "m31@example.test";
        let account = Arc::new(greenmail_account(email)?);
        let mut remote = account.imap().await?;
        remote.append("INBOX", None, None,
            b"From: List <list@example.test>\r\nMessage-ID: <m31@example.test>\r\nSubject: Bulk\r\nPrecedence: LiSt\r\n\r\nBody").await?;
        let provider = Arc::new(imap::ImapProvider::from_account(account));
        let store = Arc::new(MailStore::open_in_memory()?);
        store.insert_account(&Account {
            id: "m31".into(),
            email: email.into(),
            transport: "imap".into(),
            keychain_ref: "test:greenmail".into(),
            ..Default::default()
        })?;
        let (events, _) = tokio::sync::broadcast::channel(16);
        let events = Arc::new(events);
        let sync = SyncCoordinator::new(store.clone(), events.clone());
        sync.sync_account("m31", &*provider).await?;
        let inbox = store.folder_by_role("m31", FolderRole::Inbox)?.unwrap();
        let message = &store.messages_in_folder(inbox.id, 10, 0)?[0];
        assert!(!message.is_focused);
        let id = message.id;
        let scheduler = SnoozeScheduler::new(store.clone(), events.clone());
        let queue = QueueProcessor::new(store.clone(), provider.clone(), events, "m31".into())?;
        queue.enqueue_op(id, Operation::MarkRead)?;
        queue.drain().await?;
        let future = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() + 2;
        queue.snooze_message(id, future as i64)?;
        queue.drain().await?;
        assert!(store.pending_ops("m31")?.is_empty());
        let snoozed = provider.ensure_snoozed_folder().await?;
        let name = SNOOZED_FOLDER.replace('/', snoozed.delimiter.as_deref().unwrap_or("/"));
        assert_eq!(snoozed.remote_name, name);
        assert_eq!(
            store
                .folder_by_role("m31", FolderRole::Snoozed)?
                .unwrap()
                .remote_name,
            name
        );
        assert_eq!(remote.examine("INBOX").await?.exists, 0);
        assert_eq!(remote.examine(&name).await?.exists, 1);
        sync.sync_account("m31", &*provider).await?;
        assert_eq!(store.list_snoozed_messages(10, 0)?[0].id, id);
        sleep(
            (UNIX_EPOCH + Duration::from_secs(future))
                .duration_since(SystemTime::now())
                .unwrap_or_default(),
        )
        .await;
        assert_eq!(scheduler.process_due_once()?, 1);
        queue.drain().await?;
        assert!(store.pending_ops("m31")?.is_empty());
        assert_eq!(remote.examine(&name).await?.exists, 0);
        assert_eq!(remote.examine("INBOX").await?.exists, 1);
        assert_eq!(remote.uid_search("UNSEEN").await?.len(), 1);
        assert!(!store.messages_in_folder(inbox.id, 10, 0)?[0].is_read);
        assert!(store.list_snoozed_messages(10, 0)?.is_empty());

        let archive = Operation::Archive { to_folder_id: None };
        let prompt = queue.enqueue_op(id, archive).unwrap_err();
        assert_eq!(
            prompt.downcast_ref::<ArchiveError>(),
            Some(&ArchiveError::FolderMissing {
                account_id: "m31".into()
            })
        );
        assert!(
            provider
                .list_folders()
                .await?
                .iter()
                .all(|f| f.role != Some(FolderRole::Archive))
        );
        queue.create_archive_and_archive(&[id]).await?;
        assert_eq!(store.account("m31")?.unwrap().archive_mode, "folder");
        assert_eq!(
            store.unified_counts(FolderRole::Archive)?,
            FolderCounts {
                unread: 1,
                total: 1
            }
        );
        queue.drain().await?;
        assert!(store.pending_ops("m31")?.is_empty());
        assert_eq!(remote.examine("INBOX").await?.exists, 0);
        assert_eq!(remote.examine("Archive").await?.exists, 1);
        queue.disable_archive().await?;
        assert_eq!(store.account("m31")?.unwrap().archive_mode, "disabled");
        assert_eq!(
            store.unified_counts(FolderRole::Archive)?,
            FolderCounts::default()
        );
        assert_eq!(store.unified_unread_counts()?.archive, 0);
        assert!(
            store
                .unified_messages(FolderRole::Archive, 10, 0)?
                .is_empty()
        );
        assert_eq!(
            queue
                .enqueue_op(id, archive)
                .unwrap_err()
                .downcast_ref::<ArchiveError>(),
            Some(&ArchiveError::Disabled {
                account_id: "m31".into()
            })
        );
        assert_eq!(remote.examine("Archive").await?.exists, 1);
        Ok(())
    }

    #[tokio::test]
    #[ignore = "run rust/test-greenmail.sh"]
    async fn greenmail_m22_on_demand_body_cid_and_attachment() -> Result<()> {
        use base64::{Engine, engine::general_purpose::STANDARD};
        use simplemail_core::{
            cache::LocalCache,
            provider::FolderRole,
            store::{Account, MailStore},
            sync::SyncCoordinator,
        };

        let account = Arc::new(greenmail_account("m22@example.test")?);
        let provider = imap::ImapProvider::from_account(account.clone());
        let png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGMQVDL+DwACFAFmBODefwAAAABJRU5ErkJggg==";
        let raw = format!(
            "From: m22@example.test\r\nTo: m22@example.test\r\nSubject: M2.2 MIME fixture\r\n\
            Message-ID: <m22@example.test>\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=M\r\n\r\n\
            --M\r\nContent-Type: multipart/related; boundary=R\r\n\r\n\
            --R\r\nContent-Type: text/html; charset=GB18030\r\nContent-Transfer-Encoding: base64\r\n\r\n\
            PHA+xPq6w6Os08q8/tX9zsQ8aW1nIHNyYz0iY2lkOlByZXZpZXdAZml4dHVyZS50ZXN0Ij48c2NyaXB0PnVuc2FmZSgpPC9zY3JpcHQ+PC9wPg==\r\n\
            --R\r\nContent-Type: image/png\r\nContent-ID: <preview@fixture.test>\r\nContent-Transfer-Encoding: base64\r\n\r\n\
            {png}\r\n--R--\r\n\
            --M\r\nContent-Type: application/pdf\r\nContent-Disposition: attachment; filename=fixture.pdf\r\n\
            Content-Transfer-Encoding: base64\r\n\r\nJVBERi0xLjcKAP8B\r\n--M--\r\n"
        );
        let mut remote = account.imap().await?;
        remote.append("INBOX", None, None, raw.as_bytes()).await?;
        drop(remote);

        let store = Arc::new(MailStore::open_in_memory()?);
        store.insert_account(&Account {
            id: "mime".into(),
            email: "m22@example.test".into(),
            transport: "imap".into(),
            provider_id: "greenmail".into(),
            keychain_ref: "test:greenmail".into(),
            ..Default::default()
        })?;
        let (events, _) = tokio::sync::broadcast::channel(16);
        let sync = SyncCoordinator::new(store.clone(), Arc::new(events));
        sync.sync_account("mime", &provider).await?;
        let inbox = store.folder_by_role("mime", FolderRole::Inbox)?.unwrap();
        let messages = store.messages_in_folder(inbox.id, 10, 0)?;
        assert_eq!(messages.len(), 1);
        assert!(messages[0].body_path.is_none() && !messages[0].is_read);
        assert!(store.attachments(messages[0].id)?.is_empty());

        // The script's per-run TLS directory is already cleaned on exit.
        let fixture = std::path::PathBuf::from(std::env::var("SM_TEST_CA")?);
        let cache = LocalCache::new(fixture.parent().unwrap().join("mime-cache")).await?;
        let loaded = cache
            .load_or_fetch_message_body(&store, &provider, "mime", messages[0].id)
            .await?;
        assert!(loaded.body.html.contains("您好，邮件正文"));
        assert!(loaded.body.html.contains("sm-cid://") && loaded.body.html.contains("data-sm-blk"));
        assert!(!loaded.body.html.contains("unsafe()"));
        let cid = cache
            .read_inline_cid("mime", messages[0].id, "preview@fixture.test")
            .await
            .unwrap();
        assert_eq!(cid.mime_type, "image/png");
        assert_eq!(cid.bytes, STANDARD.decode(png)?);
        assert_eq!(loaded.attachments.len(), 1);
        let attachment = &loaded.attachments[0];
        assert_eq!(attachment.filename, "fixture.pdf");
        assert_eq!(attachment.part_id, "imap:2");
        assert!(attachment.local_path.is_none());
        let path = cache
            .ensure_attachment(&store, &provider, "mime", attachment.id, 1024)
            .await?;
        assert_eq!(std::fs::read(path)?, b"%PDF-1.7\n\x00\xff\x01");
        assert!(
            store
                .attachment(attachment.id)?
                .unwrap()
                .local_path
                .is_some()
        );
        sync.sync_account("mime", &provider).await?;
        assert!(!store.message(messages[0].id)?.unwrap().is_read);
        Ok(())
    }

    #[tokio::test]
    #[ignore = "run rust/test-greenmail.sh"]
    async fn greenmail_m2_queue_incremental_idle_and_relocation() -> Result<()> {
        use simplemail_core::{
            provider::{FolderRole, IdleEvent, MailEvent, MailProvider},
            queue::{Operation, QueueProcessor},
            store::{Account, MailStore},
            sync::SyncCoordinator,
        };
        use std::collections::HashMap;
        use tokio::sync::{broadcast, watch};

        let account = Arc::new(greenmail_account("m2@example.test")?);
        let provider = Arc::new(imap::ImapProvider::from_account(account.clone()));
        let mut remote = account.imap().await?;
        remote.create("Replay").await?;
        remote.create("Relocation").await?;
        for n in 0..20 {
            append_fixture(&mut remote, n).await?;
        }
        let store = Arc::new(MailStore::open_in_memory()?);
        store.insert_account(&Account {
            id: "live".into(),
            email: "m2@example.test".into(),
            transport: "imap".into(),
            provider_id: "greenmail".into(),
            keychain_ref: "test:greenmail".into(),
            ..Default::default()
        })?;
        let (events, mut listener) = broadcast::channel(256);
        let events = Arc::new(events);
        let sync = SyncCoordinator::new(store.clone(), events.clone());
        let initial = sync.sync_account("live", provider.as_ref()).await?;
        assert!(initial.new_message_ids.is_empty());
        let worker_port = account.imap_workers.idle_port().await.unwrap();
        assert_eq!(account.budget.connections.available_permits(), 2);
        provider.list_folders().await?;
        assert_eq!(account.imap_workers.idle_port().await, Some(worker_port));
        let inbox = store.folder_by_role("live", FolderRole::Inbox)?.unwrap();
        let replay = store.folder_by_remote("live", "Replay")?.unwrap();
        let messages = store.messages_in_folder(inbox.id, 200, 0)?;
        assert_eq!(messages.len(), 20);
        assert_eq!(messages[0].from_name, "Tester");
        assert_eq!(inbox.unread_count, 20);
        assert!(inbox.uid_validity.is_some());
        let queue = QueueProcessor::new(
            store.clone(),
            provider.clone(),
            events.clone(),
            "live".into(),
        )?;
        for message in &messages {
            queue.enqueue_op(
                message.id,
                Operation::Move {
                    to_folder_id: replay.id,
                },
            )?;
            queue.enqueue_op(message.id, Operation::MarkRead)?;
        }
        assert_eq!(store.pending_ops("live")?.len(), 40);
        assert_eq!(store.folder(inbox.id)?.unwrap().total_count, 0);
        assert_eq!(store.folder(replay.id)?.unwrap().total_count, 20);
        assert_eq!(remote.examine("INBOX").await?.exists, 20);
        assert_eq!(remote.examine("Replay").await?.exists, 0);

        queue.on_network_online()?;
        let (stop_queue, queue_cancel) = watch::channel(false);
        let convergence = async {
            timeout(Duration::from_secs(60), async {
                while !store.pending_ops("live")?.is_empty() {
                    sleep(Duration::from_millis(20)).await;
                }
                Ok::<(), crate::Error>(())
            })
            .await
            .map_err(|_| {
                format!(
                    "GreenMail replay did not converge: {:?}",
                    store.pending_ops("live")
                )
            })??;
            stop_queue.send(true)?;
            Ok::<(), crate::Error>(())
        };
        tokio::try_join!(queue.run(queue_cancel), convergence)?;
        assert_eq!(remote.examine("INBOX").await?.exists, 0);
        let actual = provider
            .sync_folder_imap("Replay", Default::default())
            .await?;
        assert_eq!(actual.messages.len(), 20);
        let server: HashMap<_, _> = actual
            .messages
            .into_iter()
            .map(|(uid, message)| (message.rfc_message_id.unwrap(), (uid, message.is_read)))
            .collect();
        for message in store.messages_in_folder(replay.id, 200, 0)? {
            let locations = store.message_detail(message.id)?.unwrap().1;
            assert_eq!(locations[0].folder, "Replay");
            assert_eq!(
                server[message.rfc_message_id.as_ref().unwrap()],
                (locations[0].uid.unwrap(), message.is_read)
            );
            assert!(message.is_read);
        }

        append_fixture(&mut remote, 20).await?;
        let added = sync.sync_account("live", provider.as_ref()).await?;
        assert_eq!(added.new_message_ids.len(), 1);
        assert_eq!(
            store.message(added.new_message_ids[0])?.unwrap().subject,
            "M2 fixture 20"
        );
        let mut notices = Vec::new();
        while let Ok(event) = listener.try_recv() {
            if let MailEvent::NewMessages { message_ids, .. } = event {
                notices.extend(message_ids);
            }
        }
        assert_eq!(notices, added.new_message_ids);

        let (keep_idle, cancel) = watch::channel(false);
        let idle = provider.idle_once(Duration::from_secs(8), cancel);
        let trigger = async {
            sleep(Duration::from_millis(350)).await;
            append_fixture(&mut remote, 21).await
        };
        let (event, appended) = timeout(Duration::from_secs(4), async {
            tokio::join!(idle, trigger)
        })
        .await?;
        assert_eq!(event?, IdleEvent::Changed);
        appended?;
        drop(keep_idle);
        let refresh = sync.sync_account("live", provider.as_ref()).await?;
        assert_eq!(refresh.new_message_ids.len(), 1);

        let mut without_uidplus = imap::ImapProvider::from_account(account);
        without_uidplus.disable_uidplus = true;
        let without_uidplus = Arc::new(without_uidplus);
        let queue = QueueProcessor::new(
            store.clone(),
            without_uidplus.clone(),
            events,
            "live".into(),
        )?;
        let relocation = store.folder_by_remote("live", "Relocation")?.unwrap();
        let message = refresh.new_message_ids[0];
        queue.enqueue_op(
            message,
            Operation::Move {
                to_folder_id: relocation.id,
            },
        )?;
        queue.drain().await?;
        let (unresolved, loc) = store.message_detail(message)?.unwrap();
        assert!(unresolved.needs_relocate);
        assert_eq!(loc[0].folder, "Relocation");
        assert_eq!(loc[0].uid, None);
        sync.sync_account("live", without_uidplus.as_ref()).await?;
        let (resolved, loc) = store.message_detail(message)?.unwrap();
        assert!(!resolved.needs_relocate);
        assert_eq!(
            loc[0].uid,
            without_uidplus
                .relocate_message("Relocation", "m2-21@example.test")
                .await?
        );
        assert!(loc[0].uid.is_some());
        Ok(())
    }
}
