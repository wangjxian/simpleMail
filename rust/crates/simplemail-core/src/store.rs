use std::{
    collections::{HashMap, HashSet},
    path::Path,
    sync::{Arc, Mutex, MutexGuard, atomic::AtomicBool},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use rusqlite::{Connection, OptionalExtension, Params, Row, Transaction, params};
use serde::{Serialize, de::DeserializeOwned};
use tokio::sync::{Notify, RwLock, watch};

use crate::provider::{
    FolderRole, GMAIL_ARCHIVE, GmailMessage, ImapCursor, ImapDelta, MessageLocation,
    MessageMetadata, RemoteFolder, RemoteLocation, RemoteMessageState, gmail_in_archive,
};

pub type StoreResult<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[derive(Clone)]
pub struct MailStore {
    connection: Arc<Mutex<Connection>>,
    runtimes: Arc<Mutex<HashMap<String, Arc<AccountRuntime>>>>,
    pub(crate) cache_files: Arc<Mutex<()>>,
}

#[derive(Default)]
pub(crate) struct AccountRuntime {
    pub gate: RwLock<()>,
    pub network: watch::Sender<()>,
    pub queue_auth_paused: AtomicBool,
    pub drafts: tokio::sync::Mutex<()>,
    pub outbox_runner: tokio::sync::Mutex<()>,
    pub outbox_wakeup: Notify,
}

pub(crate) fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

macro_rules! model {
    ($name:ident { $($field:ident: $ty:ty $(= $value:expr)?),+ $(,)? }) => {
        #[derive(Clone, Debug, PartialEq, Eq)]
        pub struct $name { $(pub $field: $ty),+ }

        impl Default for $name {
            fn default() -> Self {
                Self { $($field: model!(@default $($value)?)),+ }
            }
        }

        impl $name {
            pub(crate) fn row(row: &Row<'_>) -> rusqlite::Result<Self> {
                Ok(Self { $($field: row.get(stringify!($field))?),+ })
            }
        }
    };
    (@default $value:expr) => { $value };
    (@default) => { Default::default() };
}

model!(ProxyRecord {
    id: String, name: String, kind: String, host: Option<String>, port: Option<u16>,
    username: Option<String>, keychain_ref: Option<String>,
});
model!(Account {
    id: String, email: String, display_name: String, sender_name: String,
    provider_id: String, transport: String,
    imap_host: Option<String>, imap_port: Option<u16>, imap_tls: Option<String>,
    smtp_host: Option<String>, smtp_port: Option<u16>, smtp_tls: Option<String>,
    oauth_client_id: Option<String>, keychain_ref: String, proxy_id: Option<String>,
    sent_autosave: Option<bool>, archive_mode: String = "auto".into(), color_hex: String, signature_html: String,
    sort_order: i64, sync_paused: bool, gmail_history_id: Option<String>,
    initial_sync_done_at: Option<i64>, updated_at: i64,
});
model!(CachedFolder {
    id: i64, account_id: String, remote_name: String, display_name: String,
    role: Option<String>, uid_validity: Option<u32>, uid_next: Option<u32>,
    highest_modseq: Option<u64>, unread_count: i64, total_count: i64,
    is_favorite: bool, favorite_order: Option<i64>,
});
model!(CachedMessage {
    id: i64, account_id: String, rfc_message_id: Option<String>, gmail_id: Option<String>,
    thread_key: String, subject: String, from_addr: String, from_name: String,
    to_json: String, cc_json: String, snippet: String, received_at: i64, is_read: bool,
    is_starred: bool, has_attachments: bool, is_focused: bool, needs_relocate: bool,
    body_path: Option<String>, notified_at: Option<i64>,
});
model!(Contact {
    email: String, display_name: String, has_replied: bool, focus_override: Option<bool>,
    trust_remote_images: bool, is_blocked: bool, last_seen_at: i64,
});
model!(Attachment {
    id: i64, message_id: i64, part_id: String, content_id: Option<String>, filename: String,
    mime_type: String, size: i64, local_path: Option<String>, last_access_at: Option<i64>,
});
model!(Draft {
    id: i64, account_id: String, to_json: String = "[]".into(), cc_json: String = "[]".into(), bcc_json: String = "[]".into(),
    subject: String, body_html: String, importance: String = "normal".into(), in_reply_to: Option<String>,
    references_hdr: Option<String>, attachments_json: String = "[]".into(), remote_ref: Option<String>,
    remote_synced_at: Option<i64>, updated_at: i64,
});
model!(OutboxItem {
    id: i64, account_id: String, draft_id: Option<i64>, mime_path: String, rfc_message_id: String,
    send_after: i64, state: String = "waiting".into(), last_error: Option<String>, created_at: i64,
});
model!(Translation {
    message_id: i64,
    content_hash: String,
    target_lang: String,
    engine_key: String,
    payload_json: String,
    created_at: i64,
});

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FolderCounts {
    pub unread: i64,
    pub total: i64,
}

impl CachedFolder {
    pub fn cursor(&self) -> ImapCursor {
        ImapCursor {
            uid_validity: self.uid_validity,
            uid_next: self.uid_next,
            highest_modseq: self.highest_modseq,
        }
    }
}

impl Account {
    pub fn connection_limit(&self) -> usize {
        match self.provider_id.as_str() {
            "qq" | "tencent-enterprise" => 2,
            _ => 3,
        }
    }
}

pub(crate) fn one<T>(
    db: &Connection,
    sql: &str,
    args: impl Params,
    row: impl FnOnce(&Row<'_>) -> rusqlite::Result<T>,
) -> StoreResult<Option<T>> {
    Ok(db.query_row(sql, args, row).optional()?)
}

pub(crate) fn rows<T>(
    db: &Connection,
    sql: &str,
    args: impl Params,
    row: impl FnMut(&Row<'_>) -> rusqlite::Result<T>,
) -> StoreResult<Vec<T>> {
    Ok(db
        .prepare(sql)?
        .query_map(args, row)?
        .collect::<Result<_, _>>()?)
}

impl MailStore {
    /// Open the account cache and recover interrupted queue operations.
    /// Share the returned store with processors and open it only when no other engine uses the file.
    pub fn open(path: impl AsRef<Path>) -> StoreResult<Self> {
        Self::configure(Connection::open(path)?)
    }

    pub fn open_in_memory() -> StoreResult<Self> {
        Self::configure(Connection::open_in_memory()?)
    }

    fn configure(mut db: Connection) -> StoreResult<Self> {
        db.busy_timeout(Duration::from_secs(5))?;
        db.pragma_update(None, "journal_mode", "WAL")?;
        db.pragma_update(None, "foreign_keys", true)?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let version: u32 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
        match version {
            0 => {
                tx.execute_batch(include_str!("schema.sql"))?;
                tx.pragma_update(None, "user_version", 1)?;
            }
            1 => {}
            2 => {}
            _ => return Err(format!("unsupported mail database schema {version}").into()),
        }
        if version < 2 {
            tx.execute_batch(include_str!("schema_m23.sql"))?;
            tx.pragma_update(None, "user_version", 2)?;
        }
        tx.commit()?;
        let store = Self {
            connection: Arc::new(Mutex::new(db)),
            runtimes: Arc::default(),
            cache_files: Arc::default(),
        };
        store.recover_inflight_ops()?;
        Ok(store)
    }

    pub(crate) fn runtime(&self, account: &str) -> Arc<AccountRuntime> {
        self.runtimes
            .lock()
            .expect("account runtime lock poisoned")
            .entry(account.to_owned())
            .or_default()
            .clone()
    }

    pub(crate) fn on_network_online(&self, account: &str) -> StoreResult<()> {
        self.execute(
            "UPDATE pending_ops SET next_retry_at=NULL WHERE account_id=?1 AND state='queued'",
            [account],
        )?;
        self.runtime(account).network.send_replace(());
        Ok(())
    }

    pub(crate) fn db(&self) -> StoreResult<MutexGuard<'_, Connection>> {
        self.connection
            .lock()
            .map_err(|_| "mail database lock poisoned".into())
    }

    pub(crate) fn write<T>(
        &self,
        operation: impl FnOnce(&Transaction<'_>) -> StoreResult<T>,
    ) -> StoreResult<T> {
        let mut db = self.db()?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let result = operation(&tx)?;
        tx.commit()?;
        Ok(result)
    }

    fn execute(&self, sql: &str, args: impl Params) -> StoreResult<usize> {
        Ok(self.db()?.execute(sql, args)?)
    }

    pub fn upsert_proxy(&self, p: &ProxyRecord) -> StoreResult<()> {
        self.execute(
            "INSERT INTO proxies VALUES (?1,?2,?3,?4,?5,?6,?7)
             ON CONFLICT(id) DO UPDATE SET name=excluded.name,kind=excluded.kind,host=excluded.host,
             port=excluded.port,username=excluded.username,keychain_ref=excluded.keychain_ref",
            params![
                p.id,
                p.name,
                p.kind,
                p.host,
                p.port,
                p.username,
                p.keychain_ref
            ],
        )?;
        Ok(())
    }

    pub fn proxy(&self, id: &str) -> StoreResult<Option<ProxyRecord>> {
        let db = self.db()?;
        one(
            &db,
            "SELECT * FROM proxies WHERE id=?1",
            [id],
            ProxyRecord::row,
        )
    }

    pub fn proxies(&self) -> StoreResult<Vec<ProxyRecord>> {
        let db = self.db()?;
        rows(
            &db,
            "SELECT * FROM proxies ORDER BY name,id",
            [],
            ProxyRecord::row,
        )
    }

    pub fn delete_proxy(&self, id: &str) -> StoreResult<()> {
        self.execute("DELETE FROM proxies WHERE id=?1", [id])?;
        Ok(())
    }

    pub fn insert_account(&self, a: &Account) -> StoreResult<()> {
        self.save_account(a, false)
    }

    pub fn update_account(&self, a: &Account) -> StoreResult<()> {
        self.save_account(a, true)
    }

    fn save_account(&self, a: &Account, update: bool) -> StoreResult<()> {
        let columns = concat!(
            "id,email,display_name,sender_name,provider_id,transport,imap_host,imap_port,imap_tls,",
            "smtp_host,smtp_port,smtp_tls,oauth_client_id,keychain_ref,proxy_id,sent_autosave,archive_mode,",
            "color_hex,signature_html,sort_order,sync_paused,gmail_history_id,initial_sync_done_at,updated_at",
        );
        let assignments = columns
            .split(',')
            .skip(1)
            .enumerate()
            .map(|(index, name)| format!("{name}=?{}", index + 2))
            .collect::<Vec<_>>()
            .join(",");
        let placeholders = (1..=24)
            .map(|i| format!("?{i}"))
            .collect::<Vec<_>>()
            .join(",");
        let sql = if update {
            format!("UPDATE accounts SET {assignments} WHERE id=?1")
        } else {
            format!("INSERT INTO accounts ({columns}) VALUES ({placeholders})")
        };
        let email = a.email.trim().to_lowercase();
        if a.id.is_empty() || email.is_empty() || a.keychain_ref.is_empty() {
            return Err("account ID, email and keychain reference are required".into());
        }
        let archive_mode = if a.archive_mode.is_empty() {
            "auto"
        } else {
            &a.archive_mode
        };
        self.execute(
            &sql,
            params![
                a.id,
                email,
                a.display_name,
                a.sender_name,
                a.provider_id,
                a.transport,
                a.imap_host,
                a.imap_port,
                a.imap_tls,
                a.smtp_host,
                a.smtp_port,
                a.smtp_tls,
                a.oauth_client_id,
                a.keychain_ref,
                a.proxy_id,
                a.sent_autosave,
                archive_mode,
                a.color_hex,
                a.signature_html,
                a.sort_order,
                a.sync_paused,
                a.gmail_history_id,
                a.initial_sync_done_at,
                a.updated_at,
            ],
        )?;
        Ok(())
    }

    pub fn account(&self, id: &str) -> StoreResult<Option<Account>> {
        let db = self.db()?;
        one(
            &db,
            "SELECT * FROM accounts WHERE id=?1",
            [id],
            Account::row,
        )
    }

    pub fn accounts(&self) -> StoreResult<Vec<Account>> {
        let db = self.db()?;
        rows(
            &db,
            "SELECT * FROM accounts ORDER BY sort_order,id",
            [],
            Account::row,
        )
    }

    pub fn delete_account(&self, id: &str) -> StoreResult<()> {
        self.execute("DELETE FROM accounts WHERE id=?1", [id])?;
        Ok(())
    }

    pub fn set_sent_autosave(&self, id: &str, value: Option<bool>) -> StoreResult<()> {
        self.execute(
            "UPDATE accounts SET sent_autosave=?2 WHERE id=?1",
            params![id, value],
        )?;
        Ok(())
    }

    pub fn set_gmail_history_id(&self, id: &str, value: Option<&str>) -> StoreResult<()> {
        self.execute(
            "UPDATE accounts SET gmail_history_id=?2 WHERE id=?1",
            params![id, value],
        )?;
        Ok(())
    }

    pub fn set_initial_sync_done_at(&self, id: &str, value: Option<i64>) -> StoreResult<()> {
        self.execute(
            "UPDATE accounts SET initial_sync_done_at=?2 WHERE id=?1",
            params![id, value],
        )?;
        Ok(())
    }

    pub fn set_sync_paused(&self, id: &str, value: bool) -> StoreResult<()> {
        self.execute(
            "UPDATE accounts SET sync_paused=?2 WHERE id=?1",
            params![id, value],
        )?;
        Ok(())
    }

    pub fn upsert_folder(&self, account: &str, folder: &RemoteFolder) -> StoreResult<i64> {
        let db = self.db()?;
        upsert_folder(&db, account, folder)
    }

    pub fn folders(&self, account: &str) -> StoreResult<Vec<CachedFolder>> {
        let db = self.db()?;
        rows(
            &db,
            "SELECT * FROM folders WHERE account_id=?1 ORDER BY remote_name,id",
            [account],
            CachedFolder::row,
        )
    }

    pub fn folder(&self, id: i64) -> StoreResult<Option<CachedFolder>> {
        let db = self.db()?;
        folder_by_id(&db, id)
    }

    pub fn folder_by_role(
        &self,
        account: &str,
        role: FolderRole,
    ) -> StoreResult<Option<CachedFolder>> {
        let db = self.db()?;
        one(
            &db,
            "SELECT * FROM folders WHERE account_id=?1 AND role=?2 ORDER BY id LIMIT 1",
            params![account, role.as_str()],
            CachedFolder::row,
        )
    }

    pub fn folder_by_remote(
        &self,
        account: &str,
        remote: &str,
    ) -> StoreResult<Option<CachedFolder>> {
        let db = self.db()?;
        folder_by_remote(&db, account, remote)
    }

    pub fn reconcile_folders(&self, account: &str, folders: &[RemoteFolder]) -> StoreResult<()> {
        self.write(|tx| {
            let names: HashSet<_> = folders.iter().map(|f| &f.remote_name).collect();
            for folder in folders {
                upsert_folder(tx, account, folder)?;
            }
            for (id, name) in rows(
                tx,
                "SELECT id,remote_name FROM folders WHERE account_id=?1",
                [account],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
            )? {
                if !names.contains(&name) {
                    tx.execute("DELETE FROM folders WHERE id=?1", [id])?;
                }
            }
            prune_unlinked_imap(tx, account)?;
            Ok(())
        })
    }

    pub fn delete_folder(&self, id: i64) -> StoreResult<()> {
        self.write(|tx| {
            if let Some(folder) = folder_by_id(tx, id)? {
                tx.execute("DELETE FROM folders WHERE id=?1", [id])?;
                prune_unlinked_imap(tx, &folder.account_id)?;
            }
            Ok(())
        })
    }

    pub fn update_imap_cursor(&self, id: i64, cursor: ImapCursor) -> StoreResult<()> {
        let db = self.db()?;
        set_cursor(&db, id, cursor)
    }

    pub fn set_favorite(&self, id: i64, favorite: bool, order: Option<i64>) -> StoreResult<()> {
        self.execute(
            "UPDATE folders SET is_favorite=?2,favorite_order=?3 WHERE id=?1",
            params![id, favorite, order],
        )?;
        Ok(())
    }

    pub fn recompute_folder_counts(&self, id: i64) -> StoreResult<()> {
        let db = self.db()?;
        recount_folder(&db, id)
    }

    pub fn unified_counts(&self, role: FolderRole) -> StoreResult<FolderCounts> {
        Ok(self.db()?.query_row(
            "SELECT COUNT(DISTINCT CASE WHEN NOT m.is_read THEN m.id END), COUNT(DISTINCT m.id)
             FROM messages m JOIN message_folders mf ON m.id=mf.message_id JOIN folders f ON f.id=mf.folder_id WHERE f.role=?1",
            [role.as_str()], |r| Ok(FolderCounts { unread: r.get(0)?, total: r.get(1)? }),
        )?)
    }

    pub fn favorite_folders(&self) -> StoreResult<Vec<CachedFolder>> {
        let db = self.db()?;
        rows(
            &db,
            "SELECT * FROM folders WHERE is_favorite=1",
            [],
            CachedFolder::row,
        )
    }

    pub fn filtered_messages(
        &self,
        folder: Option<i64>,
        role: Option<FolderRole>,
        filter: u8,
        limit: u32,
        offset: u32,
    ) -> StoreResult<Vec<CachedMessage>> {
        let db = self.db()?;
        rows(
            &db,
            "SELECT m.* FROM messages m WHERE EXISTS (
                SELECT 1 FROM message_folders mf JOIN folders f ON f.id=mf.folder_id
                WHERE mf.message_id=m.id AND (f.id=?1 OR f.role=?2))
             AND CASE ?3 WHEN 1 THEN NOT m.is_read WHEN 2 THEN m.is_starred
                         WHEN 3 THEN m.has_attachments ELSE 1 END
             ORDER BY m.received_at DESC,m.id DESC LIMIT ?4 OFFSET ?5",
            params![folder, role.map(FolderRole::as_str), filter, limit, offset],
            CachedMessage::row,
        )
    }

    pub fn message(&self, id: i64) -> StoreResult<Option<CachedMessage>> {
        let db = self.db()?;
        message_by_id(&db, id)
    }

    pub fn message_detail(
        &self,
        id: i64,
    ) -> StoreResult<Option<(CachedMessage, Vec<RemoteLocation>)>> {
        let db = self.db()?;
        message_by_id(&db, id)?
            .map(|message| Ok((message, locations(&db, id)?)))
            .transpose()
    }

    pub fn messages_in_folder(
        &self,
        folder: i64,
        limit: u32,
        offset: u32,
    ) -> StoreResult<Vec<CachedMessage>> {
        let db = self.db()?;
        rows(
            &db,
            "SELECT m.* FROM messages m JOIN message_folders mf ON m.id=mf.message_id
                   WHERE mf.folder_id=?1 ORDER BY m.received_at DESC,m.id DESC LIMIT ?2 OFFSET ?3",
            params![folder, limit, offset],
            CachedMessage::row,
        )
    }

    pub fn unified_messages(
        &self,
        role: FolderRole,
        limit: u32,
        offset: u32,
    ) -> StoreResult<Vec<CachedMessage>> {
        let db = self.db()?;
        rows(
            &db,
            "SELECT m.* FROM messages m WHERE EXISTS (
                     SELECT 1 FROM message_folders mf JOIN folders f ON f.id=mf.folder_id
                     WHERE mf.message_id=m.id AND f.role=?1)
                   ORDER BY m.received_at DESC,m.id DESC LIMIT ?2 OFFSET ?3",
            params![role.as_str(), limit, offset],
            CachedMessage::row,
        )
    }

    pub fn upsert_imap_message(
        &self,
        folder: i64,
        uid: u32,
        data: &MessageMetadata,
    ) -> StoreResult<i64> {
        self.write(|tx| {
            let folder = folder_by_id(tx, folder)?.ok_or("missing folder")?;
            let (id, _) = upsert_imap(tx, &folder, uid, data)?;
            recount_folder(tx, folder.id)?;
            Ok(id)
        })
    }

    pub fn upsert_gmail_message(&self, account: &str, message: &GmailMessage) -> StoreResult<i64> {
        self.write(|tx| {
            let (id, _) = upsert_gmail(tx, account, message)?;
            recount_account(tx, account)?;
            Ok(id)
        })
    }

    pub fn set_flags(&self, id: i64, read: bool, starred: bool) -> StoreResult<()> {
        self.write(|tx| {
            if let Some(message) = message_by_id(tx, id)? {
                tx.execute(
                    "UPDATE messages SET is_read=?2,is_starred=?3 WHERE id=?1",
                    params![id, read, starred],
                )?;
                recount_account(tx, &message.account_id)?;
            }
            Ok(())
        })
    }

    pub fn set_needs_relocate(&self, id: i64, value: bool) -> StoreResult<()> {
        self.execute(
            "UPDATE messages SET needs_relocate=?2 WHERE id=?1",
            params![id, value],
        )?;
        Ok(())
    }

    pub fn set_body_path(&self, id: i64, path: Option<&str>) -> StoreResult<()> {
        self.execute(
            "UPDATE messages SET body_path=?2 WHERE id=?1",
            params![id, path],
        )?;
        Ok(())
    }

    pub fn set_notified_at(&self, id: i64, value: Option<i64>) -> StoreResult<()> {
        self.execute(
            "UPDATE messages SET notified_at=?2 WHERE id=?1",
            params![id, value],
        )?;
        Ok(())
    }

    pub fn delete_message(&self, id: i64) -> StoreResult<()> {
        self.write(|tx| {
            if let Some(message) = message_by_id(tx, id)? {
                tx.execute("DELETE FROM messages WHERE id=?1", [id])?;
                recount_account(tx, &message.account_id)?;
            }
            Ok(())
        })
    }

    pub fn claim_notification(
        &self,
        account: &str,
        id: i64,
        only_focused: bool,
    ) -> StoreResult<bool> {
        Ok(self.execute(
            "UPDATE messages SET notified_at=?3 WHERE id=?1 AND account_id=?2
             AND notified_at IS NULL AND is_read=0 AND (?4=0 OR is_focused=1)
             AND EXISTS (SELECT 1 FROM accounts WHERE id=?2 AND initial_sync_done_at IS NOT NULL)
             AND NOT EXISTS (SELECT 1 FROM contacts WHERE email=messages.from_addr COLLATE NOCASE AND is_blocked=1)",
            params![id, account, now(), only_focused],
        )? == 1)
    }

    pub fn recent_unnotified_messages(&self) -> StoreResult<Vec<(String, i64)>> {
        let db = self.db()?;
        rows(
            &db,
            "SELECT m.account_id,m.id FROM messages m JOIN accounts a ON a.id=m.account_id
             WHERE a.initial_sync_done_at IS NOT NULL AND m.received_at>=?1
               AND m.received_at>=a.initial_sync_done_at
               AND m.notified_at IS NULL AND m.is_read=0
               AND EXISTS (SELECT 1 FROM message_folders mf JOIN folders f ON f.id=mf.folder_id
                           WHERE mf.message_id=m.id AND f.role='inbox')
             ORDER BY m.account_id,m.received_at",
            [now() - 15 * 60],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
    }

    pub fn remove_from_folder(&self, message: i64, folder: i64) -> StoreResult<()> {
        self.write(|tx| {
            tx.execute(
                "DELETE FROM message_folders WHERE message_id=?1 AND folder_id=?2",
                params![message, folder],
            )?;
            if let Some(folder) = folder_by_id(tx, folder)? {
                prune_unlinked_imap(tx, &folder.account_id)?;
                recount_folder(tx, folder.id)?;
            }
            Ok(())
        })
    }

    pub fn purge_folder(&self, folder: i64) -> StoreResult<()> {
        self.write(|tx| {
            if let Some(folder) = folder_by_id(tx, folder)? {
                tx.execute(
                    "DELETE FROM message_folders WHERE folder_id=?1",
                    [folder.id],
                )?;
                prune_unlinked_imap(tx, &folder.account_id)?;
                recount_folder(tx, folder.id)?;
            }
            Ok(())
        })
    }

    pub fn setting<T: DeserializeOwned>(&self, key: &str) -> StoreResult<Option<T>> {
        let db = self.db()?;
        one(
            &db,
            "SELECT value_json FROM settings WHERE key=?1",
            [key],
            |r| r.get::<_, String>(0),
        )?
        .map(|json| Ok(serde_json::from_str(&json)?))
        .transpose()
    }

    pub fn set_setting<T: Serialize>(&self, key: &str, value: &T) -> StoreResult<()> {
        self.execute("INSERT INTO settings VALUES (?1,?2) ON CONFLICT(key) DO UPDATE SET value_json=excluded.value_json",
            params![key,serde_json::to_string(value)?])?;
        Ok(())
    }

    pub fn delete_setting(&self, key: &str) -> StoreResult<()> {
        self.execute("DELETE FROM settings WHERE key=?1", [key])?;
        Ok(())
    }
}

pub(crate) fn folder_by_id(db: &Connection, id: i64) -> StoreResult<Option<CachedFolder>> {
    one(
        db,
        "SELECT * FROM folders WHERE id=?1",
        [id],
        CachedFolder::row,
    )
}

pub(crate) fn folder_by_remote(
    db: &Connection,
    account: &str,
    remote: &str,
) -> StoreResult<Option<CachedFolder>> {
    one(
        db,
        "SELECT * FROM folders WHERE account_id=?1 AND remote_name=?2",
        params![account, remote],
        CachedFolder::row,
    )
}

pub(crate) fn message_by_id(db: &Connection, id: i64) -> StoreResult<Option<CachedMessage>> {
    one(
        db,
        "SELECT * FROM messages WHERE id=?1",
        [id],
        CachedMessage::row,
    )
}

pub(crate) fn upsert_folder(
    db: &Connection,
    account: &str,
    folder: &RemoteFolder,
) -> StoreResult<i64> {
    Ok(db.query_row(
        "INSERT INTO folders(account_id,remote_name,display_name,role) VALUES (?1,?2,?3,?4)
         ON CONFLICT(account_id,remote_name) DO UPDATE SET display_name=excluded.display_name,role=excluded.role RETURNING id",
        params![account,folder.remote_name,folder.display_name,folder.role.map(FolderRole::as_str)], |r| r.get(0),
    )?)
}

fn set_cursor(db: &Connection, id: i64, cursor: ImapCursor) -> StoreResult<()> {
    db.execute(
        "UPDATE folders SET uid_validity=?2,uid_next=?3,highest_modseq=?4 WHERE id=?1",
        params![
            id,
            cursor.uid_validity,
            cursor.uid_next,
            cursor.highest_modseq
        ],
    )?;
    Ok(())
}

pub(crate) fn locations(db: &Connection, id: i64) -> StoreResult<Vec<RemoteLocation>> {
    rows(
        db,
        "SELECT f.remote_name,f.uid_validity,mf.uid FROM message_folders mf
              JOIN folders f ON f.id=mf.folder_id WHERE mf.message_id=?1 ORDER BY f.id",
        [id],
        |r| {
            Ok(RemoteLocation {
                folder: r.get(0)?,
                uid_validity: r.get(1)?,
                uid: r.get(2)?,
            })
        },
    )
}

impl CachedMessage {
    pub(crate) fn location(&self, locations: Vec<RemoteLocation>) -> MessageLocation {
        MessageLocation {
            gmail_id: self.gmail_id.clone(),
            rfc_message_id: self.rfc_message_id.clone(),
            locations,
        }
    }
}

pub(crate) fn recount_folder(db: &Connection, id: i64) -> StoreResult<()> {
    db.execute("UPDATE folders SET (unread_count,total_count)=(
                  SELECT COUNT(*) FILTER (WHERE NOT m.is_read),COUNT(*)
                  FROM message_folders mf JOIN messages m ON m.id=mf.message_id WHERE mf.folder_id=?1
                ) WHERE id=?1", [id])?;
    Ok(())
}

pub(crate) fn recount_account(db: &Connection, account: &str) -> StoreResult<()> {
    db.execute("UPDATE folders SET (unread_count,total_count)=(
                  SELECT COUNT(*) FILTER (WHERE NOT m.is_read),COUNT(*)
                  FROM message_folders mf JOIN messages m ON m.id=mf.message_id WHERE mf.folder_id=folders.id
                ) WHERE account_id=?1", [account])?;
    Ok(())
}

pub(crate) fn prune_unlinked_gmail(db: &Connection, account: &str) -> StoreResult<()> {
    db.execute(
        "DELETE FROM messages WHERE account_id=?1 AND gmail_id IS NOT NULL
        AND NOT EXISTS(SELECT 1 FROM message_folders WHERE message_id=messages.id)
        AND NOT EXISTS(SELECT 1 FROM pending_ops WHERE message_id=messages.id)",
        [account],
    )?;
    Ok(())
}

fn prune_unlinked_imap(db: &Connection, account: &str) -> StoreResult<()> {
    db.execute(
        "DELETE FROM messages WHERE account_id=?1 AND gmail_id IS NULL
                AND id NOT IN (SELECT message_id FROM message_folders)
                AND id NOT IN (SELECT message_id FROM pending_ops)",
        [account],
    )?;
    Ok(())
}

pub(crate) fn merge_imap_uid(db: &Connection, id: i64, folder: i64, uid: u32) -> StoreResult<()> {
    let duplicate = one(
        db,
        "SELECT message_id FROM message_folders
        WHERE folder_id=?1 AND uid=?2 AND message_id<>?3",
        params![folder, uid, id],
        |r| r.get::<_, i64>(0),
    )?;
    if let Some(duplicate) = duplicate {
        if pending(db, duplicate)? {
            return Err("IMAP UID belongs to another message with pending operations".into());
        }
        db.execute(
            "DELETE FROM message_folders WHERE folder_id=?1 AND message_id=?2",
            params![folder, duplicate],
        )?;
        db.execute(
            "DELETE FROM messages WHERE id=?1 AND NOT EXISTS(
            SELECT 1 FROM message_folders WHERE message_id=?1)",
            [duplicate],
        )?;
    }
    Ok(())
}

pub(crate) fn uid_in_epoch(loc: &RemoteLocation, folder: &CachedFolder) -> Option<u32> {
    if folder.uid_validity.is_some() && loc.uid_validity != folder.uid_validity {
        return None;
    }
    loc.uid
}

pub(crate) fn replace_state(
    db: &Connection,
    msg: &CachedMessage,
    state: &RemoteMessageState,
) -> StoreResult<()> {
    let mut needs_relocate = false;
    db.execute("DELETE FROM message_folders WHERE message_id=?1", [msg.id])?;
    for loc in &state.locations {
        if let Some(folder) = folder_by_remote(db, &msg.account_id, &loc.folder)? {
            let uid = uid_in_epoch(loc, &folder);
            if let Some(uid) = uid {
                merge_imap_uid(db, msg.id, folder.id, uid)?;
            }
            needs_relocate |= msg.gmail_id.is_none() && uid.is_none();
            db.execute(
                "INSERT INTO message_folders VALUES (?1,?2,?3)",
                params![msg.id, folder.id, uid],
            )?;
        }
    }
    db.execute(
        "UPDATE messages SET is_read=?2,is_starred=?3,needs_relocate=?4 WHERE id=?1",
        params![msg.id, state.is_read, state.is_starred, needs_relocate],
    )?;
    Ok(())
}

pub(crate) fn gmail_state(message: &GmailMessage) -> RemoteMessageState {
    let mut labels = message.labels.clone();
    if gmail_in_archive(&labels) {
        labels.push(GMAIL_ARCHIVE.into());
    }
    labels.sort_unstable();
    labels.dedup();
    RemoteMessageState {
        is_read: !labels.iter().any(|name| name == "UNREAD"),
        is_starred: labels.iter().any(|name| name == "STARRED"),
        locations: labels
            .into_iter()
            .map(|folder| RemoteLocation {
                folder,
                uid_validity: None,
                uid: None,
            })
            .collect(),
    }
}

fn save_metadata(
    db: &Connection,
    id: Option<i64>,
    account: &str,
    gmail_id: Option<&str>,
    m: &MessageMetadata,
) -> StoreResult<i64> {
    Ok(db.query_row(
        "INSERT INTO messages (id,account_id,gmail_id,rfc_message_id,thread_key,subject,from_addr,from_name,
                  to_json,cc_json,snippet,received_at,is_read,is_starred,has_attachments)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15)
         ON CONFLICT(id) DO UPDATE SET rfc_message_id=excluded.rfc_message_id,thread_key=excluded.thread_key,
             subject=excluded.subject,from_addr=excluded.from_addr,from_name=excluded.from_name,
             to_json=excluded.to_json,cc_json=excluded.cc_json,snippet=excluded.snippet,received_at=excluded.received_at,
             is_read=excluded.is_read,is_starred=excluded.is_starred,
             has_attachments=CASE WHEN messages.body_path IS NULL THEN excluded.has_attachments
                                  ELSE messages.has_attachments END RETURNING id",
        params![id,account,gmail_id,m.rfc_message_id,m.thread_key,m.subject,m.from_addr,m.from_name,
            serde_json::to_string(&m.to)?,serde_json::to_string(&m.cc)?,m.snippet,m.received_at,m.is_read,m.is_starred,m.has_attachments],
        |r| r.get(0),
    )?)
}

fn pending(db: &Connection, id: i64) -> StoreResult<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pending_ops WHERE message_id=?1)",
        [id],
        |r| r.get(0),
    )?)
}

pub(crate) fn upsert_gmail(
    db: &Connection,
    account: &str,
    message: &GmailMessage,
) -> StoreResult<(i64, bool)> {
    let existing = one(
        db,
        "SELECT id FROM messages WHERE account_id=?1 AND gmail_id=?2",
        params![account, message.id],
        |r| r.get(0),
    )?;
    if let Some(id) = existing
        && pending(db, id)?
    {
        return Ok((id, false));
    }
    let state = gmail_state(message);
    let mut metadata = message.metadata.clone();
    metadata.is_read = state.is_read;
    metadata.is_starred = state.is_starred;
    let id = save_metadata(db, existing, account, Some(&message.id), &metadata)?;
    let row = message_by_id(db, id)?.ok_or("missing Gmail message")?;
    replace_state(db, &row, &state)?;
    Ok((id, existing.is_none()))
}

fn upsert_imap(
    db: &Connection,
    folder: &CachedFolder,
    uid: u32,
    data: &MessageMetadata,
) -> StoreResult<(i64, bool)> {
    let direct = one(
        db,
        "SELECT message_id FROM message_folders WHERE folder_id=?1 AND uid=?2",
        params![folder.id, uid],
        |r| r.get::<_, i64>(0),
    )?;
    let queued = one(db, "SELECT p.message_id FROM pending_ops p JOIN json_each(p.payload_json,'$.remote.locations') l
        WHERE p.account_id=?1 AND json_extract(l.value,'$.folder')=?2 AND json_extract(l.value,'$.uid')=?3
          AND json_extract(l.value,'$.uid_validity') IS ?4 LIMIT 1",
        params![folder.account_id,folder.remote_name,uid,folder.uid_validity], |r| r.get::<_,i64>(0))?;
    if let Some(id) = queued {
        return Ok((id, false));
    }
    let mut existing = direct;
    if existing.is_none()
        && let Some(rfc) = &data.rfc_message_id
    {
        let queued = rows(
            db,
            "SELECT DISTINCT m.id FROM messages m JOIN pending_ops p ON p.message_id=m.id
             JOIN json_each(p.payload_json,'$.remote.locations') l
             WHERE m.account_id=?1 AND m.rfc_message_id=?2 AND m.gmail_id IS NULL
               AND json_extract(l.value,'$.folder')=?3 AND json_extract(l.value,'$.uid') IS NULL
             LIMIT 2",
            params![folder.account_id, rfc, folder.remote_name],
            |r| r.get::<_, i64>(0),
        )?;
        if let [id] = queued.as_slice() {
            crate::queue::record_synced_state(db, *id, folder, uid, data)?;
            return Ok((*id, false));
        }
        let matches = rows(
            db,
            "SELECT m.id FROM messages m JOIN message_folders mf ON m.id=mf.message_id
             WHERE m.account_id=?1 AND m.rfc_message_id=?2 AND m.needs_relocate=1
               AND mf.folder_id=?3 AND mf.uid IS NULL LIMIT 2",
            params![folder.account_id, rfc, folder.id],
            |r| r.get::<_, i64>(0),
        )?;
        if let [id] = matches.as_slice() {
            existing = Some(*id);
        }
    }
    if let Some(id) = existing
        && pending(db, id)?
    {
        return Ok((id, false));
    }
    let id = save_metadata(db, existing, &folder.account_id, None, data)?;
    db.execute("INSERT INTO message_folders VALUES (?1,?2,?3) ON CONFLICT(message_id,folder_id) DO UPDATE SET uid=excluded.uid",
        params![id,folder.id,uid])?;
    db.execute("UPDATE messages SET needs_relocate=0 WHERE id=?1", [id])?;
    Ok((id, existing.is_none()))
}

impl MailStore {
    pub(crate) fn apply_imap_delta(
        &self,
        folder: &CachedFolder,
        delta: &ImapDelta,
    ) -> StoreResult<Vec<i64>> {
        self.write(|tx| {
            let changed_validity = folder.uid_validity != delta.cursor.uid_validity;
            let prior_uid: Option<u32> = tx.query_row(
                "SELECT MAX(uid) FROM message_folders WHERE folder_id=?1",
                [folder.id],
                |r| r.get(0),
            )?;
            let mut invalidated = HashSet::new();
            let mut folder = folder.clone();
            folder.uid_validity = delta.cursor.uid_validity;
            if delta.reset && changed_validity {
                invalidated.extend(rows(
                    tx,
                    "SELECT message_id FROM message_folders
                    WHERE folder_id=?1 AND uid IS NOT NULL",
                    [folder.id],
                    |r| r.get::<_, i64>(0),
                )?);
                tx.execute(
                    "UPDATE messages SET needs_relocate=1 WHERE id IN
                    (SELECT message_id FROM message_folders WHERE folder_id=?1 AND uid IS NOT NULL)
                    AND id NOT IN (SELECT message_id FROM pending_ops)",
                    [folder.id],
                )?;
                tx.execute(
                    "UPDATE message_folders SET uid=NULL WHERE folder_id=?1",
                    [folder.id],
                )?;
            }
            set_cursor(tx, folder.id, delta.cursor)?;
            let mut arrivals = Vec::new();
            for (uid, metadata) in &delta.messages {
                let (id, inserted) = upsert_imap(tx, &folder, *uid, metadata)?;
                if inserted
                    && !delta.suppress_arrivals
                    && !changed_validity
                    && (!delta.reset || *uid > prior_uid.unwrap_or(0))
                    && folder.role.as_deref() == Some("inbox")
                {
                    arrivals.push(id);
                }
            }
            for flags in &delta.flags {
                tx.execute(
                    "UPDATE messages SET is_read=?3,is_starred=?4 WHERE id=(
                    SELECT message_id FROM message_folders WHERE folder_id=?1 AND uid=?2)
                    AND id NOT IN (SELECT message_id FROM pending_ops)",
                    params![folder.id, flags.uid, flags.is_read, flags.is_starred],
                )?;
            }
            if let Some(recent) = &delta.recent_uids {
                let observed: HashSet<_> = recent.iter().copied().collect();
                let first = recent.iter().min().copied().unwrap_or(0);
                let memberships = rows(
                    tx,
                    "SELECT message_id,uid FROM message_folders WHERE folder_id=?1
                     AND message_id NOT IN (SELECT message_id FROM pending_ops)",
                    [folder.id],
                    |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Option<u32>>(1)?)),
                )?;
                for (message, uid) in memberships {
                    // A no-COPYUID move may still be propagating. A window cannot disprove its presence.
                    if uid.is_some_and(|uid| {
                        (delta.reset || delta.complete_membership || uid >= first)
                            && !observed.contains(&uid)
                    }) || (uid.is_none() && invalidated.contains(&message))
                    {
                        tx.execute(
                            "DELETE FROM message_folders WHERE folder_id=?1 AND message_id=?2",
                            params![folder.id, message],
                        )?;
                    }
                }
            }
            prune_unlinked_imap(tx, &folder.account_id)?;
            recount_account(tx, &folder.account_id)?;
            Ok(arrivals)
        })
    }
}

macro_rules! record_crud {
    ($type:ident, $table:literal, $parent:ident: $parent_ty:ty,
     $save:ident, $get:ident, $list:ident, $delete:ident, [$($field:ident),+]) => {
        impl MailStore {
            pub fn $save(&self, record: &$type) -> StoreResult<i64> {
                let columns = concat!("id" $(, ",", stringify!($field))+);
                let placeholders = columns.split(',').enumerate()
                    .map(|(i, _)| format!("?{}", i + 1)).collect::<Vec<_>>().join(",");
                let updates = columns.split(',').skip(1)
                    .map(|column| format!("{column}=excluded.{column}")).collect::<Vec<_>>().join(",");
                let sql = format!(
                    "INSERT INTO {} ({columns}) VALUES ({placeholders})
                     ON CONFLICT(id) DO UPDATE SET {updates} RETURNING id", $table
                );
                Ok(self.db()?.query_row(&sql, params![(record.id != 0).then_some(record.id), $(record.$field),+], |r| r.get(0))?)
            }

            pub fn $get(&self, id: i64) -> StoreResult<Option<$type>> {
                let db = self.db()?;
                one(&db, concat!("SELECT * FROM ", $table, " WHERE id=?1"), [id], $type::row)
            }

            pub fn $list(&self, parent: $parent_ty) -> StoreResult<Vec<$type>> {
                let db = self.db()?;
                rows(&db, concat!("SELECT * FROM ", $table, " WHERE ", stringify!($parent), "=?1 ORDER BY id"),
                    [parent], $type::row)
            }

            pub fn $delete(&self, id: i64) -> StoreResult<()> {
                self.execute(concat!("DELETE FROM ", $table, " WHERE id=?1"), [id])?;
                Ok(())
            }
        }
    };
}

record_crud!(Attachment, "attachments", message_id: i64, save_attachment, attachment, attachments, delete_attachment,
    [message_id, part_id, content_id, filename, mime_type, size, local_path, last_access_at]);
record_crud!(Draft, "drafts", account_id: &str, save_draft, draft, drafts, delete_draft,
    [account_id, to_json, cc_json, bcc_json, subject, body_html, importance, in_reply_to, references_hdr,
     attachments_json, remote_ref, remote_synced_at, updated_at]);
record_crud!(OutboxItem, "outbox", account_id: &str, save_outbox_item, outbox_item, outbox, delete_outbox_item,
    [account_id, draft_id, mime_path, rfc_message_id, send_after, state, last_error, created_at]);

impl MailStore {
    pub fn editable_drafts(&self, account: Option<&str>) -> StoreResult<Vec<Draft>> {
        let db = self.db()?;
        rows(
            &db,
            "SELECT d.* FROM drafts d WHERE (?1 IS NULL OR d.account_id=?1)
            AND NOT EXISTS (SELECT 1 FROM outbox o WHERE o.draft_id=d.id AND o.state<>'sent')",
            [account],
            Draft::row,
        )
    }

    pub fn visible_outbox(&self, account: Option<&str>) -> StoreResult<Vec<(OutboxItem, String)>> {
        let db = self.db()?;
        rows(&db, "SELECT o.*,COALESCE(d.subject,'') AS draft_subject FROM outbox o
            LEFT JOIN drafts d ON d.id=o.draft_id WHERE o.state<>'sent' AND (?1 IS NULL OR o.account_id=?1)
            ORDER BY o.created_at DESC,o.id DESC", [account],
            |row| Ok((OutboxItem::row(row)?,row.get("draft_subject")?)))
    }

    pub fn upsert_contact(&self, c: &Contact) -> StoreResult<()> {
        self.execute("INSERT INTO contacts VALUES (?1,?2,?3,?4,?5,?6,?7)
            ON CONFLICT(email) DO UPDATE SET display_name=excluded.display_name,has_replied=excluded.has_replied,
            focus_override=excluded.focus_override,trust_remote_images=excluded.trust_remote_images,
            is_blocked=excluded.is_blocked,last_seen_at=excluded.last_seen_at",
            params![c.email,c.display_name,c.has_replied,c.focus_override,c.trust_remote_images,c.is_blocked,c.last_seen_at])?;
        Ok(())
    }

    pub fn contact(&self, email: &str) -> StoreResult<Option<Contact>> {
        let db = self.db()?;
        one(
            &db,
            "SELECT * FROM contacts WHERE email=?1",
            [email],
            Contact::row,
        )
    }

    pub fn contacts(&self) -> StoreResult<Vec<Contact>> {
        let db = self.db()?;
        rows(
            &db,
            "SELECT * FROM contacts ORDER BY last_seen_at DESC,email",
            [],
            Contact::row,
        )
    }

    pub fn matching_contacts(&self, query: &str, limit: u32) -> StoreResult<Vec<Contact>> {
        let db = self.db()?;
        rows(
            &db,
            "WITH known AS (
                 SELECT * FROM contacts
                 UNION ALL
                 SELECT lower(from_addr), max(from_name), 0, NULL, 0, 0, MAX(received_at)
                 FROM messages WHERE from_addr<>'' AND NOT EXISTS
                     (SELECT 1 FROM contacts WHERE email=from_addr COLLATE NOCASE)
                 GROUP BY lower(from_addr)
             ) SELECT * FROM known WHERE NOT is_blocked AND
                  (instr(lower(email),lower(?1))>0 OR instr(lower(display_name),lower(?1))>0)
               ORDER BY last_seen_at DESC,email LIMIT ?2",
            params![query, limit],
            Contact::row,
        )
    }

    pub fn delete_contact(&self, email: &str) -> StoreResult<()> {
        self.execute("DELETE FROM contacts WHERE email=?1", [email])?;
        Ok(())
    }

    pub fn upsert_translation(&self, t: &Translation) -> StoreResult<()> {
        self.execute(
            "INSERT INTO translation_cache VALUES (?1,?2,?3,?4,?5,?6)
            ON CONFLICT(message_id,content_hash,target_lang,engine_key) DO UPDATE
            SET payload_json=excluded.payload_json,created_at=excluded.created_at",
            params![
                t.message_id,
                t.content_hash,
                t.target_lang,
                t.engine_key,
                t.payload_json,
                t.created_at
            ],
        )?;
        Ok(())
    }

    pub fn translation(
        &self,
        id: i64,
        hash: &str,
        lang: &str,
        engine: &str,
    ) -> StoreResult<Option<Translation>> {
        let db = self.db()?;
        one(
            &db,
            "SELECT * FROM translation_cache WHERE message_id=?1 AND content_hash=?2 AND target_lang=?3 AND engine_key=?4",
            params![id, hash, lang, engine],
            Translation::row,
        )
    }

    pub fn delete_translation(
        &self,
        id: i64,
        hash: &str,
        lang: &str,
        engine: &str,
    ) -> StoreResult<()> {
        self.execute("DELETE FROM translation_cache WHERE message_id=?1 AND content_hash=?2 AND target_lang=?3 AND engine_key=?4",
            params![id,hash,lang,engine])?;
        Ok(())
    }

    pub fn clear_translations(&self) -> StoreResult<()> {
        self.execute("DELETE FROM translation_cache", [])?;
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn account(id: &str, transport: &str) -> Account {
        Account {
            id: id.into(),
            email: format!("{id}@example.test"),
            keychain_ref: format!("mail:{id}"),
            provider_id: "qq".into(),
            transport: transport.into(),
            ..Default::default()
        }
    }

    pub(crate) fn remote(name: &str, role: Option<FolderRole>) -> RemoteFolder {
        RemoteFolder {
            remote_name: name.into(),
            display_name: name.into(),
            role,
            delimiter: Some("/".into()),
        }
    }

    #[test]
    fn schema_reopens_with_wal_foreign_keys_and_contentless_fts() -> StoreResult<()> {
        let path = std::env::temp_dir().join(format!(
            "simplemail-test-{}-{}.db",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        ));
        struct Remove(std::path::PathBuf);
        impl Drop for Remove {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.0);
            }
        }
        let _remove = Remove(path.clone());
        for _ in 0..2 {
            let store = MailStore::open(&path)?;
            let db = store.db()?;
            assert_eq!(
                db.pragma_query_value(None, "journal_mode", |r| r.get::<_, String>(0))?,
                "wal"
            );
            assert_eq!(
                db.pragma_query_value(None, "user_version", |r| r.get::<_, u32>(0))?,
                2
            );
            assert_eq!(
                db.pragma_query_value(None, "foreign_keys", |r| r.get::<_, u32>(0))?,
                1
            );
            assert_eq!(
                db.pragma_query_value(None, "busy_timeout", |r| r.get::<_, u32>(0))?,
                5000
            );
            let names = rows(
                &db,
                "SELECT name FROM sqlite_schema WHERE type='table' ORDER BY name",
                [],
                |r| r.get::<_, String>(0),
            )?;
            for table in [
                "accounts",
                "attachments",
                "contacts",
                "drafts",
                "folders",
                "message_folders",
                "messages",
                "messages_fts",
                "outbox",
                "pending_ops",
                "proxies",
                "settings",
                "snoozes",
                "translation_cache",
            ] {
                assert!(names.iter().any(|name| name == table), "{table}");
            }
            let indexes = rows(
                &db,
                "SELECT name FROM sqlite_schema WHERE name LIKE 'idx_%'",
                [],
                |r| r.get::<_, String>(0),
            )?;
            assert_eq!(indexes.len(), 6);
            db.execute(
                "INSERT INTO messages_fts(rowid,subject,sender,body) VALUES (1,'café','','')",
                [],
            )?;
            assert_eq!(
                db.query_row(
                    "SELECT rowid FROM messages_fts WHERE messages_fts MATCH 'cafe'",
                    [],
                    |r| r.get::<_, i64>(0)
                )?,
                1
            );
            db.execute("DELETE FROM messages_fts WHERE rowid=1", [])?;
        }
        Ok(())
    }

    #[test]
    fn accounts_are_isolated_and_gmail_memberships_are_deduplicated() -> StoreResult<()> {
        let store = MailStore::open_in_memory()?;
        let mut first = account("first", "gmail_api");
        first.email = "Mixed@Example.Test".into();
        store.insert_account(&first)?;
        let mut second = account("second", "imap");
        second.email = "mixed@example.test".into();
        assert!(store.insert_account(&second).is_err());
        second.email = "second@example.test".into();
        second.sort_order = -1;
        store.insert_account(&second)?;
        assert_eq!(store.accounts()?[0].id, "second");
        let inbox = store.upsert_folder("first", &remote("INBOX", Some(FolderRole::Inbox)))?;
        let other = store.upsert_folder("first", &remote("also-inbox", Some(FolderRole::Inbox)))?;
        let isolated = store.upsert_folder("second", &remote("INBOX", Some(FolderRole::Inbox)))?;
        let mut msg = GmailMessage {
            id: "shared".into(),
            labels: vec!["INBOX".into(), "also-inbox".into(), "UNREAD".into()],
            metadata: MessageMetadata {
                thread_key: "t".into(),
                ..Default::default()
            },
        };
        let local = store.upsert_gmail_message("first", &msg)?;
        assert_eq!(store.message_detail(local)?.unwrap().1.len(), 2);
        assert_eq!(
            store.unified_counts(FolderRole::Inbox)?,
            FolderCounts {
                unread: 1,
                total: 1
            }
        );
        assert_eq!(store.unified_messages(FolderRole::Inbox, 10, 0)?.len(), 1);
        assert!(store.messages_in_folder(isolated, 10, 0)?.is_empty());
        msg.labels = vec!["also-inbox".into(), "STARRED".into()];
        assert_eq!(store.upsert_gmail_message("first", &msg)?, local);
        assert_eq!(store.folder(inbox)?.unwrap().total_count, 0);
        assert_eq!(store.folder(other)?.unwrap().unread_count, 0);
        assert!(store.message(local)?.unwrap().is_starred);
        let attachment = store.save_attachment(&Attachment {
            message_id: local,
            filename: "a.pdf".into(),
            ..Default::default()
        })?;
        store.delete_account("first")?;
        assert!(store.folder(other)?.is_none());
        assert!(store.message(local)?.is_none());
        assert!(store.attachment(attachment)?.is_none());
        assert!(store.folder(isolated)?.is_some());
        Ok(())
    }

    #[test]
    fn uid_validity_reset_reconciles_old_uids_and_keeps_unresolved_moves() -> StoreResult<()> {
        let store = MailStore::open_in_memory()?;
        store.insert_account(&account("a", "imap"))?;
        let folder = store.upsert_folder("a", &remote("INBOX", Some(FolderRole::Inbox)))?;
        let cursor = ImapCursor {
            uid_validity: Some(1),
            uid_next: Some(5),
            highest_modseq: None,
        };
        store.update_imap_cursor(folder, cursor)?;
        let first = MessageMetadata {
            rfc_message_id: Some("original@example.test".into()),
            ..Default::default()
        };
        let replaced = store.upsert_imap_message(folder, 1, &first)?;
        let removed = store.upsert_imap_message(folder, 2, &MessageMetadata::default())?;
        let awaiting = store.upsert_imap_message(
            folder,
            3,
            &MessageMetadata {
                rfc_message_id: Some("waiting@example.test".into()),
                ..Default::default()
            },
        )?;
        store.write(|db| {
            db.execute(
                "UPDATE message_folders SET uid=NULL WHERE message_id=?1",
                [awaiting],
            )?;
            Ok(())
        })?;
        store.set_needs_relocate(awaiting, true)?;
        let cached = store.folder(folder)?.unwrap();
        let delta = ImapDelta {
            cursor: ImapCursor {
                uid_validity: Some(2),
                uid_next: Some(10),
                highest_modseq: Some(54),
            },
            reset: true,
            complete_membership: true,
            recent_uids: Some(vec![9]),
            messages: vec![(9, first)],
            ..Default::default()
        };
        assert!(store.apply_imap_delta(&cached, &delta)?.is_empty());
        assert_eq!(store.message_detail(replaced)?.unwrap().1[0].uid, Some(9));
        assert!(store.message(removed)?.is_none());
        assert!(store.message(awaiting)?.unwrap().needs_relocate);
        assert_eq!(store.folder(folder)?.unwrap().highest_modseq, Some(54));
        let delta = ImapDelta {
            cursor: delta.cursor,
            complete_membership: true,
            recent_uids: Some(vec![]),
            ..Default::default()
        };
        store.apply_imap_delta(&store.folder(folder)?.unwrap(), &delta)?;
        assert!(store.message(replaced)?.is_none());
        assert!(store.message(awaiting)?.is_some());
        Ok(())
    }

    #[test]
    fn repositories_round_trip_and_cascade() -> StoreResult<()> {
        let store = MailStore::open_in_memory()?;
        let proxy = ProxyRecord {
            id: "p".into(),
            name: "Gateway".into(),
            kind: "socks5".into(),
            keychain_ref: Some("proxy:p".into()),
            ..Default::default()
        };
        store.upsert_proxy(&proxy)?;
        let mut account = account("a", "imap");
        account.proxy_id = Some(proxy.id.clone());
        store.insert_account(&account)?;
        store.delete_proxy(&proxy.id)?;
        assert!(store.account("a")?.unwrap().proxy_id.is_none());
        let draft = store.save_draft(&Draft {
            account_id: "a".into(),
            subject: "draft".into(),
            ..Default::default()
        })?;
        let queued = store.save_outbox_item(&OutboxItem {
            draft_id: Some(draft),
            account_id: "a".into(),
            mime_path: "body.eml".into(),
            ..Default::default()
        })?;
        assert_eq!(store.drafts("a")?[0].subject, "draft");
        store.delete_draft(draft)?;
        assert_eq!(store.outbox_item(queued)?.unwrap().draft_id, None);
        let contact = Contact {
            email: "friend@example.test".into(),
            display_name: "Friend".into(),
            ..Default::default()
        };
        store.upsert_contact(&contact)?;
        assert_eq!(store.contact(&contact.email)?, Some(contact));
        store.set_setting("poll-seconds", &45_u32)?;
        assert_eq!(store.setting::<u32>("poll-seconds")?, Some(45));
        store.delete_setting("poll-seconds")?;
        assert_eq!(store.setting::<u32>("poll-seconds")?, None);
        Ok(())
    }
}
