use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use simplemail_core::{
    cache::{LocalCache, MAX_ATTACHMENT_BYTES},
    provider::{
        GmailMessage, MailProvider, MessageLocation, MoveOutcome, ProviderError, ProviderFuture,
        RemoteFolder, RemoteMessageState,
    },
    store::{Account, Attachment, MailStore, StoreResult},
};
use simplemail_mime::{attachment_bytes, cid_key};

const RAW: &[u8] = b"Subject: Cache me\r\nReply-To: Reply Desk <reply@example.test>\r\nReferences: <root@example.test> <ancestor@example.test>\r\nContent-Type: multipart/mixed; boundary=M\r\n\r\n\
    --M\r\nContent-Type: multipart/related; boundary=R\r\n\r\n\
    --R\r\nContent-Type: text/html; charset=utf-8\r\n\r\n\
    <p>Cached body <img src='cid:logo@example.test'><img src='https://example.test/px' width='1' height='1'></p><script>bad()</script>\r\n\
    --R\r\nContent-Type: image/png\r\nContent-ID: <logo@example.test>\r\nContent-Transfer-Encoding: base64\r\n\r\n\
    iVBORw0KGgo=\r\n--R--\r\n\
    --M\r\nContent-Type: application/pdf\r\nContent-Disposition: attachment; filename=\"../../etc/passwd\"\r\n\
    Content-Transfer-Encoding: base64\r\n\r\nAP8BAg==\r\n--M--\r\n";

struct FixtureProvider {
    offline: bool,
    bodies: AtomicUsize,
    downloads: AtomicUsize,
    labels: Option<(MailStore, &'static str)>,
}

impl FixtureProvider {
    fn new(offline: bool) -> Self {
        Self {
            offline,
            bodies: 0.into(),
            downloads: 0.into(),
            labels: None,
        }
    }

    fn relabel(&self, label: &str) -> Result<(), ProviderError> {
        if let Some((store, account)) = &self.labels {
            store
                .upsert_gmail_message(
                    account,
                    &GmailMessage {
                        id: "example".into(),
                        labels: vec![label.into()],
                        ..Default::default()
                    },
                )
                .map_err(|e| ProviderError::Other(e.to_string()))?;
        }
        Ok(())
    }
}

impl MailProvider for FixtureProvider {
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

    fn fetch_raw_message<'a>(&'a self, loc: &'a MessageLocation) -> ProviderFuture<'a, Vec<u8>> {
        Box::pin(async move {
            assert_eq!(loc.gmail_id.as_deref(), Some("example"));
            self.bodies.fetch_add(1, Ordering::Relaxed);
            if self.offline {
                return Err(ProviderError::Transient("offline".into()));
            }
            self.relabel("STARRED")?;
            Ok(RAW.to_vec())
        })
    }

    fn fetch_attachment<'a>(
        &'a self,
        loc: &'a MessageLocation,
        part_id: &'a str,
    ) -> ProviderFuture<'a, Vec<u8>> {
        Box::pin(async move {
            assert_eq!(loc.gmail_id.as_deref(), Some("example"));
            self.downloads.fetch_add(1, Ordering::Relaxed);
            if self.offline {
                return Err(ProviderError::Transient("offline".into()));
            }
            self.relabel("INBOX")?;
            Ok(if part_id.starts_with("part:") {
                attachment_bytes(RAW, part_id).unwrap()
            } else {
                vec![7; 4]
            })
        })
    }
}

struct TestDir(PathBuf);

impl TestDir {
    fn new() -> std::io::Result<Self> {
        static NEXT_DIR: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().canonicalize()?.join(format!(
            "simplemail-cache-{}-{}-{}",
            std::process::id(),
            NEXT_DIR.fetch_add(1, Ordering::Relaxed),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        fs::create_dir(&path)?;
        Ok(Self(path))
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn store(account_id: &str) -> StoreResult<(MailStore, i64)> {
    fixture_store(MailStore::open_in_memory()?, account_id)
}

fn fixture_store(store: MailStore, account_id: &str) -> StoreResult<(MailStore, i64)> {
    store.insert_account(&Account {
        id: account_id.into(),
        email: "test@example.test".into(),
        transport: "gmail".into(),
        keychain_ref: "fixture".into(),
        ..Default::default()
    })?;
    let id = store.upsert_gmail_message(
        account_id,
        &GmailMessage {
            id: "example".into(),
            ..Default::default()
        },
    )?;
    Ok((store, id))
}

#[tokio::test]
async fn legacy_search_backfill_indexes_the_cached_body_without_refetching() -> StoreResult<()> {
    let dir = TestDir::new()?;
    let path = dir.0.join("mail.db");
    let cache = LocalCache::new(dir.0.join("cache")).await?;
    let (store, id) = fixture_store(MailStore::open(&path)?, "legacy")?;
    let online = FixtureProvider::new(false);
    cache
        .load_or_fetch_message_body(&store, &online, "legacy", id)
        .await?;
    drop(store);
    rusqlite::Connection::open(&path)?.execute_batch(
        "DROP TRIGGER messages_search_delete;
        DROP TABLE message_search_bodies; DELETE FROM messages_fts; PRAGMA user_version=4;",
    )?;
    let store = MailStore::open(&path)?;
    let search = || store.search_messages("Cached body", Some("legacy"), false, false, 10, None);
    assert!(search()?.items.is_empty());
    assert!(cache.backfill_search_batch(&store, || false)?);
    assert_eq!(search()?.items[0].id, id);
    assert_eq!(online.bodies.load(Ordering::Relaxed), 1);
    Ok(())
}

#[tokio::test]
async fn legacy_reply_headers_refresh_without_invalidating_offline_reading() -> StoreResult<()> {
    let dir = TestDir::new()?;
    let cache = LocalCache::new(&dir.0).await?;
    let account = "legacy-reply";
    let (store, id) = store(account)?;
    let online = FixtureProvider::new(false);
    let offline = FixtureProvider::new(true);
    let initial = cache
        .load_or_fetch_message_body(&store, &online, account, id)
        .await?;
    let path = store.message(id)?.unwrap().body_path.unwrap();
    let mut old: serde_json::Value = serde_json::from_slice(&fs::read(&path)?)?;
    old.as_object_mut().unwrap().remove("reply_headers");
    fs::write(&path, serde_json::to_vec(&old)?)?;

    assert!(
        cache
            .load_or_fetch_reply_headers(&store, &offline, account, id)
            .await
            .is_err()
    );
    let legacy = cache
        .load_or_fetch_message_body(&store, &offline, account, id)
        .await?;
    assert_eq!(legacy.body.html, initial.body.html);
    assert!(legacy.body.reply_headers.is_none());
    assert_eq!(offline.bodies.load(Ordering::Relaxed), 1);

    let headers = cache
        .load_or_fetch_reply_headers(&store, &online, account, id)
        .await?;
    assert_eq!(
        headers.reply_to,
        [("reply@example.test".into(), "Reply Desk".into())]
    );
    assert_eq!(
        headers.references,
        ["root@example.test", "ancestor@example.test"]
    );
    assert_eq!(
        cache
            .load_or_fetch_reply_headers(&store, &offline, account, id)
            .await?,
        headers
    );
    assert_eq!(online.bodies.load(Ordering::Relaxed), 2);
    assert_eq!(offline.bodies.load(Ordering::Relaxed), 1);
    Ok(())
}

#[tokio::test]
async fn caches_body_and_cid_and_downloads_attachment_only_on_request() -> StoreResult<()> {
    let dir = TestDir::new()?;
    let cache = LocalCache::new(&dir.0).await?;
    let (store, message) = store("../../test")?;
    let account = "../../test";
    let online = FixtureProvider::new(false);
    let offline = FixtureProvider::new(true);

    let search = || store.search_messages("Cached body", Some(account), false, false, 10, None);
    assert!(search()?.items.is_empty());
    let loaded = cache
        .load_or_fetch_message_body(&store, &online, account, message)
        .await?;
    assert_eq!(search()?.items[0].id, message);
    store.upsert_gmail_message(
        account,
        &GmailMessage {
            id: "example".into(),
            ..Default::default()
        },
    )?;
    assert_eq!(search()?.items[0].id, message);
    assert_eq!(online.bodies.load(Ordering::Relaxed), 1);
    assert_eq!(online.downloads.load(Ordering::Relaxed), 0);
    let body_path = PathBuf::from(store.message(message)?.unwrap().body_path.unwrap());
    assert!(body_path.starts_with(dir.0.join("bodies")) && body_path.is_file());
    assert!(loaded.body.html.contains("data-sm-blk=\"0\""));
    assert!(loaded.body.html.contains("sm-cid://"));
    assert!(!loaded.body.html.contains("<script"));
    assert_eq!(loaded.body.privacy.tracker_count, 1);
    assert!(store.message(message)?.unwrap().has_attachments);
    let key = cid_key("logo@example.test").unwrap();
    let cid = cache.read_inline_cid(account, message, &key).await.unwrap();
    assert_eq!(cid.bytes, b"\x89PNG\r\n\x1a\n");
    assert_eq!(cid.mime_type, "image/png");
    assert_eq!(
        cache
            .read_inline_cid(account, message, "<LOGO@example.test>")
            .await,
        Some(cid)
    );
    assert!(
        cache
            .read_inline_cid(account, message, "../../outside")
            .await
            .is_none()
    );
    assert_eq!(loaded.attachments.len(), 1);
    let a = &loaded.attachments[0];
    assert!(a.local_path.is_none() && a.last_access_at.is_none());
    assert_eq!(fs::read_dir(dir.0.join("attachments"))?.count(), 0);

    let cached = cache
        .load_or_fetch_message_body(&store, &offline, account, message)
        .await?;
    assert_eq!(cached.body, loaded.body);
    assert_eq!(cached.attachments, loaded.attachments);
    assert!(
        cache
            .ensure_attachment(&store, &online, "wrong-account", a.id, 100)
            .await
            .is_err()
    );
    let downloaded = cache
        .ensure_attachment(&store, &online, account, a.id, 100)
        .await?;
    assert!(downloaded.starts_with(dir.0.join("attachments")));
    assert_eq!(downloaded.file_name().unwrap(), "etcpasswd");
    assert_eq!(fs::read(&downloaded)?, [0, 255, 1, 2]);
    let stored = store.attachment(a.id)?.unwrap();
    assert_eq!(PathBuf::from(stored.local_path.unwrap()), downloaded);
    assert!(stored.last_access_at.is_some());
    assert_eq!(
        cache
            .ensure_attachment(&store, &offline, account, a.id, 100)
            .await?,
        downloaded
    );
    assert_eq!(online.downloads.load(Ordering::Relaxed), 1);
    assert_eq!(offline.bodies.load(Ordering::Relaxed), 0);
    assert_eq!(offline.downloads.load(Ordering::Relaxed), 0);
    assert!(store.attachment(a.id)?.unwrap().last_access_at > stored.last_access_at);

    fs::remove_file(&body_path)?;
    let refetched = cache
        .load_or_fetch_message_body(&store, &online, account, message)
        .await?;
    assert_eq!(online.bodies.load(Ordering::Relaxed), 2);
    assert_eq!(refetched.attachments[0].id, a.id);
    assert!(refetched.attachments[0].local_path.is_some());
    cache.delete_message(&store, message).await?;
    assert!(search()?.items.is_empty());
    assert!(!body_path.exists() && !downloaded.exists());
    assert!(
        cache
            .read_inline_cid(account, message, &key)
            .await
            .is_none()
    );
    assert!(store.attachment(a.id)?.is_none());
    Ok(())
}

#[tokio::test]
async fn evicts_oldest_actual_disk_bytes_and_repairs_missing_files() -> StoreResult<()> {
    let dir = TestDir::new()?;
    let cache = LocalCache::new(&dir.0).await?;
    let (store, message) = store("lru")?;
    let online = FixtureProvider::new(false);
    let offline = FixtureProvider::new(true);
    let mut ids = Vec::new();
    for index in 1..=4 {
        ids.push(store.save_attachment(&Attachment {
            message_id: message,
            part_id: format!("fixture{index}"),
            filename: format!("{index}.pdf"),
            size: 1,
            ..Default::default()
        })?);
    }
    let mut paths = Vec::new();
    for &id in &ids[..3] {
        paths.push(
            cache
                .ensure_attachment(&store, &online, "lru", id, 12)
                .await?,
        );
    }
    cache
        .ensure_attachment(&store, &offline, "lru", ids[0], 12)
        .await?;
    let fourth = cache
        .ensure_attachment(&store, &online, "lru", ids[3], 12)
        .await?;
    assert!(!paths[1].exists());
    assert!(store.attachment(ids[1])?.unwrap().local_path.is_none());
    assert!(paths[0].exists() && paths[2].exists() && fourth.exists());
    fs::remove_file(&paths[2])?;
    fs::create_dir(&paths[2])?;
    cache.evict_lru(&store, 0, Some(ids[3])).await?;
    assert!(!paths[0].exists() && fourth.exists());
    assert!(store.attachment(ids[2])?.unwrap().local_path.is_none());

    let oversized = store.save_attachment(&Attachment {
        message_id: message,
        part_id: "oversized".into(),
        filename: "huge.bin".into(),
        size: MAX_ATTACHMENT_BYTES as i64 + 1,
        ..Default::default()
    })?;
    assert!(
        cache
            .ensure_attachment(&store, &offline, "lru", oversized, u64::MAX)
            .await
            .is_err()
    );
    assert_eq!(offline.downloads.load(Ordering::Relaxed), 0);
    cache.delete_account(&store, "lru").await?;
    assert!(!fourth.exists());
    assert_eq!(fs::read_dir(dir.0.join("attachments"))?.count(), 0);
    Ok(())
}

#[tokio::test]
async fn gmail_label_changes_do_not_cancel_body_or_attachment_publication() -> StoreResult<()> {
    let dir = TestDir::new()?;
    let cache = LocalCache::new(&dir.0).await?;
    let (store, message) = store("labels")?;
    for label in ["INBOX", "STARRED"] {
        store.upsert_folder(
            "labels",
            &RemoteFolder {
                remote_name: label.into(),
                display_name: label.into(),
                ..Default::default()
            },
        )?;
    }
    let mut provider = FixtureProvider::new(false);
    provider.labels = Some((store.clone(), "labels"));
    let body = cache
        .load_or_fetch_message_body(&store, &provider, "labels", message)
        .await?;
    let starred = store.folder_by_remote("labels", "STARRED")?.unwrap();
    assert_eq!(store.messages_in_folder(starred.id, 10, 0)?[0].id, message);
    let path = cache
        .ensure_attachment(&store, &provider, "labels", body.attachments[0].id, 100)
        .await?;
    let inbox = store.folder_by_remote("labels", "INBOX")?.unwrap();
    assert_eq!(store.messages_in_folder(inbox.id, 10, 0)?[0].id, message);
    assert_eq!(std::fs::read(path)?, [0, 255, 1, 2]);
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn rejects_symlinked_cache_directories_and_ignores_external_row_paths() -> StoreResult<()> {
    use std::os::unix::fs::symlink;

    let dir = TestDir::new()?;
    let outside = TestDir::new()?;
    let cache = LocalCache::new(&dir.0).await?;
    let (store, message) = store("symlink")?;
    let sentinel = outside.0.join("outside");
    fs::write(&sentinel, b"outside")?;
    store.set_body_path(message, sentinel.to_str())?;
    let online = FixtureProvider::new(false);
    let loaded = cache
        .load_or_fetch_message_body(&store, &online, "symlink", message)
        .await?;
    assert_eq!(loaded.body.subject, "Cache me");
    let a = &loaded.attachments[0];
    let path = cache
        .ensure_attachment(&store, &online, "symlink", a.id, 200)
        .await?;
    let attachment_dir = path.parent().unwrap();
    fs::remove_file(&path)?;
    fs::remove_dir(attachment_dir)?;
    symlink(&outside.0, attachment_dir)?;
    assert!(
        cache
            .ensure_attachment(&store, &online, "symlink", a.id, 200)
            .await
            .is_err()
    );
    assert_eq!(fs::read(&sentinel)?, b"outside");
    assert_eq!(fs::read_dir(&outside.0)?.count(), 1);
    Ok(())
}
