use std::{
    fs,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use serde_json::{Value, json};
use simplemail_core::{
    provider::{FolderRole, GmailMessage, MailEvent, MessageMetadata, RemoteFolder},
    snooze::SnoozeScheduler,
    store::{Account, Contact, MailStore, StoreResult},
};
use simplemail_notify::*;
use simplemail_proto::transport::Proxy;
use tokio::sync::mpsc;

#[path = "../../../test_support/http.rs"]
mod http;
use http::MockHttp;

fn fixture(store: &MailStore, name: &str, from: &str, read: bool) -> StoreResult<i64> {
    store.upsert_gmail_message(
        "test",
        &GmailMessage {
            id: name.into(),
            labels: if read {
                vec!["INBOX".into()]
            } else {
                vec!["INBOX".into(), "UNREAD".into()]
            },
            metadata: MessageMetadata {
                from_addr: from.into(),
                from_name: "Private sender".into(),
                subject: "Confidential subject".into(),
                snippet: "Secret snippet".into(),
                thread_key: name.into(),
                is_read: read,
                ..Default::default()
            },
        },
    )
}

#[derive(Default)]
struct System {
    delivered: Mutex<Vec<SystemNotification>>,
    fail: bool,
}
impl SystemNotificationSink for System {
    fn notify(&self, notification: SystemNotification) -> Result<(), String> {
        if self.fail {
            return Err("test sink failed".into());
        }
        self.delivered.lock().unwrap().push(notification);
        Ok(())
    }
}

struct Tmp(PathBuf);
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn overdue_snooze_wakes_at_startup_and_notification_is_claimed_once_across_restarts()
-> StoreResult<()> {
    let time = SystemTime::now().duration_since(UNIX_EPOCH)?;
    let path = std::env::temp_dir().join(format!(
        "simplemail-snooze-{}-{}",
        std::process::id(),
        time.as_nanos()
    ));
    fs::create_dir(&path)?;
    let work = Tmp(path);
    let db = work.0.join("snooze.sqlite");
    let wake_at = time.as_secs() as i64 + 2;
    let message_id = {
        let store = MailStore::open(&db)?;
        store.insert_account(&Account {
            id: "test".into(),
            email: "test@example.test".into(),
            transport: "gmail_api".into(),
            keychain_ref: "test/key".into(),
            ..Default::default()
        })?;
        store.upsert_folder(
            "test",
            &RemoteFolder {
                remote_name: "INBOX".into(),
                display_name: "Inbox".into(),
                role: Some(FolderRole::Inbox),
                delimiter: None,
            },
        )?;
        let id = fixture(&store, "old", "sender@example.test", true)?;
        store.set_notified_at(id, Some(1))?;
        store.snooze_message(id, wake_at)?;
        assert_eq!(store.unified_counts(FolderRole::Inbox)?.total, 0);
        assert_eq!(store.unified_counts(FolderRole::Snoozed)?.total, 1);
        store.upsert_gmail_message(
            "test",
            &GmailMessage {
                id: "newer".into(),
                labels: vec!["INBOX".into()],
                metadata: MessageMetadata {
                    received_at: 100,
                    ..Default::default()
                },
            },
        )?;
        id
    };
    tokio::time::sleep(Duration::from_secs(2)).await;
    {
        let store = Arc::new(MailStore::open(&db)?);
        let (events, mut rx) = tokio::sync::broadcast::channel(8);
        let scheduler = SnoozeScheduler::new(store.clone(), Arc::new(events));
        let (cancel, stop) = tokio::sync::watch::channel(false);
        let task = tokio::spawn(async move { scheduler.run_until(stop).await });
        let event = tokio::time::timeout(Duration::from_millis(500), rx.recv()).await??;
        assert_eq!(
            event,
            MailEvent::NewMessages {
                account_id: "test".into(),
                message_ids: vec![message_id]
            }
        );
        let first = store.list_messages_page(None, Some(FolderRole::Inbox), 0, None, 1)?;
        assert_eq!(first.items[0].id, message_id);
        assert_eq!(first.items[0].received_at, 0);
        assert_eq!(
            first.items[0].list_sort_at,
            first.next_cursor.unwrap().received_at
        );
        assert!(first.items[0].list_sort_at > first.items[0].received_at);
        assert!(!first.items[0].is_read);
        let second =
            store.list_messages_page(None, Some(FolderRole::Inbox), 0, first.next_cursor, 1)?;
        assert_eq!(second.items[0].gmail_id.as_deref(), Some("newer"));
        assert!(store.list_snoozed_messages(10, 0)?.is_empty());
        cancel.send(true)?;
        task.await?;
    }
    let system = Arc::new(System::default());
    let dispatcher = NotificationDispatcher::new(system.clone());
    let config = NotificationSettings {
        system_enabled: true,
        ..Default::default()
    };
    for expected in [1, 0] {
        let store = Arc::new(MailStore::open(&db)?);
        let (events, _) = tokio::sync::broadcast::channel(8);
        let scheduler = SnoozeScheduler::new(store.clone(), Arc::new(events));
        assert_eq!(scheduler.process_due_once()?, 0);
        assert_eq!(store.unnotified_snooze_wakeups()?.len(), expected);
        let report = dispatcher
            .handle_new_messages(&store, "test", &[message_id], &config, None, 600)
            .await?;
        assert_eq!(report.system_delivered, expected);
    }
    assert_eq!(system.delivered.lock().unwrap().len(), 1);
    Ok(())
}

#[tokio::test]
async fn listener_rescans_after_lag_and_survives_a_failed_batch() -> StoreResult<()> {
    struct Sink {
        failing_id: i64,
        events: mpsc::UnboundedSender<i64>,
    }
    impl SystemNotificationSink for Sink {
        fn notify(&self, notification: SystemNotification) -> Result<(), String> {
            self.events.send(notification.message_id).unwrap();
            assert_ne!(
                notification.message_id, self.failing_id,
                "test batch failure"
            );
            Ok(())
        }
    }
    let store = MailStore::open_in_memory()?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() as i64;
    store.insert_account(&Account {
        id: "test".into(),
        email: "test@example.test".into(),
        transport: "gmail_api".into(),
        keychain_ref: "test/key".into(),
        initial_sync_done_at: Some(now - 60),
        ..Default::default()
    })?;
    store.upsert_folder(
        "test",
        &RemoteFolder {
            remote_name: "INBOX".into(),
            display_name: "Inbox".into(),
            role: Some(FolderRole::Inbox),
            delimiter: None,
        },
    )?;
    let lost = store.upsert_gmail_message(
        "test",
        &GmailMessage {
            id: "lost".into(),
            labels: vec!["INBOX".into(), "UNREAD".into()],
            metadata: MessageMetadata {
                received_at: now,
                thread_key: "lost".into(),
                ..Default::default()
            },
        },
    )?;
    let failing = fixture(&store, "fails", "test@example.test", false)?;
    let next = fixture(&store, "next", "test@example.test", false)?;
    let event = |id| MailEvent::NewMessages {
        account_id: "test".into(),
        message_ids: vec![id],
    };
    let (events, rx) = tokio::sync::broadcast::channel(1);
    events.send(event(lost))?;
    events.send(MailEvent::OutboxUpdated {
        account_id: "test".into(),
    })?;
    let (tx, mut deliveries) = mpsc::unbounded_channel();
    let dispatcher = NotificationDispatcher::new(Arc::new(Sink {
        failing_id: failing,
        events: tx,
    }));
    let config = NotificationSettings {
        system_enabled: true,
        ..Default::default()
    };
    let task = tokio::spawn(async move {
        dispatcher
            .run_notification_listener(store, rx, config, None, || 600)
            .await
    });
    for id in [lost, failing, next] {
        if id != lost {
            events.send(event(id))?;
        }
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(2), deliveries.recv()).await?,
            Some(id)
        );
    }
    drop(events);
    task.await??;
    Ok(())
}

#[tokio::test]
async fn filters_and_atomic_claim_prevent_initial_flood_and_restart_duplicates() -> StoreResult<()>
{
    let path = std::env::temp_dir().join(format!(
        "simplemail-notify-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    fs::create_dir(&path)?;
    let work = Tmp(path);
    let db = work.0.join("notification.sqlite");
    let store = MailStore::open(&db)?;
    store.insert_account(&Account {
        id: "test".into(),
        email: "test@example.test".into(),
        display_name: "Example Account".into(),
        transport: "gmail_api".into(),
        keychain_ref: "test/key".into(),
        ..Default::default()
    })?;
    store.upsert_contact(&Contact {
        email: "blocked@example.test".into(),
        is_blocked: true,
        ..Default::default()
    })?;
    let initial = fixture(&store, "initial", "private@example.test", false)?;
    let blocked = fixture(&store, "blocked", "Blocked@example.test", false)?;
    let read = fixture(&store, "read", "private@example.test", true)?;
    let recent = fixture(&store, "new", "private@example.test", false)?;
    let system = Arc::new(System::default());
    let dispatcher = NotificationDispatcher::new(system.clone());
    let mut config = NotificationSettings {
        system_enabled: true,
        dnd_enabled: true,
        dnd_start_minute: 23 * 60,
        dnd_end_minute: 7 * 60,
        ..Default::default()
    };
    assert!(config.in_do_not_disturb(90));
    assert!(!config.in_do_not_disturb(600));
    assert!(config.in_do_not_disturb(23 * 60));
    assert!(!config.in_do_not_disturb(7 * 60));
    assert_eq!(
        dispatcher
            .handle_new_messages(&store, "test", &[initial], &config, None, 600)
            .await?
            .claimed,
        0
    );
    store.set_initial_sync_done_at("test", Some(100))?;
    assert_eq!(
        dispatcher
            .handle_new_messages(&store, "test", &[recent], &config, None, 90)
            .await?
            .claimed,
        0
    );
    config.enabled_accounts = Some(vec!["other".into()]);
    assert_eq!(
        dispatcher
            .handle_new_messages(&store, "test", &[recent], &config, None, 600)
            .await?
            .claimed,
        0
    );
    config.enabled_accounts = None;
    config.dnd_start_minute = 12 * 60;
    config.dnd_end_minute = 14 * 60;
    assert!(config.in_do_not_disturb(13 * 60));
    assert!(!config.in_do_not_disturb(14 * 60));
    let messages = [blocked, read, recent, recent];
    let (report, other) = tokio::try_join!(
        dispatcher.handle_new_messages(&store, "test", &messages, &config, None, 600),
        dispatcher.handle_new_messages(&store, "test", &messages, &config, None, 600),
    )?;
    assert_eq!(report.system_delivered + other.system_delivered, 1);
    assert_eq!(report.claimed + other.claimed, 1);
    assert_eq!(
        system.delivered.lock().unwrap().as_slice(),
        &[SystemNotification {
            account_id: "test".into(),
            message_id: recent,
            is_outbox_failure: false,
            title: "Private sender".into(),
            body: "Confidential subject".into(),
            group: "Example Account".into(),
        }]
    );
    assert!(store.message(initial)?.unwrap().notified_at.is_none());
    assert!(store.message(blocked)?.unwrap().notified_at.is_none());
    assert!(store.message(read)?.unwrap().notified_at.is_none());
    drop(store);

    let reopened = MailStore::open(db)?;
    assert_eq!(
        fixture(&reopened, "new", "private@example.test", false)?,
        recent
    );
    assert!(reopened.message(recent)?.unwrap().notified_at.is_some());
    let restarted = NotificationDispatcher::new(system.clone());
    assert_eq!(
        restarted
            .handle_new_messages(&reopened, "test", &[recent], &config, None, 600)
            .await?
            .claimed,
        0
    );
    assert_eq!(system.delivered.lock().unwrap().len(), 1);

    let fail = NotificationDispatcher::new(Arc::new(System {
        fail: true,
        ..Default::default()
    }));
    let message = fixture(&reopened, "will-fail", "private@example.test", false)?;
    config.bark_enabled = true;
    let report = fail
        .handle_new_messages(&reopened, "test", &[message], &config, None, 600)
        .await?;
    assert_eq!(
        (report.claimed, report.system_failed, report.bark_failed),
        (1, 1, 1)
    );
    assert_eq!(
        restarted
            .handle_new_messages(&reopened, "test", &[message], &config, None, 600)
            .await?
            .claimed,
        0
    );
    assert!(restarted.notify_outbox_failed("test", 40, "Check Sent before retrying", &config, 600));
    assert_eq!(
        system.delivered.lock().unwrap().last().unwrap().body,
        "Check Sent before retrying"
    );
    Ok(())
}

#[tokio::test]
async fn bark_transmits_encrypted_json_in_all_modes_and_redacts_failures() -> StoreResult<()> {
    let (out, mut bodies) = mpsc::unbounded_channel();
    let server = MockHttp::start(move |request| {
        assert!(request.line.starts_with("POST /push-prefix/device-token "));
        assert_eq!(request.headers["content-type"], "application/json");
        out.send(request.body).unwrap();
        (200, json!({"code":200}))
    })
    .await?;
    let mut config = NotificationSettings {
        bark_server_url: format!("{}/push-prefix", server.origin),
        ..Default::default()
    };
    let mut secrets = BarkSecrets {
        device_key: "device-token".into(),
        encryption_key: "a".repeat(32),
    };
    let payload = BarkPayload {
        title: "Alice Fixture".into(),
        body: "Secret subject".into(),
        group: "Account Fixture".into(),
    };
    for (algorithm, key_len, iv_len) in [
        (BarkAlgorithm::Aes256Cbc, 32, 16),
        (BarkAlgorithm::Aes256Gcm, 32, 12),
        (BarkAlgorithm::Aes128Cbc, 16, 16),
        (BarkAlgorithm::Aes128Gcm, 16, 12),
    ] {
        config.bark_algorithm = algorithm;
        secrets.encryption_key = "a".repeat(key_len);
        let client = BarkClient::new(&config)?;
        client.push(&secrets, &payload).await?;
        let raw = bodies.recv().await.unwrap();
        assert!(
            !raw.contains(&payload.title)
                && !raw.contains(&payload.body)
                && !raw.contains(&payload.group)
        );
        let encrypted: Value = serde_json::from_str(&raw)?;
        let iv = encrypted["iv"].as_str().unwrap();
        assert_eq!(iv.len(), iv_len);
        assert!(iv.bytes().all(|byte| byte.is_ascii_alphanumeric()));
        assert_eq!(
            decrypt_payload(
                algorithm,
                secrets.encryption_key.as_bytes(),
                iv,
                encrypted["ciphertext"].as_str().unwrap()
            )?,
            payload
        );
        client.push(&secrets, &payload).await?;
        assert_ne!(raw, bodies.recv().await.unwrap());
    }
    config.bark_algorithm = BarkAlgorithm::None;
    BarkClient::new(&config)?.push(&secrets, &payload).await?;
    assert_eq!(
        serde_json::from_str::<BarkPayload>(&bodies.recv().await.unwrap())?,
        payload
    );
    send_test_push(&config, &secrets).await?;
    assert_eq!(
        serde_json::from_str::<BarkPayload>(&bodies.recv().await.unwrap())?.body,
        "Test notification"
    );

    config.bark_algorithm = BarkAlgorithm::Aes256Cbc;
    let err = BarkClient::new(&config)?
        .push(&secrets, &payload)
        .await
        .unwrap_err();
    assert_eq!(err, BarkError::InvalidKey);
    assert!(bodies.try_recv().is_err());
    let rejected = MockHttp::start(|_| (404, json!({"message":"device-token"}))).await?;
    config.bark_server_url = rejected.origin.clone();
    secrets.encryption_key = "a".repeat(32);
    let err = BarkClient::new(&config)?
        .push(&secrets, &payload)
        .await
        .unwrap_err();
    assert!(!err.to_string().contains(&secrets.device_key));
    assert!(!err.to_string().contains(&secrets.encryption_key));
    Ok(())
}

#[test]
fn serialized_notification_settings_exclude_runtime_proxy_credentials() -> StoreResult<()> {
    let store = MailStore::open_in_memory()?;
    let config = NotificationSettings {
        bark_proxy: Proxy::Socks5 {
            host: "proxy.example.test".into(),
            port: 1080,
            credentials: Some(("proxy-user".into(), "proxy-secret".into())),
        },
        ..Default::default()
    };
    store.set_setting("notifications", &config)?;
    let serialized: Value = store.setting("notifications")?.unwrap();
    assert!(!serialized.to_string().contains("proxy-secret"));
    assert!(!serialized.to_string().contains("proxy-user"));
    let settings: NotificationSettings = serde_json::from_value(serialized)?;
    assert!(matches!(
        settings.bark_proxy,
        Proxy::Socks5 {
            credentials: None,
            ..
        }
    ));
    assert_eq!(settings.bark_algorithm, BarkAlgorithm::Aes256Cbc);
    assert!(!settings.bark_include_snippet);
    Ok(())
}
