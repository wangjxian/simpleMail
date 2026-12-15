use super::*;
use crate::{
    NotificationDispatcher, NotificationSettings, SystemNotification, SystemNotificationSink,
};
use simplemail_core::{provider::*, store::StoreResult, sync::SyncCoordinator};
use std::{sync::Arc, time::SystemTime};
use tokio::sync::broadcast;

#[path = "../../../../test_support/http.rs"]
mod http;

struct Inbox(u32);

impl MailProvider for Inbox {
    fn list_folders(&self) -> ProviderFuture<'_, Vec<RemoteFolder>> {
        Box::pin(async {
            Ok(vec![RemoteFolder {
                remote_name: "INBOX".into(),
                role: Some(FolderRole::Inbox),
                ..Default::default()
            }])
        })
    }
    fn sync_folder_imap<'a>(&'a self, _: &'a str, _: ImapCursor) -> ProviderFuture<'a, ImapDelta> {
        Box::pin(async move {
            Ok(ImapDelta {
                cursor: ImapCursor {
                    uid_validity: Some(17),
                    uid_next: Some(self.0 + 1),
                    ..Default::default()
                },
                messages: vec![(
                    self.0,
                    MessageMetadata {
                        rfc_message_id: Some(format!("<{}@example.test>", self.0)),
                        subject: "private".into(),
                        snippet: "private".into(),
                        from_addr: "test@example.test".into(),
                        ..Default::default()
                    },
                )],
                ..Default::default()
            })
        })
    }
    fn set_read<'a>(&'a self, _: &'a MessageLocation, _: bool) -> ProviderFuture<'a, ()> {
        unreachable!()
    }
    fn set_starred<'a>(&'a self, _: &'a MessageLocation, _: bool) -> ProviderFuture<'a, ()> {
        unreachable!()
    }
    fn move_message<'a>(
        &'a self,
        _: &'a MessageLocation,
        _: &'a str,
    ) -> ProviderFuture<'a, MoveOutcome> {
        unreachable!()
    }
    fn fetch_message_state<'a>(
        &'a self,
        _: &'a MessageLocation,
    ) -> ProviderFuture<'a, Option<RemoteMessageState>> {
        unreachable!()
    }
}

#[derive(Default)]
struct Local(std::sync::Mutex<Vec<i64>>);

impl SystemNotificationSink for Local {
    fn notify(&self, notification: SystemNotification) -> Result<(), String> {
        self.0.lock().unwrap().push(notification.message_id);
        Ok(())
    }
}

#[tokio::test]
async fn private_push_pipeline() -> StoreResult<()> {
    let root = std::env::temp_dir().join(format!(
        "push-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)?
            .as_nanos()
    ));
    std::fs::create_dir(&root)?;
    let path = root.join("mail.sqlite");
    let account = Account {
        id: "mac".into(),
        provider_id: "qq".into(),
        transport: "imap_smtp".into(),
        email: "Box@example.test".into(),
        keychain_ref: "unused".into(),
        ..Default::default()
    };
    let namespace = "a".repeat(64);
    let owner = account.push_key(&namespace).unwrap();
    let (tx, mut rx) = broadcast::channel(64);
    let store = MailStore::open(&path)?;
    store.insert_account(&account)?;
    let sync = SyncCoordinator::new(Arc::new(store.clone()), Arc::new(tx));
    sync.sync_account("mac", &Inbox(1)).await?;
    let arrivals = |rx: &mut broadcast::Receiver<MailEvent>| {
        std::iter::from_fn(|| rx.try_recv().ok())
            .filter_map(|event| match event {
                MailEvent::NewMessages { message_ids, .. } => Some(message_ids),
                _ => None,
            })
            .flatten()
            .collect::<Vec<_>>()
    };
    assert!(arrivals(&mut rx).is_empty());
    sync.sync_account("mac", &Inbox(2)).await?;
    let ids = arrivals(&mut rx);
    assert_eq!(ids.len(), 1);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let api = http::MockHttp::start(move |request| {
        assert!(request.line.starts_with("POST /event "));
        assert!(request.headers.contains_key("authorization"));
        tx.send(request.body).unwrap();
        (202, serde_json::Value::Null)
    })
    .await?;
    let mut settings = NotificationSettings {
        system_enabled: true,
        push: Some(PushChannel {
            account_id: "mac".into(),
            receiving: false,
            relay: Some(Relay {
                server: api.origin.clone(),
                owner: owner.clone(),
                namespace: namespace.clone(),
                credential: "b".repeat(64),
            }),
        }),
        ..Default::default()
    };
    let local = Arc::new(Local::default());
    let dispatcher = NotificationDispatcher::new(local.clone());
    let result = dispatcher
        .handle_new_messages(&store, "mac", &[ids[0], ids[0]], &settings, 0)
        .await?;
    assert_eq!((result.claimed, result.relay_accepted), (1, 1));
    assert_eq!(*local.0.lock().unwrap(), ids);
    let body = rx.recv().await.unwrap();
    let event: serde_json::Value = serde_json::from_str(&body)?;
    assert_eq!(event.as_object().unwrap().len(), 3);
    assert_eq!(event["badge"], 2);
    assert_eq!(event["account"], owner);
    let key = event["message"].as_str().unwrap();
    assert!(valid_key(key));
    assert_eq!(
        store
            .push_message(&account, &namespace, None, Some(key))?
            .unwrap()
            .0,
        ids[0]
    );
    assert!(
        store
            .push_message(&account, &"c".repeat(64), None, Some(key))?
            .is_none()
    );
    if let Some(file) = std::env::var_os("SM_SYNTHETIC_PUSH_EVENT") {
        use std::io::Write;
        std::fs::File::create_new(file)?.write_all(body.as_bytes())?;
    }
    drop(sync);
    drop(store);
    let store = MailStore::open(&path)?;
    assert_eq!(
        dispatcher
            .handle_new_messages(&store, "mac", &ids, &settings, 0)
            .await?
            .claimed,
        0
    );
    assert!(rx.try_recv().is_err());
    assert_eq!(*local.0.lock().unwrap(), ids);
    // The independent monitor has no local sink enabled.
    let (events, updates) = broadcast::channel(64);
    let sync = SyncCoordinator::new(Arc::new(store.clone()), Arc::new(events));
    sync.sync_account("mac", &Inbox(3)).await?;
    drop(sync);
    settings.system_enabled = false;
    dispatcher
        .run_notification_listener(store.clone(), updates, settings.clone(), || 0)
        .await?;
    let forwarded: serde_json::Value = serde_json::from_str(&rx.try_recv()?)?;
    assert_eq!(forwarded["badge"], 3);
    assert_eq!(*local.0.lock().unwrap(), ids);

    // A stale sender configuration or independent monitor must not silence this Mac.
    settings.system_enabled = true;
    let (events, mut updates) = broadcast::channel(64);
    let sync = SyncCoordinator::new(Arc::new(store.clone()), Arc::new(events));
    for (uid, receiving, stale) in [(4, false, true), (5, false, false), (6, true, false)] {
        sync.sync_account("mac", &Inbox(uid)).await?;
        let next = arrivals(&mut updates);
        assert_eq!(next.len(), 1);
        let channel = settings.push.as_mut().unwrap();
        channel.receiving = receiving;
        if stale {
            channel.relay.as_mut().unwrap().owner = "c".repeat(64);
        } else {
            channel.relay = None;
        }
        let report = dispatcher
            .handle_new_messages(&store, "mac", &next, &settings, 0)
            .await?;
        assert_eq!(report.system_delivered, usize::from(!receiving));
        assert_eq!(report.relay_unconfirmed, usize::from(stale));
        assert_eq!(report.claimed, usize::from(!receiving));
        assert!(rx.try_recv().is_err());
    }
    assert_eq!(local.0.lock().unwrap().len(), 3);
    drop(sync);
    let folder = store.folders("mac")?[0].id;
    store.update_imap_cursor(
        folder,
        ImapCursor {
            uid_validity: Some(18),
            ..Default::default()
        },
    )?;
    assert!(
        store
            .push_message(&account, &namespace, None, Some(key))?
            .is_none()
    );
    drop(store);
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn gmail_push_uses_provider_id_and_mailbox_not_sender_headers() -> StoreResult<()> {
    let namespace = "f".repeat(64);
    let mut key = None;
    for local in ["desktop", "phone"] {
        let store = MailStore::open_in_memory()?;
        let account = Account {
            id: local.into(),
            transport: "gmail_api".into(),
            provider_id: "gmail".into(),
            email: "a@example.test".into(),
            keychain_ref: "unused".into(),
            ..Default::default()
        };
        store.insert_account(&account)?;
        store.upsert_folder(
            local,
            &RemoteFolder {
                remote_name: "INBOX".into(),
                role: Some(FolderRole::Inbox),
                ..Default::default()
            },
        )?;
        let add = |id: &str| {
            store.upsert_gmail_message(
                local,
                &GmailMessage {
                    id: id.into(),
                    labels: vec!["INBOX".into()],
                    metadata: MessageMetadata {
                        rfc_message_id: Some("<same@example.test>".into()),
                        ..Default::default()
                    },
                },
            )
        };
        if local == "phone" {
            let wrong = add("wrong")?;
            assert!(
                store
                    .push_message(&account, &namespace, Some(wrong), key.as_deref())?
                    .is_none()
            );
        }
        let id = add("provider-id")?;
        let (_, value) = store
            .push_message(&account, &namespace, Some(id), None)?
            .unwrap();
        assert_eq!(&value, key.get_or_insert(value.clone()));
        assert_eq!(
            store
                .push_message(&account, &namespace, None, key.as_deref())?
                .unwrap()
                .0,
            id
        );
        let mut paused = account.clone();
        paused.sync_paused = true;
        assert!(
            store
                .push_message(&paused, &namespace, None, key.as_deref())?
                .is_none()
        );
    }
    Ok(())
}
