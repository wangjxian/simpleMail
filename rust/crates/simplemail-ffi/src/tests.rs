use super::*;
use std::{
    collections::HashMap,
    fmt::Write,
    path::PathBuf,
    sync::{Arc, Mutex},
};

const SHORT_ENGLISH: &str = "This is a sample email for testing.";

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
    fn detect_source_language(&self, text: String) -> Option<String> {
        (text.trim() == SHORT_ENGLISH).then(|| "en".into())
    }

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

#[test]
fn engine_two_mib_stacks_handle_mime_translation_and_sqlite() {
    const TEXT: &str = "Stack safety fixture";
    const MIME_DEPTH: usize = 3_000;

    let fixture = Fixture::new();
    let runtime = crate::runtime::build_runtime().unwrap();
    let exercise = |db_path| {
        use simplemail_mime::{parse_and_sanitize, rehydrate_tagged_translation};

        let leaf = format!("Content-Type: text/html; charset=utf-8\r\n\r\n<p><b>{TEXT}</b></p>");
        let mut multipart = String::new();
        for depth in 0..MIME_DEPTH {
            write!(
                multipart,
                "Content-Type: multipart/mixed; boundary=part{depth}\r\n\r\n--part{depth}\r\n"
            )
            .unwrap();
        }
        multipart.push_str(&leaf);
        for depth in (0..MIME_DEPTH).rev() {
            write!(multipart, "\r\n--part{depth}--").unwrap();
        }
        multipart.push_str("\r\n");

        let html_prefix = "Content-Type: text/html; charset=utf-8\r\n\r\n";
        for raw in [
            format!(
                "{html_prefix}{}<p><b>{TEXT}</b></p>{}",
                "<div>".repeat(500),
                "</div>".repeat(500)
            ),
            format!(
                "{html_prefix}{}<p>{TEXT}</p>{}",
                "<div>".repeat(600),
                "</div>".repeat(600)
            ),
            format!(
                "{html_prefix}{}{TEXT}{}",
                "<b><i><u><s>".repeat(18_000),
                "</s></u></i></b>".repeat(18_000)
            ),
            multipart,
        ] {
            let parsed = parse_and_sanitize(raw.as_bytes());
            assert_eq!(parsed.plain_text.trim(), TEXT);
            let [block] = parsed.blocks.as_slice() else {
                panic!("expected one translation block");
            };
            let restored = rehydrate_tagged_translation(block, &block.template);
            assert!(!restored.used_fallback);
            assert!(restored.html.contains(TEXT));
        }

        let store = core::store::MailStore::open(db_path).unwrap();
        store.set_setting("stack_test", &TEXT).unwrap();
        assert_eq!(
            store.setting::<String>("stack_test").unwrap().as_deref(),
            Some(TEXT)
        );
        store.shrink_memory().unwrap();
        assert_eq!(
            store.setting::<String>("stack_test").unwrap().as_deref(),
            Some(TEXT)
        );
    };

    let worker_db = fixture.0.join("worker.db");
    let blocking_db = fixture.0.join("blocking.db");
    let worker = runtime.spawn(async move { exercise(worker_db) });
    let blocking = runtime.spawn_blocking(move || exercise(blocking_db));
    runtime.block_on(async {
        worker.await.unwrap();
        blocking.await.unwrap();
    });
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
        color_hex: None,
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
    let old_client = "fixture-old.apps.googleusercontent.com";
    let new_client = "fixture-new.apps.googleusercontent.com";
    engine
        .state()
        .unwrap()
        .store
        .set_setting(
            "general",
            &serde_json::json!({"recall_delay_secs": 18, "google_client_id": old_client}),
        )
        .unwrap();
    let previous = engine.get_general_settings().unwrap();
    assert_eq!(previous.recall_delay_secs, 18);
    assert_eq!(previous.google_client_id, old_client);
    let general = FfiGeneralSettings {
        recall_delay_secs: 24,
        google_client_id: format!(" {new_client}\n"),
        ..previous
    };
    engine.save_general_settings(general).await.unwrap();
    let mut invalid = engine.get_general_settings().unwrap();
    invalid.google_client_id = "not-a-client-id".into();
    assert!(engine.save_general_settings(invalid).await.is_err());
    let translation = FfiTranslationSettings {
        target_lang: "ja".into(),
        ..Default::default()
    };
    engine.save_translation_settings(translation).unwrap();
    assert!(matches!(
        engine.test_translation(SHORT_ENGLISH.into()).await,
        Err(MailError::LanguagePackMissing { source_lang, target_lang })
            if source_lang == "en" && target_lang == "ja"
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
    let saved = engine.get_general_settings().unwrap();
    assert_eq!(saved.recall_delay_secs, 24);
    assert_eq!(saved.google_client_id, new_client);
    assert_eq!(engine.get_translation_settings().unwrap().target_lang, "ja");
    assert!(engine.get_notification_settings().unwrap().system_enabled);
    assert_eq!(
        engine.get_notification_settings().unwrap().dnd_start_minute,
        100
    );
    engine.shutdown().await;
}

#[tokio::test]
async fn bark_standard_mode_accepts_an_https_server_and_device_key_only() {
    let bridge = Bridge::default();
    let fixture = Fixture::new();
    let engine = fixture.open(&bridge).await;
    bridge
        .set_secret(
            "notification:bark:device_key".into(),
            "fixture-device".into(),
        )
        .unwrap();
    let mut settings = FfiNotificationSettings {
        bark_enabled: true,
        bark_algorithm: "none".into(),
        bark_server_url: "https://bark.example.test/push".into(),
        ..Default::default()
    };
    engine.save_notification_settings(settings.clone()).unwrap();

    let state = engine.state().unwrap();
    let config = state.notification_config(&engine).unwrap();
    assert!(config.bark_enabled);
    assert_eq!(
        config.bark_algorithm,
        simplemail_notify::BarkAlgorithm::None
    );
    let secrets = state.bark_secrets(config.bark_algorithm).unwrap();
    assert_eq!(secrets.device_key, "fixture-device");
    assert!(secrets.encryption_key.is_empty());
    assert!(
        state
            .bark_secrets(simplemail_notify::BarkAlgorithm::Aes256Cbc)
            .is_err()
    );

    settings.bark_server_url = "http://bark.example.test/push".into();
    assert!(engine.save_notification_settings(settings).is_err());
    engine.shutdown().await;
}

#[tokio::test]
async fn gmail_reauthorization_rebinds_the_refresh_token_to_the_new_client() {
    let bridge = Bridge::default();
    let fixture = Fixture::new();
    let engine = fixture.open(&bridge).await;
    let state = engine.state().unwrap();
    let old_key = "account:gmail:oauth_refresh";
    let original = core::store::Account {
        id: "gmail".into(),
        email: "reader@example.test".into(),
        transport: "gmail_api".into(),
        provider_id: "gmail".into(),
        oauth_client_id: Some("previous.apps.googleusercontent.com".into()),
        keychain_ref: old_key.into(),
        sync_paused: true,
        gmail_history_id: Some("42".into()),
        initial_sync_done_at: Some(123),
        ..Default::default()
    };
    state.store.insert_account(&original).unwrap();
    bridge
        .set_secret(old_key.into(), "old-refresh".into())
        .unwrap();
    assert!(
        engine
            .reauthorize_gmail(
                "gmail".into(),
                "invalid".into(),
                "new-refresh".into(),
                "access".into()
            )
            .await
            .is_err()
    );
    assert_eq!(state.account("gmail").unwrap(), original);
    assert_eq!(
        bridge.get_secret(old_key.into()).unwrap().as_deref(),
        Some("old-refresh")
    );

    let client = "fixed.apps.googleusercontent.com";
    engine
        .reauthorize_gmail(
            "gmail".into(),
            client.into(),
            "new-refresh".into(),
            "access".into(),
        )
        .await
        .unwrap();
    let updated = state.account("gmail").unwrap();
    assert_eq!(updated.oauth_client_id.as_deref(), Some(client));
    assert_eq!(
        bridge
            .get_secret(updated.keychain_ref.clone())
            .unwrap()
            .as_deref(),
        Some("new-refresh")
    );
    assert_eq!(bridge.get_secret(old_key.into()).unwrap(), None);
    assert_eq!(updated.gmail_history_id, original.gmail_history_id);
    assert_eq!(updated.initial_sync_done_at, original.initial_sync_done_at);
    assert!(updated.sync_paused);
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
    let trash = store
        .upsert_folder(
            &account.id,
            &RemoteFolder {
                remote_name: "Trash".into(),
                display_name: "Trash".into(),
                role: Some(FolderRole::Trash),
                delimiter: None,
            },
        )
        .unwrap();
    let mut stale = FfiFolder::from(store.folder(trash).unwrap().unwrap());
    stale.account_id = "other".into();
    assert!(
        matches!(engine.preview_empty_folder(stale).await, Err(MailError::Failed { message }) if message.contains("文件夹已变更"))
    );
    engine.set_messages_starred(vec![id], true).unwrap();
    let pending = engine.pending_sync().unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].account_id, account.id);
    assert_eq!(pending[0].count, 1);
    assert!(pending[0].reason.is_none());
    assert!(engine.retry_pending(account.id).is_err());
    engine.shutdown().await;
}

#[tokio::test]
async fn account_colors_are_validated_assigned_and_persisted() {
    let bridge = Bridge::default();
    let fixture = Fixture::new();
    let engine = fixture.open(&bridge).await;
    let invalid_colors = [
        "#fff",
        "blue",
        "#12345z",
        "#1234567",
        "javascript:alert(1)",
        "",
        " ",
        " #2563eb",
        "#2563eb ",
        "#2563eb\n",
        "\t#2563eb",
        "#2563eb\0",
        "\u{00a0}#2563eb",
        "#2563eb\u{3000}",
    ];
    for invalid in invalid_colors {
        let mut input = account("invalid-color@example.test");
        input.color_hex = Some(invalid.into());
        assert!(matches!(
            engine.add_direct_account(input, "fixture-key".into()).await,
            Err(MailError::Failed { message }) if message == "Account color must use #RRGGBB"
        ));
    }
    assert!(matches!(
        engine.add_gmail_account(GmailAccountInput {
            email: "gmail-color@example.test".into(),
            display_name: "Gmail test".into(),
            sender_name: String::new(),
            client_id: "fixture.apps.googleusercontent.com".into(),
            proxy_id: None,
            color_hex: Some("blue".into()),
        }, "fixture-key".into(), "fixture-token".into()).await,
        Err(MailError::Failed { message }) if message == "Account color must use #RRGGBB"
    ));
    assert!(bridge.0.lock().unwrap().is_empty());

    let mut added = Vec::new();
    for (index, expected) in [
        "#2563EB", "#DC2626", "#D97706", "#059669", "#7C3AED", "#DB2777", "#0891B2", "#4F46E5",
    ]
    .into_iter()
    .enumerate()
    {
        let mut input = account(&format!("color-{index}@example.test"));
        input.color_hex = (index == 0).then(|| "#2563eb".into());
        let account = engine
            .add_direct_account(input, "fixture-key".into())
            .await
            .unwrap();
        assert_eq!(account.color_hex, expected);
        engine
            .set_account_sync_paused(account.id.clone(), true)
            .await
            .unwrap();
        added.push(account);
    }
    let exhausted = engine
        .add_direct_account(account("color-8@example.test"), "fixture-key".into())
        .await
        .unwrap();
    assert!(
        added
            .iter()
            .any(|account| account.color_hex == exhausted.color_hex)
    );
    engine
        .set_account_sync_paused(exhausted.id, true)
        .await
        .unwrap();
    let update = |color_hex| UpdateAccountInput {
        id: added[0].id.clone(),
        display_name: "Updated".into(),
        sender_name: String::new(),
        proxy_id: None,
        signature_html: String::new(),
        imap: None,
        smtp: None,
        color_hex,
    };
    for invalid in invalid_colors {
        assert!(matches!(
            engine.update_account(update(Some(invalid.into())), None).await,
            Err(MailError::Failed { message }) if message == "Account color must use #RRGGBB"
        ));
    }
    assert_eq!(
        engine
            .update_account(update(None), None)
            .await
            .unwrap()
            .color_hex,
        "#2563EB"
    );
    assert_eq!(
        engine
            .update_account(update(Some("#ab123f".into())), None)
            .await
            .unwrap()
            .color_hex,
        "#AB123F",
    );

    engine.release_memory();
    engine.shutdown().await;
    drop(engine);
    let engine = fixture.open(&bridge).await;
    let find =
        |accounts: Vec<FfiAccount>| accounts.into_iter().find(|a| a.id == added[0].id).unwrap();
    assert_eq!(find(engine.list_accounts().unwrap()).color_hex, "#AB123F");
    engine.shutdown().await;
}

#[tokio::test]
async fn legacy_account_color_is_stable_without_rewriting_the_database() {
    let fixture = Fixture::new();
    let bridge = Bridge::default();
    core::store::MailStore::open(fixture.0.join("mail.db"))
        .unwrap()
        .insert_account(&core::store::Account {
            id: "legacy".into(),
            email: "legacy@example.test".into(),
            keychain_ref: "fixture:legacy".into(),
            provider_id: "custom".into(),
            transport: "imap_smtp".into(),
            sync_paused: true,
            ..Default::default()
        })
        .unwrap();
    let mut color = None;
    for _ in 0..2 {
        let engine = fixture.open(&bridge).await;
        let accounts = engine.list_accounts().unwrap();
        let hex = &accounts[0].color_hex;
        assert_eq!(hex.len(), 7);
        assert!(hex.starts_with('#'));
        assert!(
            hex.as_bytes()[1..]
                .iter()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_lowercase())
        );
        assert_eq!(color.get_or_insert_with(|| hex.clone()), hex);
        let endpoints = account("legacy@example.test");
        let updated = engine
            .update_account(
                UpdateAccountInput {
                    id: "legacy".into(),
                    display_name: "Legacy account".into(),
                    sender_name: String::new(),
                    signature_html: String::new(),
                    proxy_id: None,
                    imap: endpoints.imap,
                    smtp: endpoints.smtp,
                    color_hex: None,
                },
                Some("fixture-key".into()),
            )
            .await
            .unwrap();
        assert_eq!(&updated.color_hex, hex);
        let stored = engine
            .state()
            .unwrap()
            .store
            .account("legacy")
            .unwrap()
            .unwrap();
        assert!(stored.color_hex.is_empty());
        engine.shutdown().await;
    }
}

#[tokio::test]
async fn keyset_ffi_filters_and_marks_folder_read() {
    use crate::core::provider::{FolderRole, MessageMetadata, RemoteFolder};

    let bridge = Bridge::default();
    let fixture = Fixture::new();
    let engine = fixture.open(&bridge).await;
    let account = engine
        .add_direct_account(account("reader@example.test"), "fixture-key".into())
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
    let first = store
        .upsert_imap_message(
            inbox,
            1,
            &MessageMetadata {
                thread_key: "root@example.test".into(),
                ..Default::default()
            },
        )
        .unwrap();
    let second = store
        .upsert_imap_message(
            inbox,
            2,
            &MessageMetadata {
                thread_key: "root@example.test".into(),
                subject: "电子发票报销".into(),
                from_addr: "finance@example.test".into(),
                is_starred: true,
                has_attachments: true,
                ..Default::default()
            },
        )
        .unwrap();
    for filter in [
        FfiMessageListFilter {
            starred_only: true,
            ..Default::default()
        },
        FfiMessageListFilter {
            has_attachments: true,
            ..Default::default()
        },
    ] {
        let page = engine
            .list_messages_page(
                MessageListScope::Folder { folder_id: inbox },
                filter,
                None,
                2,
            )
            .unwrap();
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].id, second);
        assert!(!page.has_more);
    }
    let scope = || MessageListScope::Unified {
        role: "inbox".into(),
    };
    let unread = || FfiMessageListFilter {
        unread_only: true,
        ..Default::default()
    };
    let page = engine
        .list_messages_page(scope(), unread(), None, 1)
        .unwrap();
    assert_eq!(page.items[0].id, second);
    assert!(page.has_more);
    let page = engine
        .list_messages_page(scope(), unread(), page.next_cursor, 1)
        .unwrap();
    assert_eq!(page.items[0].id, first);
    assert!(page.next_cursor.is_none());
    assert!(!page.has_more);
    engine.mark_folder_all_read(inbox).unwrap();
    assert_eq!(engine.unified_counts().unwrap().inbox, 0);
    assert!(
        engine
            .list_messages_page(scope(), unread(), None, 1)
            .unwrap()
            .items
            .is_empty()
    );
    let found = engine
        .search_local(
            "发票".into(),
            Some(account.id.clone()),
            false,
            true,
            10,
            None,
        )
        .unwrap();
    assert_eq!(found.items[0].id, second);
    assert_eq!(
        engine
            .list_thread_messages(second)
            .unwrap()
            .into_iter()
            .map(|m| m.id)
            .collect::<Vec<_>>(),
        [first, second]
    );
    engine
        .set_sender_focus_override("finance@example.test".into(), Some(false))
        .unwrap();
    let focused = engine
        .list_messages_page(
            scope(),
            FfiMessageListFilter {
                focus: FfiFocusFilter::Other,
                grouped_threads: true,
                ..Default::default()
            },
            None,
            10,
        )
        .unwrap();
    assert_eq!(focused.items[0].id, second);
    assert_eq!(focused.items[0].thread_count, 2);
    assert!(
        matches!(engine.archive_messages(vec![second]), Err(MailError::ArchiveFolderMissing { account_id }) if account_id == account.id)
    );
    let state = engine.state().unwrap();
    let mut stale_settings = state.account(&account.id).unwrap();
    {
        let _changes = state.changes.lock().await;
        tokio::time::timeout(
            std::time::Duration::from_secs(2),
            engine.disable_archive(account.id.clone()),
        )
        .await
        .expect("archive mode must not wait for unrelated account changes")
        .unwrap();
    }
    stale_settings.display_name = "Edited while disabling archive".into();
    store.update_account(&stale_settings).unwrap();
    assert_eq!(
        state.account(&account.id).unwrap().display_name,
        stale_settings.display_name
    );
    assert_eq!(engine.list_accounts().unwrap()[0].archive_mode, "disabled");
    assert!(
        matches!(engine.archive_messages(vec![second]), Err(MailError::ArchiveDisabled { account_id }) if account_id == account.id)
    );
    assert!(
        engine
            .set_account_archive_mode(account.id.clone(), "folder".into())
            .await
            .is_err()
    );
    let mut events = engine.state().unwrap().events.subscribe();
    engine
        .set_account_archive_mode(account.id.clone(), "auto".into())
        .await
        .unwrap();
    let events: Vec<_> = std::iter::from_fn(|| events.try_recv().ok()).collect();
    assert!(events.contains(&core::provider::MailEvent::AccountsUpdated));
    assert!(events.contains(&core::provider::MailEvent::FoldersUpdated {
        account_id: account.id.clone()
    }));
    assert_eq!(engine.list_accounts().unwrap()[0].archive_mode, "auto");
    assert!(matches!(
        engine.archive_messages(vec![second]),
        Err(MailError::ArchiveFolderMissing { .. })
    ));
    let wake_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
        + 60;
    engine.snooze_messages(vec![second], wake_at).unwrap();
    let snoozed = engine
        .list_messages_page(
            MessageListScope::Unified {
                role: "snoozed".into(),
            },
            Default::default(),
            None,
            10,
        )
        .unwrap();
    assert_eq!(snoozed.items[0].id, second);
    assert_eq!(snoozed.items[0].snooze_wake_at, Some(wake_at));
    assert!(snoozed.items[0].is_read);
    assert_eq!(engine.unified_counts().unwrap().snoozed, 1);
    engine.unsnooze_messages(vec![second]).unwrap();
    assert_eq!(engine.unified_counts().unwrap().snoozed, 0);
    let restored = engine.message_summary(second).unwrap().unwrap();
    assert!(restored.is_read);
    assert!(restored.snooze_wake_at.is_none());
    engine.shutdown().await;
}

#[tokio::test]
async fn thread_member_ids_are_scoped_by_account_and_mailbox() {
    use crate::core::provider::{FolderRole, MessageMetadata, RemoteFolder};

    let fixture = Fixture::new();
    let engine = fixture.open(&Bridge::default()).await;
    let primary = engine
        .add_direct_account(account("primary@example.test"), "fixture-key".into())
        .await
        .unwrap();
    let other = engine
        .add_direct_account(account("other@example.test"), "fixture-key".into())
        .await
        .unwrap();
    for owner in [&primary, &other] {
        engine
            .set_account_sync_paused(owner.id.clone(), true)
            .await
            .unwrap();
    }
    let store = &engine.state().unwrap().store;
    let folder = |owner: &str, role: FolderRole| {
        store
            .upsert_folder(
                owner,
                &RemoteFolder {
                    remote_name: role.as_str().into(),
                    display_name: role.as_str().into(),
                    role: Some(role),
                    delimiter: None,
                },
            )
            .unwrap()
    };
    let add = |folder_id, uid| {
        store
            .upsert_imap_message(
                folder_id,
                uid,
                &MessageMetadata {
                    thread_key: "shared@example.test".into(),
                    is_starred: true,
                    has_attachments: true,
                    ..Default::default()
                },
            )
            .unwrap()
    };
    let inbox = folder(&primary.id, FolderRole::Inbox);
    let older = add(inbox, 1);
    let latest = add(inbox, 2);
    let sent = add(folder(&primary.id, FolderRole::Sent), 1);
    let cross_account = add(folder(&other.id, FolderRole::Inbox), 1);
    let unified = || MessageListScope::Unified {
        role: "inbox".into(),
    };
    assert_eq!(
        engine
            .thread_member_ids(vec![latest, older, latest], unified())
            .unwrap(),
        [older, latest]
    );
    assert_eq!(
        engine
            .thread_member_ids(
                vec![latest],
                MessageListScope::Unified { role: "all".into() }
            )
            .unwrap(),
        [older, latest, sent]
    );

    let members = engine
        .thread_member_ids(vec![latest], MessageListScope::Folder { folder_id: inbox })
        .unwrap();
    engine.mark_messages_read(members.clone(), true).unwrap();
    engine.set_messages_starred(members, false).unwrap();
    let grouped = engine
        .list_messages_page(
            unified(),
            FfiMessageListFilter {
                grouped_threads: true,
                ..Default::default()
            },
            None,
            10,
        )
        .unwrap();
    let row = grouped
        .items
        .iter()
        .find(|row| row.account_id == primary.id)
        .unwrap();
    assert_eq!(row.thread_count, 3);
    assert!(!row.thread_unread && !row.thread_starred);
    for id in [sent, cross_account] {
        let summary = engine.message_summary(id).unwrap().unwrap();
        assert!(!summary.is_read && summary.is_starred);
    }
    engine.shutdown().await;
}
