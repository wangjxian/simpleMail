use std::{
    fs,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering},
    },
    time::Duration,
};

use rusqlite::params;
use tokio::{
    sync::{Notify, broadcast, watch},
    time::{Instant, advance, timeout},
};
use uuid::Uuid;

use crate::{
    cache::LocalCache,
    compose::{ComposeAttachment, ComposePayload, Importance, compose_message},
    drafts::{DraftSyncer, load_local_draft, save_local_draft},
    outbox::{AlreadySendingOrSent, OutboxRunner},
    provider::{
        DraftUploadOutcome, FolderRole, MailAddress, MailEvent, MailProvider, MessageLocation,
        MessageMetadata, MoveOutcome, ProviderError, ProviderFuture, RemoteFolder,
        RemoteMessageState, SendOutcome, SentCopyStatus,
    },
    store::{
        Draft, MailStore, StoreResult, now,
        tests::{account, remote},
    },
};

struct TestDir(PathBuf);
impl TestDir {
    fn new() -> std::io::Result<Self> {
        let path = std::env::temp_dir().join(format!("simplemail-m23-{}", Uuid::new_v4()));
        fs::create_dir(&path)?;
        Ok(Self(path))
    }
}
impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Default)]
struct Server {
    send_count: AtomicUsize,
    already_sent: AtomicBool,
    reject: AtomicBool,
    drafts: Mutex<Vec<(Instant, String)>>,
    drafts_changed: Notify,
    fail_next_draft: AtomicBool,
    discarded: AtomicUsize,
}
impl MailProvider for Server {
    fn list_folders(&self) -> ProviderFuture<'_, Vec<RemoteFolder>> {
        unreachable!()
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
    fn upsert_remote_draft<'a>(
        &'a self,
        _: Option<&'a str>,
        raw: &'a [u8],
        _: &'a str,
    ) -> ProviderFuture<'a, DraftUploadOutcome> {
        Box::pin(async move {
            let raw = String::from_utf8_lossy(raw);
            let subject = raw
                .lines()
                .find_map(|line| line.strip_prefix("Subject: "))
                .unwrap();
            self.drafts
                .lock()
                .unwrap()
                .push((Instant::now(), subject.into()));
            self.drafts_changed.notify_one();
            if self.fail_next_draft.swap(false, Ordering::SeqCst) {
                return Err(ProviderError::Transient(
                    "Draft network disconnected".into(),
                ));
            }
            Ok(DraftUploadOutcome {
                remote_ref: "remote-draft".into(),
                gmail_message_id: None,
                cleanup_warning: None,
            })
        })
    }
    fn delete_remote_draft<'a>(&'a self, remote_ref: &'a str) -> ProviderFuture<'a, ()> {
        Box::pin(async move {
            assert_eq!(remote_ref, "remote-draft");
            self.discarded.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
    }
    fn send_raw_message<'a>(
        &'a self,
        from: &'a str,
        to: &'a [String],
        raw: &'a [u8],
        rfc_message_id: &'a str,
        _: Option<&'a str>,
        _: Option<bool>,
    ) -> ProviderFuture<'a, SendOutcome> {
        Box::pin(async move {
            self.send_count.fetch_add(1, Ordering::SeqCst);
            if self.reject.load(Ordering::SeqCst) {
                return Err(ProviderError::Transient("Test disconnected".into()));
            }
            assert_eq!(from, "test@example.test");
            assert_eq!(to, ["reader@example.test", "secret@example.test"]);
            assert!(!String::from_utf8_lossy(raw).contains("\r\nBcc:"));
            Ok(SendOutcome {
                rfc_message_id: rfc_message_id.into(),
                detected_sent_autosave: Some(false),
                sent_copy: SentCopyStatus::Confirmed,
            })
        })
    }
    fn find_sent_by_message_id<'a>(&'a self, _: &'a str) -> ProviderFuture<'a, bool> {
        Box::pin(async { Ok(self.already_sent.load(Ordering::SeqCst)) })
    }
}

#[test]
fn imap_draft_list_hides_only_the_matching_folder_epoch_and_uid() -> StoreResult<()> {
    let store = MailStore::open_in_memory()?;
    store.insert_account(&account("test", "imap"))?;
    let drafts = store.upsert_folder("test", &remote("Drafts", Some(FolderRole::Drafts)))?;
    store
        .write_db()?
        .execute("UPDATE folders SET uid_validity=7 WHERE id=?1", [drafts])?;
    let local = Draft {
        account_id: "test".into(),
        subject: "Same subject".into(),
        remote_ref: Some("Drafts\0".to_owned() + "7:4"),
        ..Default::default()
    };
    store.save_draft(&local)?;
    let metadata = MessageMetadata {
        subject: local.subject,
        ..Default::default()
    };
    let independent = store.upsert_imap_message(drafts, 3, &metadata)?;
    let duplicate = store.upsert_imap_message(drafts, 4, &metadata)?;

    let page = store.list_messages_page(Some(drafts), None, 0, None, 1)?;
    assert_eq!(page.items[0].id, independent);
    assert!(!page.has_more);
    assert_eq!(store.editable_drafts(Some("test"))?.len(), 1);
    assert!(store.message(duplicate)?.is_some());

    store
        .write_db()?
        .execute("UPDATE folders SET uid_validity=8 WHERE id=?1", [drafts])?;
    let page = store.list_messages_page(Some(drafts), None, 0, None, 1)?;
    assert_eq!(page.items[0].id, duplicate);
    assert!(page.has_more);
    Ok(())
}

#[test]
fn share_import_is_atomic_across_v5_upgrade_restart_and_draft_deletion() -> StoreResult<()> {
    let temp = TestDir::new()?;
    let path = temp.0.join("shares.db");
    let request = Uuid::new_v4();
    let old = {
        let store = MailStore::open(&path)?;
        store.insert_account(&account("a", "imap"))?;
        store.insert_account(&account("b", "imap"))?;
        store
            .write_db()?
            .execute_batch("DROP TABLE share_imports")?;
        save_local_draft(&store, None, "a", &payload())?
    };
    let id = {
        let store = MailStore::open(&path)?;
        assert!(!store.has_imported_share(request)?);
        store.write_db()?.execute_batch(
            "CREATE TRIGGER fail_receipt BEFORE INSERT ON share_imports
             BEGIN SELECT RAISE(ABORT,'interrupted'); END;",
        )?;
        assert!(store.save_shared_draft(request, "a", &payload()).is_err());
        assert_eq!(store.editable_drafts(None)?.len(), 1);
        assert!(!store.has_imported_share(request)?);
        store
            .write_db()?
            .execute_batch("DROP TRIGGER fail_receipt")?;
        store
            .save_shared_draft(request, "a", &payload())?
            .unwrap()
            .id
    };
    let store = MailStore::open(&path)?;
    assert!(store.has_imported_share(request)?);
    assert!(store.save_shared_draft(request, "b", &payload())?.is_none());
    assert_eq!(store.editable_drafts(None)?.len(), 2);
    assert_eq!(load_local_draft(&store, old.id, "a")?, Some(payload()));
    assert_eq!(load_local_draft(&store, id, "a")?, Some(payload()));
    store
        .write_db()?
        .execute("DELETE FROM drafts WHERE id=?1", [id])?;
    assert!(store.save_shared_draft(request, "a", &payload())?.is_none());
    assert!(
        store
            .save_shared_draft(Uuid::new_v4(), "b", &payload())?
            .is_some()
    );
    let linked: Option<i64> = store.read_db()?.query_row(
        "SELECT draft_id FROM share_imports WHERE request_id=?1",
        [request.to_string()],
        |r| r.get(0),
    )?;
    assert_eq!(linked, None);
    assert_eq!(store.active_outbox_count()?, 0);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn draft_restart_honors_last_attempt_and_retries_with_backoff() -> StoreResult<()> {
    let temp = TestDir::new()?;
    let db = temp.0.join("draft.sqlite");
    let server = Arc::new(Server::default());
    let (events, mut rx) = broadcast::channel(32);
    let events = Arc::new(events);
    let mut local = payload();
    local.to.push(MailAddress {
        email: "unfinished@".into(),
        name: String::new(),
    });
    local.attachments.push(ComposeAttachment {
        path: temp.0.join("missing.txt"),
        filename: "missing.txt".into(),
        mime_type: "text/plain".into(),
    });
    assert!(compose_message(&local, true).is_err());
    let id = {
        let store = MailStore::open(&db)?;
        store.insert_account(&account("test", "imap"))?;
        let draft = save_local_draft(&store, None, "test", &local)?;
        let first = DraftSyncer::new(store.clone(), "test".into(), server.clone(), events.clone())
            .with_test_clock(|| 30_000);
        first.flush_on_close(draft.id).await?;
        assert_eq!(
            load_local_draft(&store, draft.id, "test")?,
            Some(local.clone())
        );
        draft.id
    };
    let store = MailStore::open(&db)?;
    assert_eq!(
        store
            .read_db()?
            .query_row("SELECT last_upload_at FROM drafts WHERE id=?1", [id], |r| r
                .get::<_, i64>(0))?,
        30_000
    );
    local.subject = "New revision".into();
    save_local_draft(&store, Some(id), "test", &local)?;
    let clock = Arc::new(AtomicI64::new(89_999));
    let syncer = DraftSyncer::new(store.clone(), "test".into(), server.clone(), events)
        .with_test_clock({
            let clock = clock.clone();
            move || clock.load(Ordering::SeqCst)
        });
    server.fail_next_draft.store(true, Ordering::SeqCst);
    server.drafts_changed.notified().await; // Consume the completed first upload.
    rx.try_recv()?;
    syncer.resume_pending()?;
    tokio::task::yield_now().await;
    advance(Duration::from_secs(60)).await;
    tokio::task::yield_now().await;
    assert_eq!(server.drafts.lock().unwrap().len(), 1);

    clock.store(90_000, Ordering::SeqCst);
    advance(Duration::from_secs(60)).await;
    timeout(Duration::from_secs(1), server.drafts_changed.notified()).await?;
    assert_eq!(server.drafts.lock().unwrap().len(), 2);
    clock.store(210_000, Ordering::SeqCst);
    advance(Duration::from_secs(119)).await;
    assert_eq!(server.drafts.lock().unwrap().len(), 2);
    advance(Duration::from_secs(1)).await;
    timeout(Duration::from_secs(1), rx.recv()).await??;
    assert_eq!(server.drafts.lock().unwrap().len(), 3);
    assert_eq!(
        store.draft(id)?.unwrap().remote_ref.as_deref(),
        Some("remote-draft")
    );
    Ok(())
}

fn payload() -> ComposePayload {
    ComposePayload {
        from_email: "test@example.test".into(),
        from_name: "Test Sender".into(),
        to: vec![MailAddress {
            email: "reader@example.test".into(),
            name: "Reader".into(),
        }],
        bcc: vec![MailAddress {
            email: "secret@example.test".into(),
            name: String::new(),
        }],
        subject: "Draft payload".into(),
        body_html: "<p>Hello <strong>reader</strong></p><script>unsafe()</script>".into(),
        ..Default::default()
    }
}

#[test]
fn mime_compose_preserves_envelope_privacy_and_safe_alternative() -> StoreResult<()> {
    let temp = TestDir::new()?;
    let attachment = temp.0.join("notes.txt");
    fs::write(&attachment, "Attachment bytes")?;
    let mut payload = payload();
    payload.attachments.push(ComposeAttachment {
        path: attachment,
        filename: "notes.txt".into(),
        mime_type: "text/plain".into(),
    });
    payload.cc = payload.to.clone();
    payload.importance = Importance::High;
    payload.in_reply_to = Some("<parent@example.test>".into());
    payload.references_hdr = Some("<root@example.test> <parent@example.test>".into());
    let smtp = compose_message(&payload, false)?;
    let gmail = compose_message(&payload, true)?;
    assert_eq!(
        smtp.envelope_recipients,
        ["reader@example.test", "secret@example.test"]
    );
    assert_ne!(smtp.rfc_message_id, gmail.rfc_message_id);
    let smtp = String::from_utf8(smtp.raw_mime)?;
    assert!(!smtp.contains("Bcc:") && !smtp.contains("secret@example.test"));
    assert!(smtp.contains("multipart/mixed") && smtp.contains("multipart/alternative"));
    assert!(smtp.contains("text/plain") && smtp.contains("text/html"));
    assert!(smtp.contains("Importance: high") && smtp.contains("X-Priority: 1 (Highest)"));
    assert!(
        smtp.contains("In-Reply-To: <parent@example.test>")
            && smtp.contains("References: <root@example.test> <parent@example.test>")
    );
    assert!(!smtp.contains("unsafe()") && smtp.contains("notes.txt"));
    assert!(String::from_utf8(gmail.raw_mime)?.contains("Bcc: secret@example.test"));
    payload.from_name = "Unsafe\r\nBcc: steal@example.test".into();
    assert!(compose_message(&payload, false).is_err());
    Ok(())
}

#[test]
fn large_inline_png_uses_related_mime_and_preserves_html() -> StoreResult<()> {
    let mut payload = payload();
    // A valid 1×1 PNG with a 2 MiB ancillary chunk.
    let png_base64 = format!(
        "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAAAAAA6fptVAAAACklEQVR4nGNgAAAAAgABSK+kcQAgAABucEFk{}AACTioVbAAAAAElFTkSuQmCC",
        "AAAA".repeat(699_050)
    );
    payload.body_html = format!(
        "<p><b>Screenshot</b><img src=\"data:image/png;base64,{png_base64}\" alt=\"Screenshot\"></p>"
    );
    let raw = String::from_utf8(compose_message(&payload, false)?.raw_mime)?;
    let (headers, body) = raw
        .split_once("Content-Type: text/html; charset=utf-8\r\n")
        .unwrap()
        .1
        .split_once("\r\n\r\n")
        .unwrap();
    let transfer = headers
        .lines()
        .find_map(|line| line.strip_prefix("Content-Transfer-Encoding: "))
        .unwrap_or("7bit");
    let html =
        simplemail_mime::decode_transfer(body.split_once("\r\n--").unwrap().0.as_bytes(), transfer);
    let html = std::str::from_utf8(&html)?;
    let cid = raw
        .lines()
        .find_map(|line| line.strip_prefix("Content-ID: <"))
        .and_then(|id| id.strip_suffix('>'))
        .unwrap();
    assert!(raw.contains("multipart/related") && raw.contains("Content-Type: image/png"));
    assert!(
        html.contains("<b>Screenshot</b>") && html.contains(&format!("<img src=\"cid:{cid}\""))
    );
    assert!(!html.contains("data:image"));
    let parsed = simplemail_mime::parse_and_sanitize(raw.as_bytes());
    assert_eq!(parsed.inline_resources[0].bytes.len(), 2 * 1024 * 1024 + 79);

    let dir = TestDir::new()?;
    let file = dir.0.join("large.bin");
    fs::File::create(&file)?.set_len(19 * 1024 * 1024)?;
    payload.attachments.push(ComposeAttachment {
        path: file,
        filename: "large.bin".into(),
        mime_type: "application/octet-stream".into(),
    });
    assert!(
        compose_message(&payload, false)
            .unwrap_err()
            .to_string()
            .contains("20 MiB")
    );
    Ok(())
}

#[test]
fn oversized_composed_markup_is_rejected_instead_of_flattened() {
    let mut payload = payload();
    payload.body_html = format!("<b>{}</b>", "x".repeat(2 * 1024 * 1024));
    assert!(
        compose_message(&payload, false)
            .unwrap_err()
            .to_string()
            .contains("2 MiB")
    );
}

#[tokio::test(start_paused = true)]
async fn continuous_draft_edits_throttle_and_flush_latest_version() -> StoreResult<()> {
    let store = MailStore::open_in_memory()?;
    store.insert_account(&account("test", "imap"))?;
    let server = Arc::new(Server::default());
    let (events, mut inbox) = broadcast::channel(256);
    let start = Instant::now();
    let syncer = DraftSyncer::new(
        store.clone(),
        "test".into(),
        server.clone(),
        Arc::new(events),
    )
    .with_test_clock(move || start.elapsed().as_millis() as i64);
    let mut payload = payload();
    let mut id = None;
    for t in (0..=130).step_by(2) {
        payload.subject = format!("Revision {t}");
        let row = save_local_draft(&store, id, "test", &payload)?;
        id = Some(row.id);
        syncer.note_edited(row.id);
        tokio::task::yield_now().await;
        if matches!(t, 60 | 122) {
            timeout(Duration::from_secs(1), server.drafts_changed.notified()).await?;
        }
        if t < 130 {
            advance(Duration::from_secs(2)).await;
        }
    }
    {
        let calls = server.drafts.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert!(calls[1].0.duration_since(calls[0].0) >= Duration::from_secs(60));
    }
    let id = id.unwrap();
    assert_eq!(load_local_draft(&store, id, "test")?, Some(payload));
    syncer.flush_on_close(id).await?;
    assert_eq!(
        server.drafts.lock().unwrap().last().unwrap().1,
        "Revision 130"
    );
    assert_eq!(server.drafts.lock().unwrap().len(), 3);
    syncer.flush_on_close(id).await?;
    assert_eq!(server.drafts.lock().unwrap().len(), 3);
    syncer.discard_draft(id).await?;
    assert_eq!(server.discarded.load(Ordering::SeqCst), 1);
    assert!(store.draft(id)?.is_none());
    assert!(
        matches!(inbox.try_recv()?, MailEvent::DraftsUpdated { account_id } if account_id == "test")
    );
    Ok(())
}

#[tokio::test]
async fn waiting_outbox_survives_runner_abort_and_database_reopen() -> StoreResult<()> {
    let temp = TestDir::new()?;
    let db = temp.0.join("inbox.sqlite");
    let cache = LocalCache::new(temp.0.join("cache")).await?;
    let server = Arc::new(Server::default());
    let (events, mut emitted) = broadcast::channel(32);
    let events = Arc::new(events);
    let item = {
        let store = MailStore::open(&db)?;
        store.insert_account(&account("test", "imap"))?;
        let runner = OutboxRunner::new(
            store,
            cache.clone(),
            "test".into(),
            server.clone(),
            events.clone(),
        );
        let item = runner.enqueue_send(None, payload(), 5).await?;
        let (_cancel, stop) = watch::channel(false);
        let task = tokio::spawn(async move { runner.run(stop).await });
        tokio::task::yield_now().await;
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert!(PathBuf::from(&item.mime_path).is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&item.mime_path)?.permissions().mode() & 0o777,
                0o600
            );
        }
        item
    };
    assert_eq!(server.send_count.load(Ordering::SeqCst), 0);
    let orphan = cache.cache_dir.join("outbox/0.eml");
    fs::write(&orphan, b"unpublished")?;
    tokio::time::sleep(Duration::from_secs(5)).await;
    let store = MailStore::open(&db)?;
    let runner = OutboxRunner::new(store.clone(), cache, "test".into(), server.clone(), events);
    let (cancel, stop) = watch::channel(false);
    let background = runner.clone();
    let run = tokio::spawn(async move { background.run(stop).await });
    timeout(Duration::from_secs(3), async {
        loop {
            if let MailEvent::OutboxSent { outbox_id, .. } = emitted.recv().await.unwrap() {
                assert_eq!(outbox_id, item.id);
                break;
            }
        }
    })
    .await?;
    timeout(Duration::from_secs(1), runner.tick()).await??;
    cancel.send(true)?;
    run.await??;
    assert_eq!(server.send_count.load(Ordering::SeqCst), 1);
    assert_eq!(store.outbox_item(item.id)?.unwrap().state, "sent");
    assert_eq!(store.account("test")?.unwrap().sent_autosave, Some(false));
    assert!(!PathBuf::from(item.mime_path).exists());
    assert!(!orphan.exists());
    Ok(())
}

#[tokio::test]
async fn ios_upgrade_retains_cache_draft_attachments_and_waiting_outbox() -> StoreResult<()> {
    use sha2::{Digest, Sha256};
    let temp = TestDir::new()?;
    let applications = temp.0.canonicalize()?.join("Containers/Data/Application");
    let previous = applications.join(Uuid::new_v4().to_string());
    let current = applications.join(Uuid::new_v4().to_string());
    let support = PathBuf::from("Library/Application Support");
    let cache_dir = support.join("SimpleMail/cache");
    let database = support.join("SimpleMail/mail.db");
    let draft_file = support.join(format!(
        "dev.wangjx.SimpleMail/compose-files/{}/fixture.txt",
        Uuid::new_v4()
    ));
    let account_key = format!("{:x}", Sha256::digest(b"test"));
    let body = cache_dir.join(format!("bodies/{account_key}/1/body.json"));
    let attachment = cache_dir.join(format!("attachments/{account_key}/1/cache.txt"));
    let server = Arc::new(Server::default());
    let (events, _) = broadcast::channel(32);
    let events = Arc::new(events);
    let (outbox_id, draft_id) = {
        let cache = LocalCache::new(previous.join(&cache_dir)).await?;
        let store = MailStore::open(previous.join(&database))?;
        store.insert_account(&account("test", "imap"))?;
        let file_path = previous.join(&draft_file);
        let mut input = payload();
        input.attachments.push(ComposeAttachment {
            path: file_path.clone(),
            filename: "fixture.txt".into(),
            mime_type: "text/plain".into(),
        });
        for path in [file_path, previous.join(&body), previous.join(&attachment)] {
            fs::create_dir_all(path.parent().unwrap())?;
            fs::write(path, b"staged fixture")?;
        }
        {
            let db = store.write_db()?;
            db.execute(
                "INSERT INTO messages(id,account_id,thread_key,received_at,body_path)
                 VALUES(1,'test','fixture',0,?1)",
                [previous.join(&body).to_str().unwrap()],
            )?;
            db.execute(
                "INSERT INTO attachments(id,message_id,part_id,filename,mime_type,size,local_path)
                 VALUES(1,1,'1','cache.txt','text/plain',14,?1)",
                [previous.join(&attachment).to_str().unwrap()],
            )?;
        }
        let draft = save_local_draft(&store, None, "test", &input)?;
        let runner = OutboxRunner::new(store, cache, "test".into(), server.clone(), events.clone());
        let item = runner.enqueue_send(None, input, 20).await?;
        (item.id, draft.id)
    };
    fs::rename(&previous, &current)?;
    let cache = LocalCache::new(current.join(&cache_dir)).await?;
    let store = MailStore::open(current.join(&database))?;
    cache.rebase_ios_paths(&store).await?;
    cache.rebase_ios_paths(&store).await?;
    cache.prune_orphans(&store).await?;
    OutboxRunner::prune_orphans(&store, &cache).await?;
    assert!(current.join(&body).is_file());
    assert!(current.join(&attachment).is_file());
    let draft = load_local_draft(&store, draft_id, "test")?.unwrap();
    assert_eq!(draft.attachments[0].path, current.join(&draft_file));
    assert!(compose_message(&draft, false).is_ok());
    let runner = OutboxRunner::new(store.clone(), cache, "test".into(), server.clone(), events);
    runner.send_now(outbox_id)?;
    runner.tick().await?;
    assert_eq!(server.send_count.load(Ordering::SeqCst), 1);
    assert_eq!(store.outbox_item(outbox_id)?.unwrap().state, "sent");
    Ok(())
}

#[tokio::test]
async fn outbox_sends_new_mail_and_reply_from_a_saved_draft() -> StoreResult<()> {
    let temp = TestDir::new()?;
    let store = MailStore::open_in_memory()?;
    store.insert_account(&account("test", "imap"))?;
    let server = Arc::new(Server::default());
    let (events, _) = broadcast::channel(16);
    let runner = OutboxRunner::new(
        store.clone(),
        LocalCache::new(&temp.0).await?,
        "test".into(),
        server.clone(),
        Arc::new(events),
    );
    for is_reply in [false, true] {
        let mut payload = payload();
        if is_reply {
            payload.in_reply_to = Some("parent@example.test".into());
            payload.references_hdr = Some("<root@example.test> parent@example.test".into());
        }
        let draft = save_local_draft(&store, None, "test", &payload)?;
        let saved = load_local_draft(&store, draft.id, "test")?.unwrap();
        let item = runner.enqueue_send(Some(draft.id), saved, 0).await?;
        let raw = fs::read_to_string(&item.mime_path)?;
        assert_eq!(raw.contains("In-Reply-To: <parent@example.test>"), is_reply);
        assert_eq!(
            raw.contains("References: <root@example.test> <parent@example.test>"),
            is_reply
        );
        runner.tick().await?;
        assert_eq!(store.outbox_item(item.id)?.unwrap().state, "sent");
        assert!(store.draft(draft.id)?.is_none());
        assert!(store.contact("reader@example.test")?.unwrap().has_replied);
        assert!(store.contact("secret@example.test")?.unwrap().has_replied);
    }
    assert_eq!(server.send_count.load(Ordering::SeqCst), 2);
    let mut invalid = payload();
    invalid.in_reply_to = Some("<parent@example.test".into());
    assert!(compose_message(&invalid, false).is_err());
    invalid.in_reply_to = None;
    invalid.references_hdr = Some("parent@example.test\r\nBcc: injected@example.test".into());
    assert!(compose_message(&invalid, false).is_err());
    Ok(())
}

#[tokio::test]
async fn contact_write_failure_does_not_undo_an_accepted_send() -> StoreResult<()> {
    let temp = TestDir::new()?;
    let store = MailStore::open_in_memory()?;
    store.insert_account(&account("test", "imap"))?;
    store.write_db()?.execute_batch(
        "CREATE TRIGGER reject_contact BEFORE INSERT ON contacts BEGIN SELECT RAISE(ROLLBACK,'contact write failure'); END;",
    )?;
    let server = Arc::new(Server::default());
    let (events, _) = broadcast::channel(16);
    let runner = OutboxRunner::new(
        store.clone(),
        LocalCache::new(&temp.0).await?,
        "test".into(),
        server.clone(),
        Arc::new(events),
    );
    let item = runner.enqueue_send(None, payload(), 0).await?;
    runner.tick().await?;
    runner.tick().await?;
    assert_eq!(store.outbox_item(item.id)?.unwrap().state, "sent");
    assert_eq!(server.send_count.load(Ordering::SeqCst), 1);
    assert!(store.contacts()?.is_empty());
    Ok(())
}

#[tokio::test]
async fn outbox_recall_claim_recovery_and_failed_actions_are_guarded() -> StoreResult<()> {
    let temp = TestDir::new()?;
    let store = MailStore::open_in_memory()?;
    store.insert_account(&account("test", "imap"))?;
    let server = Arc::new(Server::default());
    let (events, mut emitted) = broadcast::channel(64);
    let runner = OutboxRunner::new(
        store.clone(),
        LocalCache::new(&temp.0).await?,
        "test".into(),
        server.clone(),
        Arc::new(events),
    );
    let draft = save_local_draft(&store, None, "test", &payload())?;
    let draft = store.save_draft(&crate::store::Draft {
        remote_ref: Some("remote-draft".into()),
        ..draft
    })?;
    let recalled = runner.enqueue_send(Some(draft), payload(), 5).await?;
    assert_eq!(runner.recall(recalled.id).await?, Some(draft));
    assert!(
        store.outbox_item(recalled.id)?.is_none() && !PathBuf::from(recalled.mime_path).exists()
    );
    assert!(store.draft(draft)?.is_some());

    let item = runner.enqueue_send(Some(draft), payload(), 5).await?;
    store
        .write_db()?
        .execute("UPDATE outbox SET state='sending' WHERE id=?1", [item.id])?;
    assert!(
        runner
            .recall(item.id)
            .await
            .unwrap_err()
            .downcast_ref::<AlreadySendingOrSent>()
            .is_some()
    );
    assert!(runner.send_now(item.id).is_err());
    server.already_sent.store(true, Ordering::SeqCst);
    runner.recover_interrupted_sends().await?;
    assert_eq!(store.outbox_item(item.id)?.unwrap().state, "sent");
    assert_eq!(server.send_count.load(Ordering::SeqCst), 0);
    assert_eq!(server.discarded.load(Ordering::SeqCst), 1);
    assert!(store.draft(draft)?.is_none() && !PathBuf::from(&item.mime_path).exists());

    let item = runner.enqueue_send(None, payload(), 5).await?;
    store
        .write_db()?
        .execute("UPDATE outbox SET state='sending' WHERE id=?1", [item.id])?;
    server.already_sent.store(false, Ordering::SeqCst);
    runner.recover_interrupted_sends().await?;
    let failed = store.outbox_item(item.id)?.unwrap();
    assert_eq!(failed.state, "failed");
    assert!(failed.last_error.unwrap().contains("please check Sent"));
    assert_eq!(server.send_count.load(Ordering::SeqCst), 0);

    runner.retry_failed(item.id)?;
    server.reject.store(true, Ordering::SeqCst);
    runner.tick().await?;
    assert_eq!(server.send_count.load(Ordering::SeqCst), 1);
    assert_eq!(
        store.outbox_item(item.id)?.unwrap().last_error.as_deref(),
        Some("Test disconnected")
    );
    runner.delete_failed(item.id).await?;
    assert!(store.outbox_item(item.id)?.is_none() && !PathBuf::from(item.mime_path).exists());
    let mut observed_failed = false;
    while let Ok(event) = emitted.try_recv() {
        observed_failed |=
            matches!(event, MailEvent::OutboxFailed { outbox_id, .. } if outbox_id == item.id);
    }
    assert!(observed_failed);

    server.reject.store(false, Ordering::SeqCst);
    let item = runner.enqueue_send(None, payload(), 60).await?;
    runner.send_now(item.id)?;
    assert!(store.outbox_item(item.id)?.unwrap().send_after <= now());
    tokio::try_join!(runner.tick(), runner.tick())?;
    assert_eq!(server.send_count.load(Ordering::SeqCst), 2);
    assert_eq!(store.outbox_item(item.id)?.unwrap().state, "sent");
    Ok(())
}

#[test]
fn v1_draft_migrates_without_losing_local_data() -> StoreResult<()> {
    let temp = TestDir::new()?;
    let path = temp.0.join("legacy.db");
    {
        let db = rusqlite::Connection::open(&path)?;
        db.execute_batch(include_str!("schema.sql"))?;
        db.pragma_update(None, "user_version", 1)?;
        db.execute("INSERT INTO accounts(id,email,display_name,transport,provider_id,keychain_ref,updated_at)
            VALUES ('legacy','legacy@example.test','Legacy','imap','fixture','test',?1)", [now()])?;
        db.execute(
            "INSERT INTO drafts(id,account_id,subject,body_html,updated_at)
            VALUES (1,'legacy','Old draft','<p>Old body</p>',?1)",
            params![now()],
        )?;
    }
    let store = MailStore::open(&path)?;
    let draft = load_local_draft(&store, 1, "legacy")?.unwrap();
    assert_eq!(draft.from_email, "legacy@example.test");
    assert_eq!(draft.subject, "Old draft");
    assert_eq!(draft.body_html, "<p>Old body</p>");
    Ok(())
}
