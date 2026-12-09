use std::{path::PathBuf, sync::Arc, time::Duration};

use futures_util::TryStreamExt;
use serde_json::{Value, json};
use simplemail_core::{
    cache::LocalCache,
    drafts::{ComposePayload, DraftSyncer, save_local_draft},
    outbox::OutboxRunner,
    provider::{
        FolderRole, ImapCursor, MailAddress, MailEvent, MailProvider, MessageMetadata,
        RemoteFolder, SyncStatus, ToastLevel,
    },
    store::{Account, MailStore},
    sync::{IdleConfig, SyncCoordinator},
};
use simplemail_notify::{
    BarkAlgorithm, BarkPayload, BarkSecrets, NotificationDispatcher, NotificationSettings,
    SystemNotification, SystemNotificationSink, decrypt_payload,
};
use tokio::{
    sync::{broadcast, mpsc, watch},
    time::{Instant, sleep, timeout},
};

use super::greenmail_account;
use crate::{Result, imap::ImapProvider, mock_http::MockHttp};

fn account(id: &str) -> Account {
    Account {
        id: id.into(),
        email: format!("{id}@example.test"),
        display_name: "GreenMail".into(),
        provider_id: "greenmail".into(),
        transport: "imap".into(),
        keychain_ref: "test:greenmail".into(),
        ..Default::default()
    }
}

fn workdir() -> Result<PathBuf> {
    Ok(PathBuf::from(std::env::var("SM_TEST_CA")?)
        .parent()
        .unwrap()
        .to_owned())
}

#[tokio::test]
#[ignore = "run rust/test-greenmail.sh"]
async fn greenmail_m32_searches_utf8_and_opens_cached_hit() -> Result<()> {
    let account = account("m32");
    let direct = Arc::new(greenmail_account(&account.email)?);
    let mut server = direct.imap().await?;
    for folder in ["Archive", "Trash", "Projects"] {
        server.create(folder).await?;
    }
    for (folder, id, body) in [
        ("Archive", "invoice", "请检查电子发票及报销材料"),
        ("Archive", "cached-archive", "新发票"),
        ("INBOX", "cached-inbox", "收件箱发票"),
        ("Projects", "project", "项目发票"),
        ("Trash", "deleted", "已删除的发票"),
    ] {
        let raw = format!(
            "From: Team <team@example.test>\r\nMessage-ID: <{id}@example.test>\r\nSubject: Fixture {id}\r\nContent-Type: text/plain; charset=UTF-8\r\nContent-Transfer-Encoding: 8bit\r\n\r\n{body}\r\n"
        );
        server.append(folder, None, None, raw).await?;
    }
    let store = Arc::new(MailStore::open_in_memory()?);
    store.insert_account(&account)?;
    for (folder, role) in [
        ("INBOX", FolderRole::Inbox),
        ("Archive", FolderRole::Archive),
    ] {
        let epoch = server.examine(folder).await?.uid_validity;
        let uid = server.uid_search("ALL").await?.into_iter().max().unwrap();
        let local = store.upsert_folder(
            &account.id,
            &RemoteFolder {
                remote_name: folder.into(),
                display_name: folder.into(),
                role: Some(role),
                delimiter: None,
            },
        )?;
        store.update_imap_cursor(
            local,
            ImapCursor {
                uid_validity: epoch,
                ..Default::default()
            },
        )?;
        store.upsert_imap_message(local, uid, &MessageMetadata::default())?;
    }
    server.logout().await?;
    let provider = ImapProvider::from_account(direct);
    let (events, _) = broadcast::channel(16);
    let sync = SyncCoordinator::new(store.clone(), Arc::new(events));
    let result = sync.search_remote(&account.id, &provider, "发票").await?;
    assert!(!result.has_more);
    assert_eq!(result.matches.len(), 2);
    let invoice = result
        .matches
        .iter()
        .find(|m| m.subject == "Fixture invoice")
        .unwrap();
    assert!(
        result
            .matches
            .iter()
            .any(|m| m.subject == "Fixture project")
    );
    assert!(
        sync.search_remote(&account.id, &provider, "发票")
            .await?
            .matches
            .is_empty()
    );
    let cache = LocalCache::new(workdir()?.join("m32-search-cache")).await?;
    let body = cache
        .load_or_fetch_message_body(&store, &provider, &account.id, invoice.id)
        .await?;
    assert!(body.body.plain_text.contains("电子发票"));
    assert_eq!(
        store
            .search_messages("发票", None, false, false, 10, None)?
            .items[0]
            .id,
        invoice.id
    );
    Ok(())
}

#[tokio::test]
#[ignore = "run rust/test-greenmail.sh"]
async fn greenmail_m23_restarts_waiting_outbox_and_delivers_one_smtp_and_sent_copy() -> Result<()> {
    let config = account("m23");
    let direct = Arc::new(greenmail_account(&config.email)?);
    let bcc = greenmail_account("m23bcc@example.test")?;
    let provider = Arc::new(ImapProvider::from_account(direct.clone()));
    let mut remote = direct.imap().await?;
    remote.create("Sent").await?;
    let path = workdir()?.join("outbox.sqlite");
    let cache = LocalCache::new(workdir()?.join("outbox-cache")).await?;
    let (events, mut rx) = broadcast::channel(32);
    let events = Arc::new(events);
    let item = {
        let store = MailStore::open(&path)?;
        store.insert_account(&config)?;
        let runner = OutboxRunner::new(
            store,
            cache.clone(),
            config.id.clone(),
            provider.clone(),
            events.clone(),
        );
        let item = runner
            .enqueue_send(
                None,
                ComposePayload {
                    from_email: config.email.clone(),
                    to: vec![MailAddress {
                        email: config.email.clone(),
                        name: "Reader".into(),
                    }],
                    bcc: vec![MailAddress {
                        email: "m23bcc@example.test".into(),
                        name: String::new(),
                    }],
                    subject: "GreenMail durable outbox".into(),
                    body_html: "<p>Hello from a restored outbox.</p>".into(),
                    in_reply_to: Some("parent@example.test".into()),
                    references_hdr: Some("parent@example.test".into()),
                    ..Default::default()
                },
                5,
            )
            .await?;
        let (_stop, cancel) = watch::channel(false);
        let task = tokio::spawn(async move { runner.run(cancel).await });
        tokio::task::yield_now().await;
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        item
    };
    assert!(PathBuf::from(&item.mime_path).exists());
    assert_eq!(remote.examine("INBOX").await?.exists, 0);
    sleep(Duration::from_secs(5)).await;
    let store = MailStore::open(&path)?;
    let runner = OutboxRunner::new(store.clone(), cache, config.id.clone(), provider, events);
    let (stop, cancel) = watch::channel(false);
    let task = tokio::spawn(async move { runner.run(cancel).await });
    timeout(Duration::from_secs(20), async {
        loop {
            match rx.recv().await.unwrap() {
                MailEvent::OutboxSent { outbox_id, .. } => {
                    assert_eq!(outbox_id, item.id);
                    break;
                }
                MailEvent::OutboxFailed { error, .. } => panic!("{error}"),
                _ => {}
            }
        }
    })
    .await?;
    stop.send(true)?;
    task.await??;
    let search = format!("HEADER Message-ID \"{}\"", item.rfc_message_id);
    for folder in ["INBOX", "Sent"] {
        assert_eq!(remote.examine(folder).await?.exists, 1);
        assert_eq!(remote.uid_search(&search).await?.len(), 1);
    }
    let mut hidden = bcc.imap().await?;
    assert_eq!(hidden.examine("INBOX").await?.exists, 1);
    assert_eq!(hidden.uid_search(&search).await?.len(), 1);
    remote.examine("INBOX").await?;
    let mut fetched = remote.fetch("1", "BODY.PEEK[HEADER]").await?;
    let headers = fetched.try_next().await?.unwrap();
    let headers = std::str::from_utf8(headers.header().unwrap())?;
    assert!(!headers.contains("Bcc:"));
    assert!(headers.contains("In-Reply-To: <parent@example.test>"));
    assert!(headers.contains("References: <parent@example.test>"));
    assert_eq!(store.outbox_item(item.id)?.unwrap().state, "sent");
    assert_eq!(
        store.account(&config.id)?.unwrap().sent_autosave,
        Some(false)
    );
    assert!(!PathBuf::from(item.mime_path).exists());
    Ok(())
}

#[tokio::test]
#[ignore = "run rust/test-greenmail.sh"]
async fn greenmail_m23_unconfirmed_sent_copy_never_retries_accepted_smtp() -> Result<()> {
    let config = account("m23sent");
    let direct = Arc::new(greenmail_account(&config.email)?);
    let mut remote = direct.imap().await?;
    remote.create("Sent").await?;
    let store = MailStore::open_in_memory()?;
    store.insert_account(&config)?;
    let cache = LocalCache::new(workdir()?.join("unconfirmed-cache")).await?;
    let (events, mut rx) = broadcast::channel(32);
    let events = Arc::new(events);
    for qq in [false, true] {
        let provider = if qq {
            let mut qq_account = greenmail_account(&config.email)?;
            qq_account.config.sent_subject_fallback = true;
            ImapProvider::from_account(Arc::new(qq_account))
        } else {
            ImapProvider::from_account(direct.clone())
        };
        let runner = OutboxRunner::new(
            store.clone(),
            cache.clone(),
            config.id.clone(),
            Arc::new(provider),
            events.clone(),
        );
        let item = runner
            .enqueue_send(
                None,
                ComposePayload {
                    from_email: config.email.clone(),
                    to: vec![MailAddress {
                        email: config.email.clone(),
                        name: String::new(),
                    }],
                    ..Default::default()
                },
                0,
            )
            .await?;
        if !qq {
            let raw = std::fs::read(&item.mime_path)?;
            // Duplicate server-side copies make confirmation fail after SMTP has accepted the message.
            remote.append("Sent", None, None, &raw).await?;
            remote.append("Sent", None, None, &raw).await?;
        }
        timeout(Duration::from_secs(10), runner.tick()).await??;
        let saved = store.outbox_item(item.id)?.unwrap();
        assert_eq!(saved.state, "sent");
        assert!(saved.last_error.is_none());
        assert!(store.account(&config.id)?.unwrap().sent_autosave.is_none());
        assert!(runner.retry_failed(item.id).is_err());
        runner.recover_interrupted_sends().await?;
        runner.tick().await?;
        remote.examine("INBOX").await?;
        let search = format!("HEADER Message-ID \"{}\"", item.rfc_message_id);
        assert_eq!(remote.uid_search(&search).await?.len(), 1);
        let mut warned = false;
        let mut sent = false;
        while let Ok(event) = rx.try_recv() {
            match event {
                MailEvent::OutboxFailed { error, .. } => panic!("{error}"),
                MailEvent::OutboxSent { outbox_id, .. } => sent |= outbox_id == item.id,
                MailEvent::Toast {
                    level: ToastLevel::Warning,
                    message,
                } => {
                    warned |= message.contains("Message sent")
                        && message.contains("could not be confirmed");
                }
                _ => {}
            }
        }
        assert!(sent && warned);
    }
    Ok(())
}

#[tokio::test]
#[ignore = "run rust/test-greenmail.sh"]
async fn greenmail_m23_draft_updates_expunge_only_previous_version() -> Result<()> {
    let config = account("m23draft");
    let direct = Arc::new(greenmail_account(&config.email)?);
    let mut remote = direct.imap().await?;
    remote.create("Drafts").await?;
    let provider = Arc::new(ImapProvider::from_account(direct.clone()));
    let store = MailStore::open_in_memory()?;
    store.insert_account(&config)?;
    let (events, _) = broadcast::channel(32);
    let syncer = DraftSyncer::new(
        store.clone(),
        config.id.clone(),
        provider.clone(),
        Arc::new(events),
    );
    let mut payload = ComposePayload {
        from_email: config.email,
        subject: "First draft".into(),
        body_html: "<p>Version one.</p>".into(),
        ..Default::default()
    };
    let draft = save_local_draft(&store, None, &config.id, &payload)?;
    syncer.flush_on_close(draft.id).await?;
    let first = store.draft(draft.id)?.unwrap().remote_ref.unwrap();
    assert_eq!(remote.examine("Drafts").await?.exists, 1);
    payload.subject = "Updated draft".into();
    payload.body_html = "<p>Version two.</p>".into();
    save_local_draft(&store, Some(draft.id), &config.id, &payload)?;
    syncer.flush_on_close(draft.id).await?;
    let second = store.draft(draft.id)?.unwrap().remote_ref.unwrap();
    assert_ne!(first, second);
    let mailbox = remote.examine("Drafts").await?;
    assert_eq!(mailbox.exists, 1);
    assert_eq!(remote.uid_search("DRAFT SEEN").await?.len(), 1);
    {
        let mut contents = remote.fetch("1", "BODY.PEEK[]").await?;
        let bytes = contents.try_next().await?.unwrap();
        let actual = mail_parser::MessageParser::default()
            .parse(bytes.body().unwrap())
            .unwrap();
        assert_eq!(actual.subject(), Some("Updated draft"));
        assert!(actual.body_text(0).unwrap().contains("Version two."));
    }
    let uid = second.split_once(':').unwrap().1;
    let stale = format!(
        "Drafts\0{}:{uid}",
        mailbox.uid_validity.unwrap().saturating_add(1)
    );
    provider.delete_remote_draft(&stale).await?;
    assert_eq!(remote.examine("Drafts").await?.exists, 1);
    syncer.discard_draft(draft.id).await?;
    assert_eq!(remote.examine("Drafts").await?.exists, 0);

    let mut no_uidplus = ImapProvider::from_account(direct);
    no_uidplus.disable_uidplus = true;
    let (events, mut rx) = broadcast::channel(32);
    let fallback = DraftSyncer::new(
        store.clone(),
        config.id.clone(),
        Arc::new(no_uidplus),
        Arc::new(events),
    );
    let draft = save_local_draft(&store, None, &config.id, &payload)?;
    fallback.flush_on_close(draft.id).await?;
    payload.body_html = "<p>Written with UID SEARCH.</p>".into();
    save_local_draft(&store, Some(draft.id), &config.id, &payload)?;
    fallback.flush_on_close(draft.id).await?;
    assert_eq!(remote.examine("Drafts").await?.exists, 1);
    fallback.discard_draft(draft.id).await?;
    assert_eq!(remote.examine("Drafts").await?.exists, 0);

    let draft = save_local_draft(&store, None, &config.id, &payload)?;
    store.save_draft(&simplemail_core::store::Draft {
        remote_ref: Some("invalid-old-reference".into()),
        ..draft.clone()
    })?;
    fallback.flush_on_close(draft.id).await?;
    let first = store.draft(draft.id)?.unwrap().remote_ref.unwrap();
    assert!(first.starts_with("Drafts\0"));
    assert!(std::iter::from_fn(|| rx.try_recv().ok()).any(|event| {
        matches!(event, MailEvent::Toast { level: ToastLevel::Warning, message } if message.contains("could not be removed"))
    }));
    remote
        .append(
            "Drafts",
            Some("(\\Deleted)"),
            None,
            b"Subject: Foreign deleted fixture\r\n\r\nForeign body\r\n",
        )
        .await?;
    for _ in 0..2 {
        let previous = store.draft(draft.id)?.unwrap().remote_ref.unwrap();
        save_local_draft(&store, Some(draft.id), &config.id, &payload)?;
        fallback.flush_on_close(draft.id).await?;
        let current = store.draft(draft.id)?.unwrap().remote_ref.unwrap();
        assert_ne!(previous, current);
        remote.examine("Drafts").await?;
        assert_eq!(remote.uid_search("DRAFT UNDELETED").await?.len(), 1);
        let previous_uid: u32 = previous.split_once(':').unwrap().1.parse()?;
        assert!(remote.uid_search("DELETED").await?.contains(&previous_uid));
        assert_eq!(
            remote
                .uid_search("DELETED SUBJECT \"Foreign deleted fixture\"")
                .await?
                .len(),
            1
        );
        let stable_id = format!("HEADER X-SimpleMail-Draft-Id \"{}\"", draft.id);
        assert_eq!(
            remote
                .uid_search(&format!("UNDELETED {stable_id}"))
                .await?
                .len(),
            1
        );
        assert!(std::iter::from_fn(|| rx.try_recv().ok()).any(|event| {
            matches!(event, MailEvent::Toast { level: ToastLevel::Warning, message } if message.contains("Expunge was skipped"))
        }));
    }
    Ok(())
}

#[tokio::test]
#[ignore = "run rust/test-greenmail.sh"]
async fn greenmail_m23_idle_notifies_after_initial_sync_without_plaintext_bark() -> Result<()> {
    struct System(mpsc::UnboundedSender<SystemNotification>);
    impl SystemNotificationSink for System {
        fn notify(&self, notification: SystemNotification) -> std::result::Result<(), String> {
            self.0
                .send(notification)
                .map_err(|_| "test sink closed".into())
        }
    }

    let (push, mut pushes) = mpsc::unbounded_channel();
    let http = MockHttp::start(move |request| {
        assert!(request.line.starts_with("POST /bark-test-device "));
        assert_eq!(request.headers["content-type"], "application/json");
        push.send(request.body).unwrap();
        (200, json!({"code":200}))
    })
    .await?;
    let config = account("m23notify");
    let direct = Arc::new(greenmail_account(&config.email)?);
    let mut remote = direct.imap().await?;
    let provider = ImapProvider::from_account(direct);
    let store = Arc::new(MailStore::open_in_memory()?);
    store.insert_account(&config)?;
    let (events, mut statuses) = broadcast::channel(64);
    let (tx, mut system) = mpsc::unbounded_channel();
    let dispatcher = NotificationDispatcher::new(Arc::new(System(tx)));
    let settings = NotificationSettings {
        system_enabled: true,
        bark_enabled: true,
        bark_server_url: http.origin.clone(),
        ..Default::default()
    };
    let secrets = BarkSecrets {
        device_key: "bark-test-device".into(),
        encryption_key: "01234567890123456789012345678901".into(),
    };
    let listener = tokio::spawn({
        let (store, rx, secrets) = ((*store).clone(), events.subscribe(), secrets.clone());
        async move {
            dispatcher
                .run_notification_listener(store, rx, settings, Some(secrets), || 600)
                .await
        }
    });
    for ordinal in 0..3 {
        let raw = format!(
            "Subject: Historical fixture {ordinal}\r\nFrom: Fixture <fixture@example.test>\r\nMessage-ID: <historical-{ordinal}@example.test>\r\n\r\nOld body\r\n"
        );
        remote.append("INBOX", None, None, raw).await?;
    }
    let sync = Arc::new(SyncCoordinator::new(store.clone(), Arc::new(events)));
    let idle = tokio::spawn({
        let (sync, id) = (sync.clone(), config.id.clone());
        async move {
            sync.run_imap_idle(&id, &provider, None, IdleConfig::default())
                .await
        }
    });
    timeout(Duration::from_secs(5), async {
        loop {
            if matches!(
                statuses.recv().await.unwrap(),
                MailEvent::SyncStatusChanged {
                    status: SyncStatus::Idle,
                    ..
                }
            ) {
                break;
            }
        }
    })
    .await?;
    assert_eq!(
        store
            .folder_by_role(&config.id, FolderRole::Inbox)?
            .unwrap()
            .total_count,
        3
    );
    assert!(system.try_recv().is_err() && pushes.try_recv().is_err());
    sleep(Duration::from_millis(200)).await;
    let arrived = Instant::now();
    remote.append("INBOX", None, None,
        "Subject: New mail fixture\r\nFrom: Fixture <fixture@example.test>\r\nMessage-ID: <m23-idle@example.test>\r\n\r\nPrivate body\r\n").await?;
    let (notification, push) = timeout(Duration::from_secs(9), async {
        tokio::join!(system.recv(), pushes.recv())
    })
    .await?;
    assert!(arrived.elapsed() < Duration::from_secs(10));
    let notification = notification.unwrap();
    assert_eq!(notification.body, "New mail fixture");
    assert_eq!(notification.title, "Fixture");
    let push = push.unwrap();
    assert!(
        !push.contains("New mail fixture")
            && !push.contains("Private body")
            && !push.contains("Fixture")
    );
    let value: Value = serde_json::from_str(&push)?;
    let decoded = decrypt_payload(
        BarkAlgorithm::Aes256Cbc,
        secrets.encryption_key.as_bytes(),
        value["iv"].as_str().unwrap(),
        value["ciphertext"].as_str().unwrap(),
    )?;
    assert_eq!(
        decoded,
        BarkPayload {
            title: "Fixture".into(),
            body: "New mail fixture".into(),
            group: "GreenMail".into(),
        }
    );
    assert!(
        store
            .message(notification.message_id)?
            .unwrap()
            .notified_at
            .is_some()
    );
    sync.cancel(&config.id);
    idle.await??;
    listener.abort();
    Ok(())
}
