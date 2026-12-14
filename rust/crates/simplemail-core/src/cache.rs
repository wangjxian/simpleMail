use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, DirBuilder, File, Metadata, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};

use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use simplemail_mime::{
    ParsedMessage, PrivacyReport, ReplyHeaders, TranslationBlock, cid_key, parse_body,
    sanitize_filename,
};

use crate::{
    provider::{MailProvider, MessageLocation, ProviderError},
    search::{SearchText, body_tokens, same_search_text},
    store::{
        Attachment, CachedMessage, MailStore, StoreResult, locations, message_by_id, one, rows,
        write_setting,
    },
};

pub const MAX_ATTACHMENT_BYTES: u64 = 100 * 1024 * 1024;
pub const CURRENT_PAPER_VERSION: u8 = 2;

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct CachedBody {
    pub subject: String,
    pub from_name: String,
    pub from_addr: String,
    #[serde(default)]
    pub reply_headers: Option<ReplyHeaders>,
    pub html: String,
    #[serde(default)]
    pub prefers_light_paper: Option<bool>,
    #[serde(default)]
    pub paper_version: u8,
    pub plain_text: String,
    pub snippet: String,
    pub blocks: Vec<TranslationBlock>,
    pub privacy: PrivacyReport,
    pub content_hash: String,
}

#[derive(Debug)]
pub struct LoadedMessageBody {
    pub body: CachedBody,
    pub attachments: Vec<Attachment>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct InlineResourceData {
    pub mime_type: String,
    pub bytes: Vec<u8>,
}

enum CacheLookup<T, M> {
    Hit(T),
    Miss(M),
}

#[cfg(any(target_os = "ios", test))]
fn ios_support_root(path: &Path) -> Option<&Path> {
    if !path.is_absolute() {
        return None;
    }
    path.ancestors().find(|candidate| {
        if !candidate.ends_with("Library/Application Support") {
            return false;
        }
        let Some(container) = candidate.ancestors().nth(2) else {
            return false;
        };
        container
            .parent()
            .is_some_and(|parent| parent.ends_with("Containers/Data/Application"))
            && container
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|id| uuid::Uuid::parse_str(id).is_ok())
    })
}

#[cfg(any(target_os = "ios", test))]
fn rebase_ios_path(stored: &str, root: &Path, prefix: &str) -> Option<PathBuf> {
    use std::path::Component;
    let path = Path::new(stored);
    let previous = ios_support_root(path)?;
    let relative = path.strip_prefix(previous).ok()?;
    (previous != root
        && relative.starts_with(prefix)
        && relative
            .components()
            .all(|part| matches!(part, Component::Normal(_))))
    .then(|| root.join(relative))
}

#[derive(Clone)]
pub struct LocalCache {
    pub(crate) cache_dir: PathBuf,
}

impl LocalCache {
    pub async fn new(cache_dir: impl AsRef<Path>) -> StoreResult<Self> {
        let cache_dir = cache_dir.as_ref().to_path_buf();
        tokio::task::spawn_blocking(move || {
            private_directory().recursive(true).create(&cache_dir)?;
            let cache = Self {
                cache_dir: cache_dir.canonicalize()?,
            };
            cache.path_string(&cache.cache_dir)?;
            for kind in ["bodies", "cids", "attachments"] {
                cache.check_dirs(&cache.cache_dir.join(kind), true)?;
            }
            Ok(cache)
        })
        .await?
    }

    #[cfg(any(target_os = "ios", test))]
    pub async fn rebase_ios_paths(&self, store: &MailStore) -> StoreResult<()> {
        let (cache, store) = (self.clone(), store.clone());
        tokio::task::spawn_blocking(move || cache.rebase_ios_paths_in_store(&store)).await?
    }

    #[cfg(any(target_os = "ios", test))]
    fn rebase_ios_paths_in_store(&self, store: &MailStore) -> StoreResult<()> {
        const KEY: &str = "ios_application_support_root";
        let Some(root) = ios_support_root(&self.cache_dir) else {
            return Ok(());
        };
        let root_string = self.path_string(root)?;
        if store.setting::<String>(KEY)?.as_deref() == Some(root_string) {
            return Ok(());
        }
        // iOS can move the app container on upgrade. Rebase before orphan cleanup sees the files.
        store.write(|tx| {
            for (table, column, prefix) in [
                ("messages", "body_path", "SimpleMail/cache/bodies"),
                ("attachments", "local_path", "SimpleMail/cache/attachments"),
                ("outbox", "mime_path", "SimpleMail/cache/outbox"),
            ] {
                let entries = rows(
                    tx,
                    &format!("SELECT id,{column} FROM {table} WHERE {column} IS NOT NULL"),
                    [],
                    |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
                )?;
                let mut update =
                    tx.prepare(&format!("UPDATE {table} SET {column}=?1 WHERE id=?2"))?;
                for (id, old) in entries {
                    if let Some(path) = rebase_ios_path(&old, root, prefix) {
                        update.execute(params![self.path_string(&path)?, id])?;
                    }
                }
            }
            let drafts = rows(
                tx,
                "SELECT id,attachments_json FROM drafts WHERE attachments_json<>'[]'",
                [],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
            )?;
            for (id, json) in drafts {
                let Ok(mut attachments) =
                    serde_json::from_str::<Vec<crate::compose::ComposeAttachment>>(&json)
                else {
                    continue;
                };
                let mut moved = false;
                for attachment in &mut attachments {
                    if let Some(path) = attachment.path.to_str().and_then(|old| {
                        rebase_ios_path(old, root, "dev.wangjx.SimpleMail/compose-files")
                    }) {
                        attachment.path = path;
                        moved = true;
                    }
                }
                if moved {
                    tx.execute(
                        "UPDATE drafts SET attachments_json=?1 WHERE id=?2",
                        params![serde_json::to_string(&attachments)?, id],
                    )?;
                }
            }
            write_setting(tx, KEY, &root_string)
        })
    }

    pub async fn load_or_fetch_message_body(
        &self,
        store: &MailStore,
        provider: &dyn MailProvider,
        account_id: &str,
        message_id: i64,
    ) -> StoreResult<LoadedMessageBody> {
        self.load_body(store, provider, account_id, message_id, false)
            .await
    }

    pub async fn load_or_fetch_reply_headers(
        &self,
        store: &MailStore,
        provider: &dyn MailProvider,
        account_id: &str,
        message_id: i64,
    ) -> StoreResult<ReplyHeaders> {
        self.load_body(store, provider, account_id, message_id, true)
            .await?
            .body
            .reply_headers
            .ok_or_else(|| "reply headers are unavailable".into())
    }

    async fn load_body(
        &self,
        store: &MailStore,
        provider: &dyn MailProvider,
        account_id: &str,
        message_id: i64,
        require_reply_headers: bool,
    ) -> StoreResult<LoadedMessageBody> {
        let cache = self.clone();
        let worker_store = store.clone();
        let account = account_id.to_owned();
        let location = match tokio::task::spawn_blocking(move || {
            let _files = worker_store
                .cache_files
                .lock()
                .map_err(|_| "mail cache lock poisoned")?;
            let (message, location) = {
                let db = worker_store.read_db()?;
                let snapshot = db.unchecked_transaction()?;
                let message = owned_message(&snapshot, &account, message_id)?;
                let location = message.location(locations(&snapshot, message_id)?);
                snapshot.commit()?;
                (message, location)
            };
            let body_path = cache
                .message_dir("bodies", &account, message_id)
                .join("body.json");
            if let Some(body) = cache.cached_body(&message, &body_path)? {
                if require_reply_headers && body.reply_headers.is_none() {
                    return Ok(CacheLookup::Miss(location));
                }
                let attachments = worker_store.attachments(message_id)?;
                return Ok::<_, Box<dyn std::error::Error + Send + Sync>>(CacheLookup::Hit(
                    LoadedMessageBody { body, attachments },
                ));
            }
            if message.body_path.is_some() {
                worker_store.write(|tx| {
                    check_location(tx, &account, message_id, &location)?;
                    tx.execute(
                        "UPDATE messages SET body_path=NULL WHERE id=?1",
                        [message_id],
                    )?;
                    Ok(())
                })?;
            }
            Ok(CacheLookup::Miss(location))
        })
        .await??
        {
            CacheLookup::Hit(body) => return Ok(body),
            CacheLookup::Miss(location) => location,
        };
        let source = provider.fetch_body(&location).await?;
        let cache = self.clone();
        let store = store.clone();
        let account = account_id.to_owned();
        tokio::task::spawn_blocking(move || {
            let parsed = parse_body(source);
            cache.publish_body(
                &store,
                &account,
                message_id,
                &location,
                parsed,
                require_reply_headers,
            )
        })
        .await?
    }

    /// Returns true once the legacy index is complete. Each batch commits its own resume cursor.
    pub fn backfill_search_batch(
        &self,
        store: &MailStore,
        cancelled: impl Fn() -> bool,
    ) -> StoreResult<bool> {
        const KEY: &str = "search_backfill_progress";
        const BATCH: usize = 100;
        let (mut cursor, done) = store
            .setting::<(i64, bool)>(KEY)?
            .unwrap_or((i64::MIN, false));
        if done {
            return Ok(true);
        }
        let messages = rows(
            &*store.read_db()?,
            "SELECT m.*, (m.body_path IS NOT NULL AND NOT EXISTS (
                 SELECT 1 FROM message_search_bodies WHERE message_id=m.id)) AS needs_body
             FROM messages m WHERE m.id>?1 AND (needs_body OR NOT EXISTS (
                 SELECT 1 FROM messages_fts WHERE rowid=m.id)) ORDER BY m.id LIMIT ?2",
            params![cursor, BATCH],
            |row| Ok((CachedMessage::row(row)?, row.get::<_, bool>("needs_body")?)),
        )?;
        let mut batch = Vec::with_capacity(messages.len());
        for (message, needs_body) in messages {
            if cancelled() {
                return Ok(false);
            }
            let body = if needs_body {
                let _files = store
                    .cache_files
                    .lock()
                    .map_err(|_| "mail cache lock poisoned")?;
                let path = self
                    .message_dir("bodies", &message.account_id, message.id)
                    .join("body.json");
                self.cached_body(&message, &path)?
            } else {
                None
            };
            let text = SearchText::from_message(&message);
            batch.push((
                message,
                text,
                body.map(|body| body_tokens(&body.plain_text)),
            ));
        }
        let done = batch.len() < BATCH;
        if cancelled() {
            return Ok(false);
        }
        store.write(|db| {
            for (snapshot, text, body) in batch {
                if let Some(current) = message_by_id(db, snapshot.id)? {
                    if !same_search_text(&snapshot, &current)
                        || snapshot.body_path != current.body_path
                    {
                        // Retry from this row when a sync or body download changed the snapshot.
                        write_setting(db, KEY, &(cursor, false))?;
                        return Ok(false);
                    }
                    let has_body: bool = db.query_row(
                        "SELECT EXISTS (SELECT 1 FROM message_search_bodies WHERE message_id=?1)",
                        [current.id],
                        |r| r.get(0),
                    )?;
                    text.write(db, current.id, body.as_deref().filter(|_| !has_body))?;
                }
                cursor = snapshot.id;
            }
            write_setting(db, KEY, &(cursor, done))?;
            Ok(done)
        })
    }

    fn publish_body(
        &self,
        store: &MailStore,
        account: &str,
        message_id: i64,
        location: &MessageLocation,
        parsed: ParsedMessage,
        require_reply_headers: bool,
    ) -> StoreResult<LoadedMessageBody> {
        let _files = store
            .cache_files
            .lock()
            .map_err(|_| "mail cache lock poisoned")?;
        let body_path = self
            .message_dir("bodies", account, message_id)
            .join("body.json");
        let message = {
            let db = store.read_db()?;
            let snapshot = db.unchecked_transaction()?;
            let message = check_location(&snapshot, account, message_id, location)?;
            snapshot.commit()?;
            message
        };
        if let Some(body) = self
            .cached_body(&message, &body_path)?
            .filter(|body| !require_reply_headers || body.reply_headers.is_some())
        {
            return Ok(LoadedMessageBody {
                body,
                attachments: store.attachments(message_id)?,
            });
        }
        let cid_dir = self.message_dir("cids", account, message_id);
        let body = CachedBody {
            subject: parsed.subject,
            from_name: parsed.from_name,
            from_addr: parsed.from_addr,
            reply_headers: Some(parsed.reply_headers),
            html: parsed.html,
            prefers_light_paper: Some(parsed.prefers_light_paper),
            paper_version: CURRENT_PAPER_VERSION,
            plain_text: parsed.plain_text,
            snippet: parsed.snippet,
            blocks: parsed.blocks,
            privacy: parsed.privacy,
            content_hash: parsed.content_hash,
        };
        let mut cid_types = BTreeMap::new();
        let mut staged = Vec::new();
        for resource in parsed.inline_resources {
            let Some(key) = cid_key(&resource.content_id) else {
                continue;
            };
            if cid_types.contains_key(&key) {
                continue;
            }
            staged.push(self.stage(cid_dir.join(format!("{key}.bin")), &resource.bytes)?);
            cid_types.insert(key, resource.mime_type);
        }
        staged.push(self.stage(cid_dir.join("index.json"), &serde_json::to_vec(&cid_types)?)?);
        staged.push(self.stage(body_path.clone(), &serde_json::to_vec(&body)?)?);
        let text = SearchText::from_message(&message);
        let tokens = body_tokens(&body.plain_text);
        let loaded = store.write(|tx| {
            let current = check_location(tx, account, message_id, location)?;
            for file in &staged { file.publish()?; }

            let mut old: BTreeMap<_, _> = attachments(tx, message_id)?
                .into_iter().map(|a| (a.part_id, a.id)).collect();
            for attachment in parsed.attachments {
                let size = i64::try_from(attachment.size)?;
                if let Some(id) = old.remove(&attachment.part_id) {
                    tx.execute(
                        "UPDATE attachments SET content_id=?2,filename=?3,mime_type=?4,size=?5,
                         local_path=CASE WHEN filename=?3 AND mime_type=?4 AND size=?5 THEN local_path END,
                         last_access_at=CASE WHEN filename=?3 AND mime_type=?4 AND size=?5 THEN last_access_at END
                         WHERE id=?1",
                        params![id, attachment.content_id, attachment.filename, attachment.mime_type, size],
                    )?;
                } else {
                    tx.execute(
                        "INSERT INTO attachments (message_id,part_id,content_id,filename,mime_type,size)
                         VALUES (?1,?2,?3,?4,?5,?6)",
                        params![message_id, attachment.part_id, attachment.content_id,
                            attachment.filename, attachment.mime_type, size],
                    )?;
                }
            }
            for id in old.into_values() {
                tx.execute("DELETE FROM attachments WHERE id=?1", [id])?;
            }
            let attachments = attachments(tx, message_id)?;
            tx.execute(
                "UPDATE messages SET body_path=?2,has_attachments=?3 WHERE id=?1",
                params![message_id, self.path_string(&body_path)?, !attachments.is_empty()],
            )?;
            if same_search_text(&current, &message) {
                text.write(tx, message_id, Some(&tokens))?;
            } else {
                SearchText::from_message(&current).write(tx, message_id, Some(&tokens))?;
            }
            Ok(LoadedMessageBody { body, attachments })
        })?;
        File::open(&cid_dir)?.sync_all()?;
        File::open(body_path.parent().unwrap())?.sync_all()?;
        Ok(loaded)
    }

    /// Accept the host of a sanitized sm-cid URL or the original Content-ID.
    pub async fn read_inline_cid(
        &self,
        account_id: &str,
        message_id: i64,
        cid: &str,
    ) -> Option<InlineResourceData> {
        let dir = self.message_dir("cids", account_id, message_id);
        let cache = self.clone();
        let cid = cid.to_owned();
        tokio::task::spawn_blocking(move || {
            let index = cache.read_file(&dir.join("index.json")).ok()??;
            let index: BTreeMap<String, String> = serde_json::from_slice(&index).ok()?;
            let key = if key_is_hash(&cid) && index.contains_key(&cid) {
                cid
            } else {
                cid_key(&cid)
                    .filter(|key| index.contains_key(key))
                    .or_else(|| cid_key(&cid.to_ascii_lowercase()))?
            };
            let mime_type = index.get(&key)?.clone();
            if !matches!(
                mime_type.as_str(),
                "image/png" | "image/jpeg" | "image/gif" | "image/webp"
            ) {
                return None;
            }
            let bytes = cache.read_file(&dir.join(format!("{key}.bin"))).ok()??;
            Some(InlineResourceData { mime_type, bytes })
        })
        .await
        .ok()?
    }

    pub async fn ensure_attachment(
        &self,
        store: &MailStore,
        provider: &dyn MailProvider,
        account_id: &str,
        attachment_id: i64,
        max_cache_bytes: u64,
    ) -> StoreResult<PathBuf> {
        let cache = self.clone();
        let worker_store = store.clone();
        let account = account_id.to_owned();
        let (attachment, location, path) = match tokio::task::spawn_blocking(move || {
            let _files = worker_store
                .cache_files
                .lock()
                .map_err(|_| "mail cache lock poisoned")?;
            let (attachment, location) = {
                let db = worker_store.read_db()?;
                let snapshot = db.unchecked_transaction()?;
                let attachment = attachment(&snapshot, attachment_id)?;
                let message = owned_message(&snapshot, &account, attachment.message_id)?;
                let location = message.location(locations(&snapshot, message.id)?);
                snapshot.commit()?;
                (attachment, location)
            };
            let path = cache.attachment_path(&account, &attachment);
            if cache.is_cached(&attachment, &path)? {
                let db = worker_store.write_db()?;
                touch(&db, attachment_id)?;
                return Ok::<_, Box<dyn std::error::Error + Send + Sync>>(CacheLookup::Hit(path));
            }
            if let Ok(size) = u64::try_from(attachment.size) {
                check_size(size)?;
            }
            if attachment.local_path.as_deref().map(Path::new) == Some(&path) {
                let db = worker_store.write_db()?;
                clear_path(&db, attachment_id)?;
            }
            Ok(CacheLookup::Miss((attachment, location, path)))
        })
        .await??
        {
            CacheLookup::Hit(path) => return Ok(path),
            CacheLookup::Miss(download) => download,
        };
        let bytes = provider
            .fetch_attachment(&location, &attachment.part_id)
            .await?;
        check_size(bytes.len() as u64)?;
        let cache = self.clone();
        let store = store.clone();
        let account = account_id.to_owned();
        tokio::task::spawn_blocking(move || {
            let _files = store
                .cache_files
                .lock()
                .map_err(|_| "mail cache lock poisoned")?;
            let current = store
                .attachment(attachment_id)?
                .ok_or("attachment missing")?;
            let staged = (!cache.is_cached(&current, &path)?)
                .then(|| cache.stage(path.clone(), &bytes))
                .transpose()?;
            store.write(|tx| {
                check_location(tx, &account, attachment.message_id, &location)?;
                let current = self::attachment(tx, attachment_id)?;
                if current.message_id != attachment.message_id
                    || current.part_id != attachment.part_id
                    || current.filename != attachment.filename
                    || current.mime_type != attachment.mime_type
                    || current.size != attachment.size
                {
                    return Err("attachment changed during download".into());
                }
                if let Some(staged) = &staged {
                    staged.publish()?;
                    tx.execute(
                        "UPDATE attachments SET local_path=?2,last_access_at=?3 WHERE id=?1",
                        params![attachment_id, cache.path_string(&path)?, access_time()],
                    )?;
                } else {
                    touch(tx, attachment_id)?;
                }
                Ok(())
            })?;
            if staged.is_some() {
                File::open(path.parent().unwrap())?.sync_all()?;
            }
            cache.evict(&store, max_cache_bytes, Some(attachment_id))?;
            Ok(path)
        })
        .await?
    }

    pub async fn evict_lru(
        &self,
        store: &MailStore,
        max_cache_bytes: u64,
        pinned_attachment_id: Option<i64>,
    ) -> StoreResult<()> {
        let cache = self.clone();
        let store = store.clone();
        tokio::task::spawn_blocking(move || {
            let _files = store
                .cache_files
                .lock()
                .map_err(|_| "mail cache lock poisoned")?;
            cache.evict(&store, max_cache_bytes, pinned_attachment_id)
        })
        .await?
    }

    /// Use after sync removes messages, or after undoing a partially published cache write.
    pub async fn prune_orphans(&self, store: &MailStore) -> StoreResult<()> {
        let cache = self.clone();
        let store = store.clone();
        tokio::task::spawn_blocking(move || cache.prune(&store)).await?
    }

    fn prune(&self, store: &MailStore) -> StoreResult<()> {
        let _files = store
            .cache_files
            .lock()
            .map_err(|_| "mail cache lock poisoned")?;
        let (messages, attachments) = {
            let db = store.read_db()?;
            let snapshot = db.unchecked_transaction()?;
            let messages = rows(
                &snapshot,
                "SELECT account_id,id,body_path FROM messages WHERE body_path IS NOT NULL",
                [],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get(1)?,
                        row.get::<_, String>(2)?,
                    ))
                },
            )?;
            let attachments = cached_attachments(&snapshot)?;
            snapshot.commit()?;
            (messages, attachments)
        };
        let mut keep = HashSet::new();
        for (account, id, stored) in messages {
            let path = self.message_dir("bodies", &account, id).join("body.json");
            if Path::new(&stored) == path && self.file_metadata(&path)?.is_some() {
                keep.insert(path);
                let dir = self.message_dir("cids", &account, id);
                let index = dir.join("index.json");
                if let Some(bytes) = self.read_file(&index)?
                    && let Ok(entries) = serde_json::from_slice::<BTreeMap<String, String>>(&bytes)
                {
                    keep.insert(index);
                    keep.extend(
                        entries
                            .into_keys()
                            .filter(|key| key_is_hash(key))
                            .map(|key| dir.join(format!("{key}.bin"))),
                    );
                }
            }
        }
        for (account, attachment) in attachments {
            let path = self.attachment_path(&account, &attachment);
            if attachment.local_path.as_deref().map(Path::new) == Some(&path) {
                keep.insert(path);
            }
        }
        for kind in ["bodies", "cids", "attachments"] {
            let root = self.cache_dir.join(kind);
            if self.check_dirs(&root, false)? {
                prune_dir(&root, &keep)?;
            }
        }
        Ok(())
    }

    pub async fn delete_message(&self, store: &MailStore, message_id: i64) -> StoreResult<()> {
        let cache = self.clone();
        let store = store.clone();
        tokio::task::spawn_blocking(move || {
            store.delete_message(message_id)?;
            cache.prune(&store)
        })
        .await?
    }

    pub async fn delete_account(&self, store: &MailStore, account_id: &str) -> StoreResult<()> {
        let cache = self.clone();
        let store = store.clone();
        let account = account_id.to_owned();
        tokio::task::spawn_blocking(move || {
            store.delete_account(&account)?;
            cache.prune(&store)
        })
        .await?
    }

    fn cached_body(&self, message: &CachedMessage, path: &Path) -> StoreResult<Option<CachedBody>> {
        if message.body_path.as_deref().map(Path::new) != Some(path) {
            return Ok(None);
        }
        Ok(self
            .read_file(path)?
            .and_then(|bytes| serde_json::from_slice(&bytes).ok()))
    }

    fn is_cached(&self, attachment: &Attachment, path: &Path) -> StoreResult<bool> {
        Ok(
            attachment.local_path.as_deref().map(Path::new) == Some(path)
                && self.file_metadata(path)?.is_some(),
        )
    }

    fn evict(
        &self,
        store: &MailStore,
        max_cache_bytes: u64,
        pinned: Option<i64>,
    ) -> StoreResult<()> {
        let mut cached = Vec::new();
        let mut total = 0u64;
        let entries = {
            let db = store.read_db()?;
            cached_attachments(&db)?
        };
        for (account, attachment) in entries {
            let path = self.attachment_path(&account, &attachment);
            if attachment.local_path.as_deref().map(Path::new) != Some(&path) {
                continue;
            }
            match self.file_metadata(&path) {
                Ok(Some(metadata)) => {
                    total = total.saturating_add(metadata.len());
                    cached.push((attachment.id, path, metadata.len()));
                }
                Ok(None) => {
                    let db = store.write_db()?;
                    clear_path(&db, attachment.id)?;
                }
                Err(error) if error.kind() == io::ErrorKind::InvalidData => {
                    let db = store.write_db()?;
                    clear_path(&db, attachment.id)?;
                }
                Err(error) => return Err(error.into()),
            }
        }
        for (id, path, size) in cached {
            if total <= max_cache_bytes {
                break;
            }
            if Some(id) != pinned {
                ignore_missing(fs::remove_file(&path))?;
                let db = store.write_db()?;
                clear_path(&db, id)?;
                total -= size;
            }
        }
        Ok(())
    }

    fn account_dir(&self, kind: &str, account: &str) -> PathBuf {
        self.cache_dir
            .join(kind)
            .join(format!("{:x}", Sha256::digest(account.as_bytes())))
    }

    fn message_dir(&self, kind: &str, account: &str, message_id: i64) -> PathBuf {
        self.account_dir(kind, account).join(message_id.to_string())
    }

    fn attachment_path(&self, account: &str, attachment: &Attachment) -> PathBuf {
        self.account_dir("attachments", account)
            .join(attachment.id.to_string())
            .join(sanitize_filename(&attachment.filename))
    }

    fn path_string<'a>(&self, path: &'a Path) -> StoreResult<&'a str> {
        path.to_str()
            .ok_or_else(|| "cache path must use UTF-8".into())
    }

    pub(crate) fn check_dirs(&self, path: &Path, create: bool) -> io::Result<bool> {
        use std::path::Component;
        let relative = path
            .strip_prefix(&self.cache_dir)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path outside mail cache"))?;
        let mut dir = self.cache_dir.clone();
        for component in relative.components() {
            let Component::Normal(component) = component else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "invalid mail cache path",
                ));
            };
            dir.push(component);
            if create {
                match private_directory().create(&dir) {
                    Ok(()) => continue,
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(error) => return Err(error),
                }
            }
            match fs::symlink_metadata(&dir) {
                Ok(metadata) if metadata.is_dir() => {}
                Ok(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "invalid mail cache directory",
                    ));
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
                Err(error) => return Err(error),
            }
        }
        Ok(true)
    }

    fn file_metadata(&self, path: &Path) -> io::Result<Option<Metadata>> {
        if !self.check_dirs(path.parent().expect("cache file has a parent"), false)? {
            return Ok(None);
        }
        match fs::symlink_metadata(path) {
            Ok(metadata) if metadata.is_file() => Ok(Some(metadata)),
            Ok(_) => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid mail cache file",
            )),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub(crate) fn read_file(&self, path: &Path) -> io::Result<Option<Vec<u8>>> {
        if self.file_metadata(path)?.is_some() {
            match fs::read(path) {
                Ok(bytes) => return Ok(Some(bytes)),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        Ok(None)
    }

    pub(crate) fn remove_file(&self, path: &Path) -> io::Result<()> {
        if self.file_metadata(path)?.is_some() {
            ignore_missing(fs::remove_file(path))?;
        }
        Ok(())
    }

    pub(crate) fn stage(&self, path: PathBuf, bytes: &[u8]) -> io::Result<StagedFile> {
        static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
        let parent = path.parent().expect("cache file has a parent");
        if !self.check_dirs(parent, true)? {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "mail cache directory disappeared",
            ));
        }
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        options.mode(0o600);
        let (temp, mut file) = loop {
            let temp = parent.join(format!(
                ".tmp-{}-{}",
                std::process::id(),
                NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
            ));
            match options.open(&temp) {
                Ok(file) => break (temp, file),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        };
        let staged = StagedFile { temp, path };
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(staged)
    }
}

pub(crate) struct StagedFile {
    temp: PathBuf,
    path: PathBuf,
}

impl StagedFile {
    pub(crate) fn publish(&self) -> io::Result<()> {
        fs::rename(&self.temp, &self.path)
    }
}

impl Drop for StagedFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.temp);
    }
}

fn private_directory() -> DirBuilder {
    let mut dir = DirBuilder::new();
    #[cfg(unix)]
    dir.mode(0o700);
    dir
}

fn owned_message(db: &Connection, account: &str, id: i64) -> StoreResult<CachedMessage> {
    message_by_id(db, id)?
        .filter(|message| message.account_id == account)
        .ok_or_else(|| "message does not belong to account".into())
}

fn check_location(
    db: &Connection,
    account: &str,
    id: i64,
    expected: &MessageLocation,
) -> StoreResult<CachedMessage> {
    let message = owned_message(db, account, id)?;
    let same = if expected.gmail_id.is_some() {
        message.gmail_id == expected.gmail_id
    } else {
        &message.location(locations(db, id)?) == expected
    };
    if !same {
        return Err("message location changed during download".into());
    }
    Ok(message)
}

fn attachments(db: &Connection, message_id: i64) -> StoreResult<Vec<Attachment>> {
    rows(
        db,
        "SELECT * FROM attachments WHERE message_id=?1 ORDER BY id",
        [message_id],
        Attachment::row,
    )
}

fn attachment(db: &Connection, id: i64) -> StoreResult<Attachment> {
    one(
        db,
        "SELECT * FROM attachments WHERE id=?1",
        [id],
        Attachment::row,
    )?
    .ok_or_else(|| "attachment missing".into())
}

fn cached_attachments(db: &Connection) -> StoreResult<Vec<(String, Attachment)>> {
    rows(
        db,
        "SELECT a.*,m.account_id FROM attachments a JOIN messages m ON a.message_id=m.id
              WHERE a.local_path IS NOT NULL ORDER BY a.last_access_at ASC,a.id ASC",
        [],
        |row| Ok((row.get("account_id")?, Attachment::row(row)?)),
    )
}

fn clear_path(db: &Connection, id: i64) -> StoreResult<()> {
    db.execute("UPDATE attachments SET local_path=NULL WHERE id=?1", [id])?;
    Ok(())
}

fn touch(db: &Connection, id: i64) -> StoreResult<()> {
    db.execute(
        "UPDATE attachments SET last_access_at=?2 WHERE id=?1",
        params![id, access_time()],
    )?;
    Ok(())
}

fn check_size(bytes: u64) -> StoreResult<()> {
    if bytes > MAX_ATTACHMENT_BYTES {
        return Err(ProviderError::Permanent(
            "attachment exceeds the 100 MiB download limit".into(),
        )
        .into());
    }
    Ok(())
}

fn access_time() -> i64 {
    // Second-resolution timestamps lose the order of downloads and hits within one second.
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
        .try_into()
        .unwrap_or(i64::MAX)
}

fn key_is_hash(key: &str) -> bool {
    key.len() == 64 && key.bytes().all(|b| b.is_ascii_hexdigit())
}

fn prune_dir(dir: &Path, keep: &HashSet<PathBuf>) -> io::Result<bool> {
    let mut retained = false;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            if prune_dir(&path, keep)? {
                retained = true;
            } else {
                ignore_missing(fs::remove_dir(path))?;
            }
        } else if keep.contains(&path) {
            retained = true;
        } else {
            ignore_missing(fs::remove_file(path))?;
        }
    }
    Ok(retained)
}

fn ignore_missing(result: io::Result<()>) -> io::Result<()> {
    result.or_else(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            Ok(())
        } else {
            Err(error)
        }
    })
}
