use super::*;
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex},
};

#[derive(Clone, Default)]
struct Bridge(Arc<Mutex<HashMap<String, String>>>);

impl SystemProxyResolver for Bridge {
    fn resolve(&self, _: String) -> Result<ProxyOptions, MailError> {
        Ok(ProxyOptions::Direct)
    }
}
impl SecretStore for Bridge {
    fn get_secret(&self, key: String) -> Result<Option<String>, MailError> {
        Ok(self.0.lock().unwrap().get(&key).cloned())
    }
    fn set_secret(&self, key: String, value: String) -> Result<(), MailError> {
        self.0.lock().unwrap().insert(key, value);
        Ok(())
    }
    fn delete_secret(&self, key: String) -> Result<(), MailError> {
        self.0.lock().unwrap().remove(&key);
        Ok(())
    }
}
impl MailEventListener for Bridge {
    fn on_event(&self, _: FfiMailEvent) {}
}
impl SystemNotificationBridge for Bridge {
    fn deliver_notification(&self, _: FfiSystemNotification) -> Result<(), MailError> {
        Ok(())
    }
    fn local_minute(&self) -> u16 {
        720
    }
}
#[async_trait::async_trait]
impl AppleTranslatorBridge for Bridge {
    async fn translate_texts(
        &self,
        source_lang: String,
        target_lang: String,
        _: Vec<String>,
    ) -> Result<Vec<String>, MailError> {
        Err(MailError::LanguagePackMissing {
            source_lang,
            target_lang,
        })
    }
}

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("simplemail-ffi-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        Self(dir)
    }

    async fn open(&self, bridge: &Bridge) -> Arc<SimpleMailEngine> {
        SimpleMailEngine::open(
            self.0.join("mail.db").to_str().unwrap().into(),
            self.0.join("cache").to_str().unwrap().into(),
            Box::new(bridge.clone()),
            Box::new(bridge.clone()),
            Arc::new(bridge.clone()),
            Box::new(bridge.clone()),
            Box::new(bridge.clone()),
        )
        .await
        .unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn account(email: &str) -> DirectAccountInput {
    let endpoint = Endpoint {
        host: "127.0.0.1".into(),
        port: 1,
        starttls: false,
    };
    DirectAccountInput {
        email: email.into(),
        profile_id: "custom".into(),
        display_name: "Offline test".into(),
        sender_name: String::new(),
        proxy_id: None,
        imap: Some(endpoint.clone()),
        smtp: Some(endpoint),
    }
}

#[tokio::test]
async fn lifecycle_persists_settings_and_sweeps_orphan_outbox() {
    let bridge = Bridge::default();
    let fixture = Fixture::new();
    let orphan = fixture.0.join("cache/outbox/orphan.eml");
    std::fs::create_dir_all(orphan.parent().unwrap()).unwrap();
    std::fs::write(&orphan, b"orphan").unwrap();
    let engine = fixture.open(&bridge).await;
    assert!(!orphan.exists());
    let general = FfiGeneralSettings {
        recall_delay_secs: 24,
        ..Default::default()
    };
    engine.save_general_settings(general).await.unwrap();
    let translation = FfiTranslationSettings {
        target_lang: "ja".into(),
        ..Default::default()
    };
    engine.save_translation_settings(translation).unwrap();
    assert!(matches!(
        engine
            .test_translation("This English sentence has enough words to detect English.".into())
            .await,
        Err(MailError::LanguagePackMissing { .. })
    ));
    let notification = FfiNotificationSettings {
        system_enabled: true,
        dnd_start_minute: 100,
        ..Default::default()
    };
    engine.save_notification_settings(notification).unwrap();
    engine.shutdown().await;
    engine.shutdown().await;
    assert!(engine.list_accounts().is_err());
    drop(engine);
    let engine = fixture.open(&bridge).await;
    assert_eq!(engine.get_general_settings().unwrap().recall_delay_secs, 24);
    assert_eq!(engine.get_translation_settings().unwrap().target_lang, "ja");
    assert!(engine.get_notification_settings().unwrap().system_enabled);
    assert_eq!(
        engine.get_notification_settings().unwrap().dnd_start_minute,
        100
    );
    engine.shutdown().await;
}

#[tokio::test]
async fn account_validation_and_offline_send_link_a_recallable_draft() {
    let bridge = Bridge::default();
    let fixture = Fixture::new();
    let engine = fixture.open(&bridge).await;
    assert!(
        engine
            .add_direct_account(account("invalid"), "fixture-key".into())
            .await
            .is_err()
    );
    assert!(bridge.0.lock().unwrap().is_empty());
    let a = engine
        .add_direct_account(account("Sender@Example.test"), "fixture-key".into())
        .await
        .unwrap();
    let key = format!("account:{}:password", a.id);
    assert_eq!(
        bridge.get_secret(key.clone()).unwrap().as_deref(),
        Some("fixture-key")
    );
    assert!(
        engine
            .add_direct_account(account("SENDER@example.test"), "second-key".into())
            .await
            .is_err()
    );
    assert_eq!(engine.list_accounts().unwrap().len(), 1);
    engine
        .set_account_sync_paused(a.id.clone(), true)
        .await
        .unwrap();
    let input = FfiComposeInput {
        account_id: a.id.clone(),
        to: vec![FfiAddress {
            email: "recipient@example.test".into(),
            name: "Recipient".into(),
        }],
        cc: vec![],
        bcc: vec![FfiAddress {
            email: "hidden@example.test".into(),
            name: String::new(),
        }],
        body_html: "<p>Draft body</p>".into(),
        subject: "Draft subject".into(),
        importance: "high".into(),
        in_reply_to: None,
        references_hdr: None,
        attachments: vec![],
    };
    let staged = engine.send_message(None, input.clone()).await.unwrap();
    let draft_id = staged
        .draft_id
        .expect("every compose send must link a draft");
    assert_eq!(engine.unified_counts().unwrap().drafts, 0);
    assert_eq!(engine.unified_counts().unwrap().outbox, 1);
    assert!(
        engine
            .send_message(Some(draft_id), input.clone())
            .await
            .is_err()
    );
    engine.shutdown().await;
    drop(engine);

    let engine = fixture.open(&bridge).await;
    assert_eq!(engine.list_outbox(None).unwrap()[0].id, staged.id);
    assert_eq!(
        engine.recall_outbox(staged.id).await.unwrap(),
        Some(draft_id)
    );
    let draft = engine.get_draft(draft_id).unwrap().unwrap();
    assert_eq!(draft.input.body_html, input.body_html);
    assert_eq!(draft.input.bcc[0].email, input.bcc[0].email);
    assert_eq!(engine.unified_counts().unwrap().drafts, 1);
    assert!(engine.list_outbox(None).unwrap().is_empty());
    engine.remove_account(a.id).await.unwrap();
    assert!(bridge.get_secret(key).unwrap().is_none());
    assert!(engine.list_drafts(None).unwrap().is_empty());
    engine.shutdown().await;
}

#[tokio::test]
async fn inbox_is_protected_and_subjects_preserve_literal_markup() {
    use crate::core::provider::{FolderRole, MessageMetadata, RemoteFolder};

    let bridge = Bridge::default();
    let fixture = Fixture::new();
    let engine = fixture.open(&bridge).await;
    let account = engine
        .add_direct_account(account("sender@example.test"), "fixture-key".into())
        .await
        .unwrap();
    engine
        .set_account_sync_paused(account.id.clone(), true)
        .await
        .unwrap();
    let store = &engine.state().unwrap().store;
    let inbox = store
        .upsert_folder(
            &account.id,
            &RemoteFolder {
                remote_name: "INBOX".into(),
                display_name: "Inbox".into(),
                role: Some(FolderRole::Inbox),
                delimiter: None,
            },
        )
        .unwrap();
    let subject = "Fix <div> bug for AT&amp;T";
    let id = store
        .upsert_imap_message(
            inbox,
            1,
            &MessageMetadata {
                subject: subject.into(),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(
        engine.empty_folder(inbox).await.unwrap_err().to_string(),
        "Only Trash and Junk folders can be emptied"
    );
    let rows = engine
        .list_messages(
            MessageListScope::Folder { folder_id: inbox },
            MessageFilter::All,
            1,
            0,
        )
        .unwrap();
    assert_eq!(rows[0].id, id);
    assert_eq!(rows[0].subject, subject);
    engine.shutdown().await;
}
