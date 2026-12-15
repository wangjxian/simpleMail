use std::{
    fmt,
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use futures_util::{StreamExt, stream};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use tokio::sync::{Semaphore, watch};

use crate::{
    provider::{
        EventSink, FolderRole, FolderSnapshot, GMAIL_ARCHIVE, MAX_GMAIL_RETRY_AFTER, MailEvent,
        MailProvider, MessageMetadata, MoveOutcome, ProviderError, ProviderResult, RemoteLocation,
        RemoteMessageState, ToastLevel, backoff, cancelled, gmail_in_archive, gmail_move_source,
        imap_personal_folder_name,
    },
    store::{
        CachedFolder, CachedMessage, MailStore, StoreResult, folder_by_id, folder_by_remote,
        folder_by_role, locations, merge_imap_uid, message_by_id, now, one, recount_account,
        replace_state, rows, uid_in_epoch, upsert_folder,
    },
};

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "type")]
pub enum Operation {
    MarkRead,
    MarkUnread,
    Star,
    Unstar,
    Move { to_folder_id: i64 },
    Archive { to_folder_id: Option<i64> },
    Trash { to_folder_id: Option<i64> },
    Snooze { wake_at: i64, return_folder_id: i64 },
    Unsnooze { return_folder_id: i64 },
}

impl Operation {
    fn changes_folder(self) -> bool {
        matches!(
            self,
            Self::Move { .. } | Self::Trash { .. } | Self::Archive { .. }
        )
    }

    fn name(self) -> &'static str {
        match self {
            Self::MarkRead => "mark_read",
            Self::MarkUnread => "mark_unread",
            Self::Star => "star",
            Self::Unstar => "unstar",
            Self::Move { .. } => "move",
            Self::Archive { .. } => "archive",
            Self::Trash { .. } => "trash",
            Self::Snooze { .. } => "snooze",
            Self::Unsnooze { .. } => "unsnooze",
        }
    }

    fn flag(self) -> Option<(bool, bool)> {
        match self {
            Self::MarkRead => Some((true, true)),
            Self::MarkUnread => Some((true, false)),
            Self::Star => Some((false, true)),
            Self::Unstar => Some((false, false)),
            _ => None,
        }
    }

    fn target(self) -> Option<i64> {
        match self {
            Self::Move { to_folder_id } => Some(to_folder_id),
            Self::Archive { to_folder_id } | Self::Trash { to_folder_id } => to_folder_id,
            _ => None,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum ArchiveError {
    FolderMissing { account_id: String },
    Disabled { account_id: String },
}

impl fmt::Display for ArchiveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FolderMissing { account_id } => write!(
                f,
                "Create Archive or disable archiving for account {account_id}"
            ),
            Self::Disabled { account_id } => {
                write!(f, "Archiving is disabled for account {account_id}")
            }
        }
    }
}

impl std::error::Error for ArchiveError {}

fn archive_operation(db: &Connection, account: &str) -> StoreResult<Operation> {
    let (transport, mode): (String, String) = db.query_row(
        "SELECT transport,archive_mode FROM accounts WHERE id=?1",
        [account],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if mode == "disabled" {
        return Err(ArchiveError::Disabled {
            account_id: account.into(),
        }
        .into());
    }
    if transport == "gmail_api" {
        return Ok(Operation::Archive { to_folder_id: None });
    }
    let archive = folder_by_role(db, account, FolderRole::Archive)?.ok_or_else(|| {
        ArchiveError::FolderMissing {
            account_id: account.into(),
        }
    })?;
    Ok(Operation::Archive {
        to_folder_id: Some(archive.id),
    })
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct Payload {
    #[serde(flatten)]
    operation: Operation,
    // The head stores confirmed server state while message_folders shows the optimistic result.
    #[serde(skip_serializing_if = "Option::is_none")]
    remote: Option<RemoteMessageState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    completion: Option<Completion>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    wake_unread: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Completion {
    Refresh { warning: Option<String> },
    Local,
}

#[derive(Clone, Debug)]
pub struct PendingOp {
    pub id: i64,
    pub message_id: i64,
    pub operation: Operation,
    pub state: String,
    pub retry_count: u32,
    pub next_retry_at: Option<i64>,
    pub last_error: Option<String>,
}

struct Entry {
    op: PendingOp,
    payload: Payload,
}

impl Entry {
    fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        let json: String = r.get("payload_json")?;
        let payload: Payload = serde_json::from_str(&json).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
        })?;
        Ok(Self {
            op: PendingOp {
                id: r.get("id")?,
                message_id: r.get("message_id")?,
                operation: payload.operation,
                state: r.get("state")?,
                retry_count: r.get("retry_count")?,
                next_retry_at: r.get("next_retry_at")?,
                last_error: r.get("last_error")?,
            },
            payload,
        })
    }
}

fn entries(db: &Connection, message: i64) -> StoreResult<Vec<Entry>> {
    rows(
        db,
        "SELECT * FROM pending_ops WHERE message_id=?1 ORDER BY id",
        [message],
        Entry::row,
    )
}

fn save_payload(db: &Connection, id: i64, payload: &Payload) -> StoreResult<()> {
    db.execute(
        "UPDATE pending_ops SET payload_json=?2 WHERE id=?1",
        params![id, serde_json::to_string(payload)?],
    )?;
    Ok(())
}

fn put_location(
    state: &mut RemoteMessageState,
    folder: &str,
    validity: Option<u32>,
    uid: Option<u32>,
) {
    if !state.locations.iter().any(|loc| loc.folder == folder) {
        state.locations.push(RemoteLocation {
            folder: folder.into(),
            uid_validity: validity,
            uid,
        });
    }
}

fn set_label(state: &mut RemoteMessageState, label: &str, add: bool) {
    if add {
        put_location(state, label, None, None);
    } else {
        state.locations.retain(|loc| loc.folder != label);
    }
}

fn predict(
    state: &mut RemoteMessageState,
    gmail: bool,
    op: Operation,
    folder: Option<&CachedFolder>,
    snoozed: Option<&CachedFolder>,
    wake_unread: bool,
    outcome: MoveOutcome,
) {
    if let Some((read_flag, value)) = op.flag() {
        if read_flag {
            state.is_read = value;
            if gmail {
                set_label(state, "UNREAD", !value);
            }
        } else {
            state.is_starred = value;
            if gmail {
                set_label(state, "STARRED", value);
            }
        }
        return;
    }
    if matches!(op, Operation::Unsnooze { .. }) && wake_unread {
        state.is_read = false;
        if gmail {
            set_label(state, "UNREAD", true);
        }
    }
    if gmail {
        let was_snoozed = op.changes_folder()
            && snoozed.is_some_and(|folder| {
                state
                    .locations
                    .iter()
                    .any(|loc| loc.folder == folder.remote_name)
            });
        if let Some(folder) = snoozed.filter(|_| was_snoozed) {
            set_label(state, &folder.remote_name, false);
        }
        match op {
            Operation::Archive { .. } => set_label(state, "INBOX", false),
            Operation::Trash { .. } => {
                state
                    .locations
                    .retain(|loc| !matches!(loc.folder.as_str(), "INBOX" | "SPAM"));
                set_label(state, "TRASH", true);
            }
            Operation::Move { .. } => {
                if let Some(folder) = folder {
                    if folder.remote_name == "TRASH" {
                        state
                            .locations
                            .retain(|loc| !matches!(loc.folder.as_str(), "INBOX" | "SPAM"));
                        set_label(state, "TRASH", true);
                    } else if folder.remote_name != GMAIL_ARCHIVE {
                        if let Some(source) = gmail_move_source(
                            state.locations.iter().map(|loc| loc.folder.as_str()),
                            &folder.remote_name,
                        )
                        .filter(|source| {
                            !was_snoozed || (folder.remote_name == "INBOX" && *source == "TRASH")
                        })
                        .map(str::to_owned)
                        {
                            set_label(state, &source, false);
                        }
                        set_label(state, &folder.remote_name, true);
                    } else {
                        set_label(state, "INBOX", false);
                    }
                }
            }
            Operation::Snooze { .. } => {
                set_label(state, "INBOX", false);
                if let Some(folder) = snoozed {
                    set_label(state, &folder.remote_name, true);
                }
            }
            Operation::Unsnooze { .. } => {
                if let Some(folder) = snoozed {
                    set_label(state, &folder.remote_name, false);
                }
                set_label(state, "INBOX", true);
            }
            _ => {}
        }
        let archive = !matches!(op, Operation::Snooze { .. })
            && gmail_in_archive(state.locations.iter().map(|loc| &loc.folder));
        set_label(state, GMAIL_ARCHIVE, archive);
    } else if let Some(folder) = folder
        && !state
            .locations
            .iter()
            .any(|loc| loc.folder == folder.remote_name)
    {
        state.locations.clear();
        put_location(
            state,
            &folder.remote_name,
            outcome.uid_validity.or(folder.uid_validity),
            if outcome.needs_relocate {
                None
            } else {
                outcome.new_uid
            },
        );
    } else if folder.is_none() && matches!(op, Operation::Snooze { .. }) {
        state.locations.clear();
    }
}

pub(crate) fn inbox_target(
    db: &Connection,
    account: &str,
    preferred: Option<i64>,
) -> StoreResult<Option<CachedFolder>> {
    if let Some(id) = preferred
        && let Some(folder) = folder_by_id(db, id)?.filter(|f| f.account_id == account)
    {
        return Ok(Some(folder));
    }
    folder_by_role(db, account, FolderRole::Inbox)
}

struct Destinations {
    target: Option<CachedFolder>,
    snoozed: Option<CachedFolder>,
}

impl Destinations {
    fn resolve(
        db: &Connection,
        account: &str,
        op: Operation,
        snooze_target: Option<i64>,
    ) -> StoreResult<Self> {
        let snoozed = if let Some(id) = snooze_target {
            folder_by_id(db, id)?
        } else if op.changes_folder()
            || matches!(op, Operation::Snooze { .. } | Operation::Unsnooze { .. })
        {
            folder_by_role(db, account, FolderRole::Snoozed)?
        } else {
            None
        };
        let target = match op {
            Operation::Snooze { .. } => snoozed.clone(),
            Operation::Unsnooze { return_folder_id } => {
                inbox_target(db, account, Some(return_folder_id))?
            }
            _ => op
                .target()
                .map(|id| folder_by_id(db, id))
                .transpose()?
                .flatten(),
        };
        Ok(Self { target, snoozed })
    }
}

fn project(
    db: &Connection,
    message: &CachedMessage,
    mut remote: RemoteMessageState,
) -> StoreResult<()> {
    let mut needs_relocate = false;
    for loc in &remote.locations {
        if let Some(folder) = folder_by_remote(db, &message.account_id, &loc.folder)?
            && let Some(uid) = uid_in_epoch(loc, &folder)
        {
            merge_imap_uid(db, message.id, folder.id, uid)?;
        } else {
            needs_relocate |= message.gmail_id.is_none();
        }
    }
    for entry in entries(db, message.id)? {
        if matches!(
            entry.payload.completion,
            Some(Completion::Local) | Some(Completion::Refresh { warning: Some(_) })
        ) {
            continue;
        }
        let destination = Destinations::resolve(db, &message.account_id, entry.op.operation, None)?;
        predict(
            &mut remote,
            message.gmail_id.is_some(),
            entry.op.operation,
            destination.target.as_ref(),
            destination.snoozed.as_ref(),
            entry.payload.wake_unread,
            MoveOutcome::default(),
        );
    }
    replace_state(db, message, &remote)?;
    db.execute(
        "UPDATE messages SET needs_relocate=?2 WHERE id=?1",
        params![message.id, needs_relocate],
    )?;
    Ok(())
}

pub(crate) fn record_synced_state(
    db: &Connection,
    id: i64,
    folder: &CachedFolder,
    uid: u32,
    data: &MessageMetadata,
) -> StoreResult<()> {
    if let Some(mut head) = entries(db, id)?.into_iter().next()
        && let Some(remote) = &mut head.payload.remote
        && let Some(location) = remote
            .locations
            .iter_mut()
            .find(|loc| loc.folder == folder.remote_name && loc.uid.is_none())
    {
        location.uid = Some(uid);
        location.uid_validity = folder.uid_validity;
        remote.is_read = data.is_read;
        remote.is_starred = data.is_starred;
        let msg = message_by_id(db, id)?.ok_or("missing message")?;
        let state = remote.clone();
        save_payload(db, head.op.id, &head.payload)?;
        project(db, &msg, state)?;
        recount_account(db, &msg.account_id)?;
    }
    Ok(())
}

pub struct PendingSync {
    pub account_id: String,
    pub count: u64,
    pub error: Option<String>,
}

impl MailStore {
    pub fn pending_sync(&self) -> StoreResult<Vec<PendingSync>> {
        rows(
            &*self.read_db()?,
            "SELECT account_id, COUNT(*), MAX(last_error) FROM pending_ops GROUP BY account_id",
            [],
            |r| {
                Ok(PendingSync {
                    account_id: r.get(0)?,
                    count: r.get(1)?,
                    error: r.get(2)?,
                })
            },
        )
    }

    pub fn pending_ops(&self, account: &str) -> StoreResult<Vec<PendingOp>> {
        let db = self.read_db()?;
        Ok(rows(
            &db,
            "SELECT * FROM pending_ops WHERE account_id=?1 ORDER BY id",
            [account],
            Entry::row,
        )?
        .into_iter()
        .map(|e| e.op)
        .collect())
    }

    /// Recover claims from a stopped engine. No queue processor may be running.
    pub fn recover_inflight_ops(&self) -> StoreResult<usize> {
        Ok(self.write_db()?.execute(
            "UPDATE pending_ops SET state='queued' WHERE state='running'",
            [],
        )?)
    }

    pub fn archive_operation(&self, account: &str) -> StoreResult<Operation> {
        archive_operation(&*self.read_db()?, account)
    }
}

pub(crate) fn enqueue_operation(
    db: &Connection,
    message: &CachedMessage,
    op: Operation,
    wake_unread: bool,
) -> StoreResult<()> {
    let id = message.id;
    let account = message.account_id.as_str();
    let op = if matches!(op, Operation::Archive { .. }) {
        archive_operation(db, account)?
    } else {
        op
    };
    if let Some(id) = op.target() {
        folder_by_id(db, id)?
            .filter(|f| f.account_id == account)
            .ok_or("target folder belongs to a different account or was removed")?;
    } else if message.gmail_id.is_none()
        && matches!(op, Operation::Archive { .. } | Operation::Trash { .. })
    {
        return Err("an IMAP move requires a target folder".into());
    }
    let existing = entries(db, message.id)?;
    let remote = match existing.first() {
        Some(first) => first
            .payload
            .remote
            .clone()
            .ok_or("missing confirmed queue location")?,
        None => RemoteMessageState {
            is_read: message.is_read,
            is_starred: message.is_starred,
            locations: locations(db, id)?,
        },
    };
    if op.changes_folder()
        && db.execute("DELETE FROM snoozes WHERE message_id=?1", [id])? != 0
        && let Some(snooze) = existing
            .iter()
            .rev()
            .find(|e| matches!(e.op.operation, Operation::Snooze { .. }))
        && snooze.op.state == "queued"
        && snooze.op.retry_count == 0
        && snooze.payload.completion.is_none()
    {
        db.execute("DELETE FROM pending_ops WHERE id=?1", [snooze.op.id])?;
    }
    let mut insert = true;
    if let Some((read_flag, value)) = op.flag()
        && let Some(previous) = existing.iter().rev().find(|e| {
            e.op.operation
                .flag()
                .is_some_and(|(read, _)| read == read_flag)
        })
        && previous.op.state == "queued"
        && previous.op.retry_count == 0
        && previous.payload.completion.is_none()
        && !existing
            .iter()
            .any(|entry| entry.op.id > previous.op.id && entry.payload.wake_unread)
    {
        insert = false;
        if previous.op.operation.flag() != Some((read_flag, value)) {
            db.execute("DELETE FROM pending_ops WHERE id=?1", [previous.op.id])?;
            // Cancellation returns to confirmed state unless an earlier intent is still outstanding.
            let effective = entries(db, id)?
                .into_iter()
                .rev()
                .find_map(|e| {
                    if read_flag && e.payload.wake_unread {
                        Some(false)
                    } else {
                        e.op.operation
                            .flag()
                            .filter(|(read, _)| *read == read_flag)
                            .map(|(_, value)| value)
                    }
                })
                .unwrap_or(if read_flag {
                    remote.is_read
                } else {
                    remote.is_starred
                });
            insert = effective != value;
        }
    }
    if insert {
        let payload = Payload {
            operation: op,
            remote: None,
            completion: None,
            wake_unread,
        };
        db.execute(
            "INSERT INTO pending_ops(account_id,message_id,op_type,payload_json,created_at)
                    VALUES (?1,?2,?3,?4,?5)",
            params![
                account,
                id,
                op.name(),
                serde_json::to_string(&payload)?,
                now()
            ],
        )?;
    }
    if let Some(mut head) = entries(db, id)?.into_iter().next()
        && head.payload.remote.is_none()
    {
        head.payload.remote = Some(remote.clone());
        save_payload(db, head.op.id, &head.payload)?;
    }
    project(db, message, remote)?;
    Ok(())
}

// Dropping a drain future must release each SQLite claim along with its connection permit.
struct RunningClaim<'a> {
    store: &'a MailStore,
    id: Option<i64>,
}

impl Drop for RunningClaim<'_> {
    fn drop(&mut self) {
        if let Some(id) = self.id
            && let Err(error) = self.store.write_db().and_then(|db| {
                Ok(db.execute(
                    "UPDATE pending_ops SET state='queued',retry_count=MAX(retry_count,1)
                     WHERE id=?1 AND state='running'",
                    [id],
                )?)
            })
        {
            eprintln!("Could not release queue claim {id}: {error}");
        }
    }
}

pub struct QueueProcessor {
    store: Arc<MailStore>,
    provider: Arc<dyn MailProvider>,
    events: Arc<dyn EventSink>,
    account_id: String,
    limit: usize,
    semaphore: Semaphore,
}

impl QueueProcessor {
    pub fn new(
        store: Arc<MailStore>,
        provider: Arc<dyn MailProvider>,
        events: Arc<dyn EventSink>,
        account_id: String,
    ) -> StoreResult<Self> {
        let limit = store
            .account(&account_id)?
            .ok_or("missing queue account")?
            .connection_limit();
        Ok(Self {
            store,
            provider,
            events,
            account_id,
            limit,
            semaphore: Semaphore::new(limit),
        })
    }

    pub fn enqueue_op(&self, message_id: i64, op: Operation) -> StoreResult<()> {
        self.enqueue_ops(&[(message_id, op)])
    }

    pub fn enqueue_ops(&self, operations: &[(i64, Operation)]) -> StoreResult<()> {
        if operations.is_empty() {
            return Ok(());
        }
        let runtime = self.store.runtime(&self.account_id);
        let _guard = runtime
            .emptying
            .try_read()
            .map_err(|_| "正在清空此账户的文件夹，请稍后重试")?;
        self.store.write(|db| {
            for &(id, op) in operations {
                if matches!(op, Operation::Snooze { .. } | Operation::Unsnooze { .. }) {
                    return Err(
                        "use the snooze or unsnooze command to change the wake schedule".into(),
                    );
                }
                let message = message_by_id(db, id)?
                    .filter(|m| m.account_id == self.account_id)
                    .ok_or("unknown message for account")?;
                enqueue_operation(db, &message, op, false)?;
            }
            recount_account(db, &self.account_id)
        })?;
        self.queue_changed()
    }

    pub async fn create_archive_and_archive(&self, message_ids: &[i64]) -> StoreResult<()> {
        let account = self
            .store
            .account(&self.account_id)?
            .ok_or("missing queue account")?;
        if account.transport == "gmail_api" {
            return Err("Gmail already supports archiving".into());
        }
        let runtime = self.store.runtime(&self.account_id);
        let _gate = runtime.gate.write().await;
        for &id in message_ids {
            self.store
                .message(id)?
                .filter(|m| m.account_id == self.account_id)
                .ok_or("unknown message for account")?;
        }
        let folders = self.provider.list_folders().await?;
        let mut archive = match folders.iter().find(|f| f.role == Some(FolderRole::Archive)) {
            Some(folder) => folder.clone(),
            None => {
                let (name, _) = imap_personal_folder_name(&folders, "Archive");
                self.provider.create_folder(&name).await?
            }
        };
        archive.role = Some(FolderRole::Archive);
        self.store.write(|db| {
            let archive_id = upsert_folder(db, &self.account_id, &archive)?;
            db.execute(
                "UPDATE folders SET role=NULL WHERE account_id=?1 AND role='archive' AND id<>?2",
                params![self.account_id, archive_id],
            )?;
            db.execute(
                "UPDATE accounts SET archive_mode='folder',updated_at=?2 WHERE id=?1",
                params![self.account_id, now()],
            )?;
            for &id in message_ids {
                let message = message_by_id(db, id)?
                    .filter(|m| m.account_id == self.account_id)
                    .ok_or("unknown message for account")?;
                enqueue_operation(
                    db,
                    &message,
                    Operation::Archive {
                        to_folder_id: Some(archive_id),
                    },
                    false,
                )?;
            }
            recount_account(db, &self.account_id)
        })?;
        self.events.emit(MailEvent::AccountsUpdated);
        self.events.emit(MailEvent::FoldersUpdated {
            account_id: self.account_id.clone(),
        });
        self.queue_changed()
    }

    pub async fn disable_archive(&self) -> StoreResult<()> {
        self.set_archive_mode("disabled").await
    }

    pub async fn set_archive_mode(&self, mode: &str) -> StoreResult<()> {
        if !matches!(mode, "auto" | "disabled") {
            return Err("Archive mode must be auto or disabled".into());
        }
        let runtime = self.store.runtime(&self.account_id);
        let _gate = runtime.gate.write().await;
        let changed = self.store.write_db()?.execute(
            "UPDATE accounts SET archive_mode=?2,updated_at=?3 WHERE id=?1",
            params![self.account_id, mode, now()],
        )?;
        if changed == 0 {
            return Err("Account no longer exists".into());
        }
        self.events.emit(MailEvent::AccountsUpdated);
        self.events.emit(MailEvent::FoldersUpdated {
            account_id: self.account_id.clone(),
        });
        self.queue_changed()
    }

    pub fn snooze_message(&self, message_id: i64, wake_at: i64) -> StoreResult<()> {
        self.require_message(message_id)?;
        self.store.snooze_message(message_id, wake_at)?;
        self.changed()
    }

    pub fn unsnooze_message(&self, message_id: i64, mark_unread: bool) -> StoreResult<()> {
        self.require_message(message_id)?;
        self.store.unsnooze_message(message_id, mark_unread)?;
        self.changed()
    }

    fn require_message(&self, message_id: i64) -> StoreResult<()> {
        self.store
            .message(message_id)?
            .filter(|m| m.account_id == self.account_id)
            .ok_or("unknown message for account")?;
        Ok(())
    }

    fn queue_changed(&self) -> StoreResult<()> {
        self.store
            .runtime(&self.account_id)
            .queue_wakeup
            .notify_one();
        self.changed()?;
        Ok(())
    }

    pub fn on_network_online(&self) -> StoreResult<()> {
        self.store.on_network_online(&self.account_id)
    }

    pub fn retry_pending(&self) -> StoreResult<()> {
        let runtime = self.store.runtime(&self.account_id);
        if runtime.queue_auth_paused.load(Ordering::Acquire) {
            return Err("请先重新授权此账户".into());
        }
        // A manual retry must still respect the provider's Retry-After window.
        let changed = self.store.write_db()?.execute(
            "UPDATE pending_ops SET next_retry_at=NULL WHERE account_id=?1 AND state='queued'
             AND next_retry_at IS NOT NULL AND last_error NOT LIKE 'Gmail request rate limit exceeded%'",
            [&self.account_id],
        )?;
        if changed == 0 {
            return Err("操作正在处理或服务器限流中，请稍后重试".into());
        }
        runtime.queue_wakeup.notify_one();
        Ok(())
    }

    pub fn on_auth_restored(&self) -> StoreResult<()> {
        self.store
            .runtime(&self.account_id)
            .queue_auth_paused
            .store(false, Ordering::Release);
        self.on_network_online()
    }

    fn changed(&self) -> StoreResult<()> {
        self.events.emit(MailEvent::MessagesUpdated {
            account_id: self.account_id.clone(),
            folder_ids: self
                .store
                .folders(&self.account_id)?
                .into_iter()
                .map(|f| f.id)
                .collect(),
        });
        Ok(())
    }

    pub async fn run(&self, mut cancel: watch::Receiver<bool>) -> StoreResult<()> {
        let runtime = self.store.runtime(&self.account_id);
        let mut network = runtime.network.subscribe();
        while !*cancel.borrow() {
            tokio::select! {
                _ = cancelled(&mut cancel) => return Ok(()),
                result = self.drain() => result?,
            }
            let retry = {
                let db = self.store.read_db()?;
                db.query_row("SELECT MIN(COALESCE(p.next_retry_at,0)) FROM pending_ops p
                      JOIN accounts a ON a.id=p.account_id WHERE p.account_id=?1 AND NOT a.sync_paused
                      AND p.state='queued' AND NOT EXISTS (
                          SELECT 1 FROM pending_ops earlier WHERE earlier.message_id=p.message_id AND earlier.id<p.id
                      )", [&self.account_id], |r| r.get::<_,Option<i64>>(0))?
            };
            let retry = retry.filter(|_| !runtime.queue_auth_paused.load(Ordering::Acquire));
            let wait = retry.map_or(Duration::from_secs(60), |at| {
                Duration::from_secs(at.saturating_sub(now()).max(1) as u64)
            });
            tokio::select! {
                _ = cancelled(&mut cancel) => break,
                _ = runtime.queue_wakeup.notified() => {},
                _ = network.changed() => {},
                _ = tokio::time::sleep(wait) => {},
            }
        }
        Ok(())
    }

    pub async fn drain(&self) -> StoreResult<()> {
        let results = stream::iter(0..self.limit)
            .map(|_| async {
                let _permit = self.semaphore.acquire().await?;
                let runtime = self.store.runtime(&self.account_id);
                loop {
                    let _read = runtime.gate.read().await;
                    let Some(entry) = self.claim()? else {
                        break;
                    };
                    let mut claim = RunningClaim {
                        store: &self.store,
                        id: Some(entry.op.id),
                    };
                    if let Err(error) = self.replay(&entry).await {
                        self.retry(&entry.op, &ProviderError::Other(error.to_string()))?;
                    }
                    claim.id = None;
                }
                Ok::<_, Box<dyn std::error::Error + Send + Sync>>(())
            })
            .buffer_unordered(self.limit)
            .collect::<Vec<_>>()
            .await;
        results.into_iter().collect::<StoreResult<()>>()
    }

    fn claim(&self) -> StoreResult<Option<Entry>> {
        if self
            .store
            .runtime(&self.account_id)
            .queue_auth_paused
            .load(Ordering::Acquire)
        {
            return Ok(None);
        }
        self.store.write(|db| {
            let entry = one(db, "SELECT p.* FROM pending_ops p JOIN accounts a ON a.id=p.account_id
                WHERE p.account_id=?1 AND NOT a.sync_paused AND p.state='queued'
                AND (p.next_retry_at IS NULL OR p.next_retry_at<=?2)
                AND (SELECT COUNT(*) FROM pending_ops WHERE account_id=?1 AND state='running')<?3
                AND NOT EXISTS(SELECT 1 FROM pending_ops earlier WHERE earlier.message_id=p.message_id AND earlier.id<p.id)
                ORDER BY p.id LIMIT 1", params![self.account_id,now(),self.limit], Entry::row)?;
            if let Some(entry) = &entry {
                db.execute("UPDATE pending_ops SET state='running' WHERE id=?1", [entry.op.id])?;
            }
            Ok(entry)
        })
    }

    async fn replay(&self, entry: &Entry) -> StoreResult<()> {
        let Some(message) = self.store.message(entry.op.message_id)? else {
            return Ok(());
        };
        let mut payload = entry.payload.clone();
        let remote = payload
            .remote
            .as_mut()
            .ok_or("missing confirmed queue state")?;
        if payload.completion.is_none() {
            payload.completion = Some(
                match self
                    .execute(&message, remote, &entry.op, payload.wake_unread)
                    .await
                {
                    Ok((op, destinations, outcome)) if message.gmail_id.is_none() => {
                        predict(
                            remote,
                            false,
                            op,
                            destinations.target.as_ref(),
                            destinations.snoozed.as_ref(),
                            payload.wake_unread,
                            outcome,
                        );
                        Completion::Local
                    }
                    Ok(_) => Completion::Refresh { warning: None },
                    Err(
                        ProviderError::Permanent(error) | ProviderError::MailboxUnavailable(error),
                    ) => Completion::Refresh {
                        warning: Some(error),
                    },
                    Err(error) => return self.retry(&entry.op, &error),
                },
            );
            // Record the outcome before reconciliation so a failed refresh or local commit cannot replay the mutation.
            let db = self.store.write_db()?;
            save_payload(&db, entry.op.id, &payload)?;
        }
        match payload.completion {
            Some(Completion::Local) => self.finish(entry, &message, payload.remote, false)?,
            Some(Completion::Refresh { warning }) => {
                let loc =
                    message.location(payload.remote.ok_or("missing refresh location")?.locations);
                let state = match self.provider.fetch_message_state(&loc).await {
                    // A different mailbox may contain a sent copy with the same Message-ID.
                    Ok(Some(state))
                        if loc.gmail_id.is_none()
                            && matches!(loc.locations.as_slice(), [old] if old.uid.is_none()
                            && !state.locations.iter().any(|new| old.folder == new.folder)) =>
                    {
                        None
                    }
                    Ok(state) => state,
                    // Keep separately synced copies intact when a stale message cannot be identified.
                    Err(ProviderError::AmbiguousMessage(_)) if warning.is_some() => None,
                    Err(error) => return self.retry(&entry.op, &error),
                };
                self.finish(entry, &message, state, warning.is_some())?;
                if let Some(message) = warning {
                    self.events.emit(MailEvent::Toast {
                        level: ToastLevel::Warning,
                        message,
                    });
                }
            }
            None => unreachable!(),
        }
        self.changed()
    }

    async fn execute(
        &self,
        message: &CachedMessage,
        remote: &mut RemoteMessageState,
        pending: &PendingOp,
        wake_unread: bool,
    ) -> ProviderResult<(Operation, Destinations, MoveOutcome)> {
        let mut op = pending.operation;
        let store_error =
            |e: Box<dyn std::error::Error + Send + Sync>| ProviderError::Other(e.to_string());
        if matches!(op, Operation::Archive { .. }) {
            op = self
                .store
                .archive_operation(&self.account_id)
                .map_err(|error| {
                    if error.is::<ArchiveError>() {
                        ProviderError::Permanent(error.to_string())
                    } else {
                        store_error(error)
                    }
                })?;
        }
        let snooze_target = if matches!(op, Operation::Snooze { .. }) {
            let folder = self.provider.ensure_snoozed_folder().await?;
            Some(
                self.store
                    .upsert_folder(&self.account_id, &folder)
                    .map_err(store_error)?,
            )
        } else {
            None
        };
        let destinations = {
            let db = self.store.read_db().map_err(store_error)?;
            Destinations::resolve(&db, &self.account_id, op, snooze_target).map_err(store_error)?
        };
        let name = destinations.target.as_ref().map(|f| f.remote_name.as_str());
        if op.target().is_some() && name.is_none() {
            return Err(ProviderError::Permanent("target folder was removed".into()));
        }
        if let Operation::Unsnooze { .. } = op
            && name.is_none()
        {
            return Err(ProviderError::Transient("Inbox is unavailable".into()));
        }
        if message.gmail_id.is_none() {
            for location in remote.locations.iter_mut().filter(|loc| loc.uid.is_none()) {
                let rfc = message.rfc_message_id.as_deref().ok_or_else(|| {
                    ProviderError::Permanent("message has no Message-ID for relocation".into())
                })?;
                let uid = self
                    .provider
                    .relocate_message(&location.folder, rfc)
                    .await?
                    .ok_or_else(|| {
                        const MISSING: &str = "moved message is not visible yet";
                        // Allow indexing lag, then use the normal full refresh before retiring stale work.
                        if pending.retry_count >= 8
                            && pending.last_error.as_deref() == Some(MISSING)
                        {
                            ProviderError::Permanent(
                                "无法唯一定位已移动的邮件，已重新核对服务器状态".into(),
                            )
                        } else {
                            ProviderError::Transient(MISSING.into())
                        }
                    })?;
                location.uid = Some(uid);
            }
        }
        let loc = message.location(remote.locations.clone());
        if let Some((read_flag, value)) = op.flag() {
            if read_flag {
                self.provider.set_read(&loc, value).await?;
            } else {
                self.provider.set_starred(&loc, value).await?;
            }
            return Ok((op, destinations, MoveOutcome::default()));
        }
        if message.gmail_id.is_some()
            && op.changes_folder()
            && let Some(snoozed) = destinations
                .snoozed
                .as_ref()
                .filter(|folder| loc.locations.iter().any(|l| l.folder == folder.remote_name))
        {
            let target = match op {
                Operation::Archive { .. } => GMAIL_ARCHIVE,
                Operation::Trash { .. } => "TRASH",
                _ => name.expect("target checked"),
            };
            let outcome = self
                .provider
                .move_snoozed_message(&loc, &snoozed.remote_name, target)
                .await?;
            return Ok((op, destinations, outcome));
        }
        if message.gmail_id.is_none()
            && name.is_some_and(|name| loc.locations.iter().any(|l| l.folder == name))
            && !matches!(op, Operation::Unsnooze { .. })
        {
            return Ok((op, destinations, MoveOutcome::default()));
        }
        let outcome = match op {
            Operation::Move { .. } => {
                self.provider
                    .move_message(&loc, name.expect("target checked"))
                    .await
            }
            Operation::Archive { .. } => self.provider.archive_message(&loc, name).await,
            Operation::Trash { .. } => self.provider.trash_message(&loc, name).await,
            Operation::Snooze { .. } => {
                let name = name.ok_or_else(|| {
                    ProviderError::Transient("Snoozed folder is unavailable".into())
                })?;
                self.provider.snooze_message(&loc, name).await
            }
            Operation::Unsnooze { .. } => {
                self.provider
                    .unsnooze_message(
                        &loc,
                        name.expect("inbox checked"),
                        destinations
                            .snoozed
                            .as_ref()
                            .map(|f| f.remote_name.as_str()),
                        wake_unread,
                    )
                    .await
            }
            _ => unreachable!(),
        }?;
        Ok((op, destinations, outcome))
    }

    fn finish(
        &self,
        entry: &Entry,
        message: &CachedMessage,
        remote: Option<RemoteMessageState>,
        failed: bool,
    ) -> StoreResult<()> {
        self.store.write(|db| {
            if db.execute("DELETE FROM pending_ops WHERE id=?1", [entry.op.id])? == 0 {
                return Ok(());
            }
            if failed && matches!(entry.op.operation, Operation::Snooze { .. }) {
                db.execute("DELETE FROM snoozes WHERE message_id=?1 AND NOT EXISTS (
                    SELECT 1 FROM pending_ops WHERE message_id=?1 AND op_type IN ('snooze','unsnooze'))",
                    [message.id])?;
            }
            if let Some(remote) = remote {
                if !failed && matches!(entry.op.operation, Operation::Snooze { .. }) {
                    for location in &remote.locations {
                        if let (Some(_), Some(validity)) = (location.uid, location.uid_validity) {
                            db.execute("UPDATE folders SET uid_validity=?3 WHERE account_id=?1
                                AND remote_name=?2 AND role='snoozed' AND uid_validity IS NULL",
                                params![self.account_id, location.folder, validity])?;
                        }
                    }
                }
                if let Some(mut next) = entries(db, message.id)?.into_iter().next() {
                    next.payload.remote = Some(remote.clone());
                    save_payload(db, next.op.id, &next.payload)?;
                }
                project(db, message, remote)?;
            } else {
                db.execute("DELETE FROM messages WHERE id=?1", [message.id])?;
            }
            recount_account(db, &self.account_id)
        })
    }

    fn retry(&self, op: &PendingOp, error: &ProviderError) -> StoreResult<()> {
        if let ProviderError::AuthExpired(message) = error
            && !self
                .store
                .runtime(&self.account_id)
                .queue_auth_paused
                .swap(true, Ordering::AcqRel)
        {
            self.events.emit(MailEvent::AccountAuthError {
                account_id: self.account_id.clone(),
                message: message.clone(),
            });
        }
        let delay = backoff(
            Duration::from_secs(2),
            Duration::from_secs(300),
            op.retry_count.saturating_add(1),
        );
        let delay = match error {
            ProviderError::RateLimited(retry_after) => {
                delay.max(*retry_after).min(MAX_GMAIL_RETRY_AFTER)
            }
            _ => delay,
        };
        self.store.write_db()?.execute(
            "UPDATE pending_ops SET state='queued',retry_count=retry_count+1,next_retry_at=?2,last_error=?3 WHERE id=?1",
            params![op.id,now()+delay.as_secs() as i64,error.to_string()],
        )?;
        if op.last_error.as_deref() != Some(error.to_string().as_str()) {
            self.changed()?;
        }
        Ok(())
    }

    fn checked_folder(
        &self,
        folder_id: i64,
        expected: Option<&CachedFolder>,
    ) -> StoreResult<CachedFolder> {
        let folder = self
            .store
            .folder(folder_id)?
            .filter(|f| f.account_id == self.account_id)
            .ok_or("unknown folder for queue account")?;
        if let Some(old) = expected
            && (old.id != folder.id
                || old.account_id != folder.account_id
                || old.remote_name != folder.remote_name
                || old.role != folder.role)
        {
            return Err("文件夹已变更，请重新确认".into());
        }
        // Emptying the server now would miss incoming moves and destroy pending restores.
        let moving: bool = self.store.read_db()?.query_row(
            "SELECT EXISTS(SELECT 1 FROM pending_ops p
             WHERE p.account_id=?1 AND json_type(p.payload_json,'$.remote')='object'
             AND EXISTS(SELECT 1 FROM message_folders WHERE message_id=p.message_id AND folder_id=?2)
              <> EXISTS(SELECT 1 FROM json_each(p.payload_json,'$.remote.locations') l
                        WHERE json_extract(l.value,'$.folder')=?3))",
            params![self.account_id, folder_id, folder.remote_name], |r| r.get(0),
        )?;
        if moving {
            return Err("仍有邮件正在移入或移出，请在同步完成后重试".into());
        }
        Ok(folder)
    }

    pub async fn folder_snapshot(&self, folder: &CachedFolder) -> StoreResult<FolderSnapshot> {
        self.checked_folder(folder.id, Some(folder))?;
        Ok(self.provider.folder_snapshot(&folder.remote_name).await?)
    }

    pub async fn empty_folder(&self, folder_id: i64) -> StoreResult<()> {
        self.empty_folder_checked(folder_id, None).await
    }

    pub async fn empty_folder_checked(
        &self,
        folder_id: i64,
        expected: Option<(&CachedFolder, &FolderSnapshot)>,
    ) -> StoreResult<()> {
        let _permit = self.semaphore.acquire_many(self.limit as u32).await?;
        let runtime = self.store.runtime(&self.account_id);
        let _write = runtime.gate.write().await;
        // Synchronous drag/restore must not enqueue a move after the membership check.
        let _emptying = runtime.emptying.write().await;
        let folder = self.checked_folder(folder_id, expected.map(|(f, _)| f))?;
        self.provider
            .empty_folder(&folder.remote_name, expected.map(|(_, snapshot)| snapshot))
            .await?;
        self.store.write(|db| {
            // Use confirmed memberships so offline moves into or out of this folder cannot hide the affected messages.
            db.execute("DELETE FROM messages WHERE account_id=?1 AND (
                id IN (SELECT message_id FROM message_folders WHERE folder_id=?2
                    AND message_id NOT IN (SELECT message_id FROM pending_ops))
                OR id IN (SELECT p.message_id FROM pending_ops p JOIN json_each(p.payload_json,'$.remote.locations') l
                    WHERE p.account_id=?1 AND json_extract(l.value,'$.folder')=?3)
            )",params![self.account_id,folder_id,folder.remote_name])?;
            recount_account(db, &self.account_id)
        })?;
        self.changed()?;
        if self
            .store
            .folder(folder_id)?
            .is_some_and(|f| f.total_count > 0)
        {
            return Err("清空期间又有邮件移入，请在同步完成后重试".into());
        }
        Ok(())
    }
}

pub(crate) fn confirmed_relocations(
    db: &Connection,
    folder: &CachedFolder,
) -> StoreResult<Vec<(i64, String)>> {
    rows(db, "SELECT MIN(m.id),m.rfc_message_id FROM messages m
        WHERE m.account_id=?1 AND m.rfc_message_id IS NOT NULL AND (
            EXISTS (SELECT 1 FROM pending_ops p JOIN json_each(p.payload_json,'$.remote.locations') l
                WHERE p.message_id=m.id AND p.state='queued' AND json_extract(l.value,'$.folder')=?2
                AND json_extract(l.value,'$.uid') IS NULL)
            OR (m.needs_relocate AND NOT EXISTS(SELECT 1 FROM pending_ops WHERE message_id=m.id)
                AND EXISTS(SELECT 1 FROM message_folders WHERE message_id=m.id AND folder_id=?3 AND uid IS NULL))
        ) GROUP BY m.rfc_message_id HAVING COUNT(*)=1",
        params![folder.account_id,folder.remote_name,folder.id], |r| Ok((r.get(0)?,r.get(1)?)))
}

pub(crate) fn update_relocated(
    db: &Connection,
    folder: &CachedFolder,
    id: i64,
    uid: u32,
) -> StoreResult<()> {
    if let Some(mut head) = entries(db, id)?.into_iter().next()
        && let Some(remote) = &mut head.payload.remote
        && let Some(loc) = remote
            .locations
            .iter_mut()
            .find(|loc| loc.folder == folder.remote_name && loc.uid.is_none())
    {
        loc.uid = Some(uid);
        loc.uid_validity = folder.uid_validity;
        let msg = message_by_id(db, id)?.ok_or("missing message")?;
        let state = remote.clone();
        save_payload(db, head.op.id, &head.payload)?;
        project(db, &msg, state)?;
        return recount_account(db, &msg.account_id);
    }
    merge_imap_uid(db, id, folder.id, uid)?;
    db.execute(
        "UPDATE message_folders SET uid=?3 WHERE message_id=?1 AND folder_id=?2 AND uid IS NULL
                AND NOT EXISTS(SELECT 1 FROM pending_ops WHERE message_id=?1)
                AND NOT EXISTS(SELECT 1 FROM message_folders WHERE folder_id=?2 AND uid=?3)",
        params![id, folder.id, uid],
    )?;
    db.execute("UPDATE messages SET needs_relocate=0 WHERE id=?1
                AND NOT EXISTS(SELECT 1 FROM pending_ops WHERE message_id=?1)
                AND EXISTS(SELECT 1 FROM message_folders WHERE message_id=?1 AND folder_id=?2 AND uid=?3)",
        params![id,folder.id,uid])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{
        collections::HashMap,
        sync::{
            Mutex,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        },
    };

    use crate::{
        provider::{
            FolderRole, IdleEvent, ImapCursor, ImapDelta, MessageLocation, MessageMetadata,
            ProviderFuture, RemoteFolder,
        },
        store::tests::{account, remote},
        sync::{IdleConfig, SyncCoordinator},
    };

    use super::*;

    #[derive(Default)]
    struct Server {
        state: Mutex<HashMap<String, RemoteMessageState>>,
        copies: Mutex<HashMap<String, RemoteMessageState>>,
        block_mutation: AtomicBool,
        actions: Mutex<HashMap<String, Vec<&'static str>>>,
        online: AtomicBool,
        active: AtomicUsize,
        peak: AtomicUsize,
        fail_empty: AtomicBool,
        attempts: Mutex<Vec<&'static str>>,
        fail_refresh: AtomicBool,
        auth_expired: AtomicBool,
        folder_calls: Mutex<Vec<String>>,
        idle_calls: AtomicUsize,
        reject_list_once: AtomicBool,
    }

    impl Server {
        async fn apply(
            &self,
            loc: &MessageLocation,
            action: &'static str,
            update: impl FnOnce(&mut RemoteMessageState) -> MoveOutcome + Send,
        ) -> ProviderResult<MoveOutcome> {
            if !self.online.load(Ordering::Relaxed) {
                return Err(ProviderError::Transient("offline".into()));
            }
            self.attempts.lock().unwrap().push(action);
            if self.block_mutation.load(Ordering::Relaxed) {
                std::future::pending::<()>().await;
            }
            if self.auth_expired.load(Ordering::Relaxed) {
                return Err(ProviderError::AuthExpired("credentials expired".into()));
            }
            let in_flight = self.active.fetch_add(1, Ordering::SeqCst) + 1;
            self.peak.fetch_max(in_flight, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(3)).await;
            self.active.fetch_sub(1, Ordering::SeqCst);
            let id = loc.rfc_message_id.as_ref().unwrap();
            let mut states = self.state.lock().unwrap();
            let mut copies = self.copies.lock().unwrap();
            let state = states
                .get_mut(id)
                .filter(|state| state.locations == loc.locations)
                .or_else(|| {
                    copies
                        .get_mut(id)
                        .filter(|state| state.locations == loc.locations)
                })
                .ok_or_else(|| ProviderError::Permanent("message moved remotely".into()))?;
            self.actions
                .lock()
                .unwrap()
                .entry(id.clone())
                .or_default()
                .push(action);
            Ok(update(state))
        }
    }

    impl MailProvider for Server {
        fn list_folders(&self) -> ProviderFuture<'_, Vec<RemoteFolder>> {
            Box::pin(async {
                if self.reject_list_once.swap(false, Ordering::Relaxed) {
                    return Err(ProviderError::Transient("IMAP server is offline".into()));
                }
                Ok(vec![
                    remote("A-Gone", None),
                    remote("INBOX", Some(FolderRole::Inbox)),
                    remote("Target", None),
                ])
            })
        }

        fn sync_folder_imap<'a>(
            &'a self,
            folder: &'a str,
            cursor: ImapCursor,
        ) -> ProviderFuture<'a, ImapDelta> {
            Box::pin(async move {
                self.folder_calls.lock().unwrap().push(folder.into());
                if folder == "A-Gone" {
                    return Err(ProviderError::MailboxUnavailable("SELECT NO".into()));
                }
                Ok(ImapDelta {
                    cursor,
                    ..Default::default()
                })
            })
        }

        fn idle_once(
            &self,
            refresh: Duration,
            mut cancel: watch::Receiver<bool>,
        ) -> ProviderFuture<'_, IdleEvent> {
            Box::pin(async move {
                self.idle_calls.fetch_add(1, Ordering::Relaxed);
                tokio::select! {
                    _ = cancelled(&mut cancel) => Ok(IdleEvent::Cancelled),
                    _ = tokio::time::sleep(refresh) => Ok(IdleEvent::Timeout),
                }
            })
        }

        fn set_read<'a>(&'a self, loc: &'a MessageLocation, value: bool) -> ProviderFuture<'a, ()> {
            Box::pin(async move {
                self.apply(loc, "read", |state| {
                    state.is_read = value;
                    MoveOutcome::default()
                })
                .await?;
                Ok(())
            })
        }

        fn set_starred<'a>(
            &'a self,
            loc: &'a MessageLocation,
            value: bool,
        ) -> ProviderFuture<'a, ()> {
            Box::pin(async move {
                self.apply(loc, "star", |state| {
                    state.is_starred = value;
                    MoveOutcome::default()
                })
                .await?;
                Ok(())
            })
        }

        fn move_message<'a>(
            &'a self,
            loc: &'a MessageLocation,
            target: &'a str,
        ) -> ProviderFuture<'a, MoveOutcome> {
            Box::pin(self.apply(loc, "move", |state| {
                let uid = state.locations[0].uid.unwrap() + 100;
                state.locations = vec![RemoteLocation {
                    folder: target.into(),
                    uid: Some(uid),
                    uid_validity: Some(2),
                }];
                MoveOutcome {
                    new_uid: Some(uid),
                    uid_validity: Some(2),
                    needs_relocate: false,
                }
            }))
        }

        fn ensure_snoozed_folder(&self) -> ProviderFuture<'_, crate::provider::RemoteFolder> {
            Box::pin(async {
                if !self.online.load(Ordering::Relaxed) {
                    return Err(ProviderError::Transient("offline".into()));
                }
                Ok(remote(
                    crate::provider::SNOOZED_FOLDER,
                    Some(FolderRole::Snoozed),
                ))
            })
        }

        fn relocate_message<'a>(
            &'a self,
            folder: &'a str,
            rfc: &'a str,
        ) -> ProviderFuture<'a, Option<u32>> {
            Box::pin(async move {
                Ok(self
                    .state
                    .lock()
                    .unwrap()
                    .get(rfc)
                    .and_then(|state| state.locations.iter().find(|loc| loc.folder == folder)?.uid))
            })
        }

        fn fetch_message_state<'a>(
            &'a self,
            loc: &'a MessageLocation,
        ) -> ProviderFuture<'a, Option<RemoteMessageState>> {
            Box::pin(async move {
                if self.fail_refresh.swap(false, Ordering::Relaxed) {
                    return Err(ProviderError::Transient("temporary refresh failure".into()));
                }
                let id = loc.rfc_message_id.as_ref().unwrap();
                let primary = self.state.lock().unwrap().get(id).cloned();
                let copy = self.copies.lock().unwrap().get(id).cloned();
                match (&primary, &copy) {
                    (Some(state), _) if state.locations == loc.locations => Ok(primary),
                    (_, Some(state)) if state.locations == loc.locations => Ok(copy),
                    (Some(_), Some(_)) => Err(ProviderError::AmbiguousMessage(
                        "multiple IMAP matches".into(),
                    )),
                    _ => Ok(primary.or(copy)),
                }
            })
        }

        fn empty_folder<'a>(
            &'a self,
            folder: &'a str,
            _: Option<&'a FolderSnapshot>,
        ) -> ProviderFuture<'a, ()> {
            Box::pin(async move {
                if self.fail_empty.load(Ordering::Relaxed) {
                    return Err(ProviderError::Transient("offline".into()));
                }
                self.state
                    .lock()
                    .unwrap()
                    .retain(|_, state| state.locations.iter().all(|loc| loc.folder != folder));
                Ok(())
            })
        }
    }

    #[derive(Default)]
    struct Events(Mutex<Vec<MailEvent>>);
    impl EventSink for Events {
        fn emit(&self, event: MailEvent) {
            self.0.lock().unwrap().push(event);
        }
    }

    struct Fixture {
        store: Arc<MailStore>,
        server: Arc<Server>,
        events: Arc<Events>,
        queue: Arc<QueueProcessor>,
        inbox: i64,
        target: i64,
    }

    impl Fixture {
        fn new() -> StoreResult<Self> {
            let store = Arc::new(MailStore::open_in_memory()?);
            store.insert_account(&account("a", "imap"))?;
            let inbox = store.upsert_folder("a", &remote("INBOX", Some(FolderRole::Inbox)))?;
            let target = store.upsert_folder("a", &remote("Target", None))?;
            store.update_imap_cursor(
                inbox,
                ImapCursor {
                    uid_validity: Some(1),
                    ..Default::default()
                },
            )?;
            store.update_imap_cursor(
                target,
                ImapCursor {
                    uid_validity: Some(2),
                    ..Default::default()
                },
            )?;
            let server = Arc::new(Server::default());
            let events = Arc::new(Events::default());
            let queue = Arc::new(QueueProcessor::new(
                store.clone(),
                server.clone(),
                events.clone(),
                "a".into(),
            )?);
            Ok(Self {
                store,
                server,
                events,
                queue,
                inbox,
                target,
            })
        }

        fn message(&self, uid: u32, read: bool) -> StoreResult<i64> {
            self.message_with_rfc(uid, read, &format!("{uid}@example.test"))
        }

        fn message_with_rfc(&self, uid: u32, read: bool, rfc: &str) -> StoreResult<i64> {
            let id = self.store.upsert_imap_message(
                self.inbox,
                uid,
                &MessageMetadata {
                    rfc_message_id: Some(rfc.into()),
                    is_read: read,
                    ..Default::default()
                },
            )?;
            self.server.state.lock().unwrap().insert(
                rfc.into(),
                RemoteMessageState {
                    is_read: read,
                    is_starred: false,
                    locations: self.store.message_detail(id)?.unwrap().1,
                },
            );
            Ok(id)
        }
    }

    #[test]
    fn batch_is_atomic_per_account_and_notifies_once_in_queue_order() -> StoreResult<()> {
        let f = Fixture::new()?;
        let first = f.message(1, false)?;
        let second = f.message(2, false)?;
        f.store.insert_account(&account("b", "imap"))?;
        let other = f
            .store
            .upsert_folder("b", &remote("INBOX", Some(FolderRole::Inbox)))?;
        let foreign = f
            .store
            .upsert_imap_message(other, 1, &MessageMetadata::default())?;
        for bad in [foreign, -1] {
            assert!(
                f.queue
                    .enqueue_ops(&[(first, Operation::MarkRead), (bad, Operation::Star)])
                    .is_err()
            );
            assert!(!f.store.message(first)?.unwrap().is_read);
            assert!(f.store.pending_ops("a")?.is_empty());
            assert!(f.events.0.lock().unwrap().is_empty());
        }
        let ops = [
            (first, Operation::MarkRead),
            (second, Operation::MarkRead),
            (first, Operation::Star),
        ];
        f.queue.enqueue_ops(&ops)?;
        assert_eq!(f.store.folder(f.inbox)?.unwrap().unread_count, 0);
        assert!(f.store.message(first)?.unwrap().is_starred);
        assert_eq!(
            f.store
                .pending_ops("a")?
                .into_iter()
                .map(|op| (op.message_id, op.operation))
                .collect::<Vec<_>>(),
            ops
        );
        assert!(matches!(
            f.events.0.lock().unwrap().as_slice(),
            [MailEvent::MessagesUpdated { .. }]
        ));
        Ok(())
    }

    #[tokio::test]
    async fn snooze_and_due_wake_replay_in_order_after_network_returns() -> StoreResult<()> {
        let f = Fixture::new()?;
        f.store.update_imap_cursor(
            f.inbox,
            ImapCursor {
                uid_validity: Some(2),
                ..Default::default()
            },
        )?;
        let id = f.message(1, true)?;
        assert!(f.queue.snooze_message(id, 0).is_err());
        f.queue.snooze_message(id, now() + 60)?;
        f.queue.snooze_message(id, now() + 120)?;
        assert_eq!(f.store.pending_ops("a")?.len(), 1);
        assert_eq!(f.store.unified_counts(FolderRole::Snoozed)?.total, 1);
        assert_eq!(f.store.list_snoozed_messages(10, 0)?[0].id, id);
        assert!(f.store.messages_in_folder(f.inbox, 10, 0)?.is_empty());
        f.queue.drain().await?;
        assert_eq!(f.store.pending_ops("a")?[0].retry_count, 1);

        f.store
            .write_db()?
            .execute("UPDATE snoozes SET wake_at=?1", [now()])?;
        let scheduler = crate::snooze::SnoozeScheduler::new(f.store.clone(), f.events.clone());
        assert_eq!(scheduler.process_due_once()?, 1);
        assert_eq!(scheduler.process_due_once()?, 0);
        assert_eq!(f.store.unified_counts(FolderRole::Snoozed)?.total, 0);
        assert_eq!(f.store.unified_counts(FolderRole::Inbox)?.unread, 1);
        assert!(!f.store.messages_in_folder(f.inbox, 10, 0)?[0].is_read);
        assert!(f.server.state.lock().unwrap()["1@example.test"].is_read);

        f.server.online.store(true, Ordering::Relaxed);
        f.queue.on_network_online()?;
        f.queue.drain().await?;
        assert!(f.store.pending_ops("a")?.is_empty());
        assert_eq!(
            f.server.actions.lock().unwrap()["1@example.test"],
            ["move", "read", "move"]
        );
        let states = f.server.state.lock().unwrap();
        let state = &states["1@example.test"];
        assert!(!state.is_read);
        assert_eq!(state.locations[0].folder, "INBOX");
        assert_eq!(f.store.message_detail(id)?.unwrap().1, state.locations);
        assert_eq!(f.events.0.lock().unwrap().iter().filter(|event|
            matches!(event, MailEvent::NewMessages { message_ids, .. } if message_ids == &[id])
        ).count(), 1);
        Ok(())
    }

    #[tokio::test]
    async fn filing_snoozed_mail_cancels_its_wake_before_and_after_replay() -> StoreResult<()> {
        for replayed in [false, true] {
            let f = Fixture::new()?;
            f.server.online.store(true, Ordering::Relaxed);
            let trash = f
                .store
                .upsert_folder("a", &remote("Trash", Some(FolderRole::Trash)))?;
            f.store
                .upsert_folder("a", &remote("Archive", Some(FolderRole::Archive)))?;
            let scheduler = crate::snooze::SnoozeScheduler::new(f.store.clone(), f.events.clone());
            for (i, (op, target)) in [
                (
                    Operation::Move {
                        to_folder_id: f.target,
                    },
                    "Target",
                ),
                (
                    Operation::Trash {
                        to_folder_id: Some(trash),
                    },
                    "Trash",
                ),
                (Operation::Archive { to_folder_id: None }, "Archive"),
            ]
            .into_iter()
            .enumerate()
            {
                let uid = i as u32 + 1;
                let id = f.message(uid, true)?;
                f.queue.snooze_message(id, now() + 60)?;
                if replayed {
                    f.queue.drain().await?;
                }
                f.store.write_db()?.execute(
                    "UPDATE snoozes SET wake_at=?1 WHERE message_id=?2",
                    params![now(), id],
                )?;
                f.queue.enqueue_op(id, op)?;
                assert_eq!(f.store.unified_counts(FolderRole::Snoozed)?.total, 0);
                assert_eq!(scheduler.process_due_once()?, 0);
                f.queue.drain().await?;
                let states = f.server.state.lock().unwrap();
                let state = &states[&format!("{uid}@example.test")];
                assert_eq!(state.locations[0].folder, target);
                assert!(state.is_read);
                assert!(
                    !f.store
                        .message_detail(id)?
                        .unwrap()
                        .1
                        .iter()
                        .any(|loc| loc.folder == "INBOX")
                );
            }
            assert!(f.store.pending_ops("a")?.is_empty());
            assert!(
                !f.events
                    .0
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|e| matches!(e, MailEvent::NewMessages { .. }))
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn snooze_uses_the_provider_selected_folder() -> StoreResult<()> {
        let f = Fixture::new()?;
        f.server.online.store(true, Ordering::Relaxed);
        f.store.upsert_folder(
            "a",
            &remote("SimpleMail Snoozed", Some(FolderRole::Snoozed)),
        )?;
        let id = f.message(1, true)?;
        f.queue.snooze_message(id, now() + 60)?;
        f.queue.drain().await?;
        assert_eq!(
            f.store.message_detail(id)?.unwrap().1[0].folder,
            crate::provider::SNOOZED_FOLDER
        );
        assert!(f.store.pending_ops("a")?.is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn scheduler_discards_a_stale_snooze_after_membership_changes() -> StoreResult<()> {
        let f = Fixture::new()?;
        f.server.online.store(true, Ordering::Relaxed);
        let id = f.message(1, true)?;
        f.queue.snooze_message(id, now() + 60)?;
        f.queue.drain().await?;
        let snoozed = f
            .store
            .folder_by_role("a", FolderRole::Snoozed)?
            .unwrap()
            .id;
        f.store.write(|db| {
            db.execute(
                "UPDATE message_folders SET folder_id=?1 WHERE message_id=?2 AND folder_id=?3",
                params![f.target, id, snoozed],
            )?;
            db.execute(
                "UPDATE snoozes SET wake_at=?1 WHERE message_id=?2",
                params![now(), id],
            )?;
            recount_account(db, "a")
        })?;
        let scheduler = crate::snooze::SnoozeScheduler::new(f.store.clone(), f.events.clone());
        assert_eq!(scheduler.process_due_once()?, 0);
        assert_eq!(f.store.unified_counts(FolderRole::Snoozed)?.total, 0);
        assert_eq!(f.store.message_detail(id)?.unwrap().1[0].folder, "Target");
        assert!(f.store.pending_ops("a")?.is_empty());
        assert!(
            !f.events
                .0
                .lock()
                .unwrap()
                .iter()
                .any(|e| matches!(e, MailEvent::NewMessages { .. }))
        );
        Ok(())
    }

    #[tokio::test]
    async fn offline_twenty_ops_recover_in_fifo_with_new_uids_and_account_limit() -> StoreResult<()>
    {
        let f = Fixture::new()?;
        let mut ids = Vec::new();
        for uid in 1..=10 {
            let id = f.message(uid, uid % 2 == 0)?;
            ids.push(id);
            f.queue.enqueue_op(
                id,
                Operation::Move {
                    to_folder_id: f.target,
                },
            )?;
            f.queue.enqueue_op(
                id,
                if uid % 2 == 0 {
                    Operation::MarkUnread
                } else {
                    Operation::MarkRead
                },
            )?;
        }
        f.queue.enqueue_op(ids[0], Operation::Star)?;
        f.queue.enqueue_op(ids[0], Operation::Unstar)?;
        f.queue.enqueue_op(ids[0], Operation::MarkRead)?;
        assert_eq!(f.store.pending_ops("a")?.len(), 20);
        assert_eq!(f.store.folder(f.inbox)?.unwrap().total_count, 0);
        assert_eq!(f.store.folder(f.target)?.unwrap().unread_count, 5);
        assert_eq!(f.queue.claim()?.unwrap().op.message_id, ids[0]);
        assert_eq!(f.queue.claim()?.unwrap().op.message_id, ids[1]);
        assert!(f.queue.claim()?.is_none());
        assert_eq!(f.store.recover_inflight_ops()?, 2);
        f.queue.drain().await?;
        let pending = f.store.pending_ops("a")?;
        assert_eq!(pending.iter().filter(|op| op.retry_count == 1).count(), 10);
        f.server.online.store(true, Ordering::Relaxed);
        let (stop, rx) = watch::channel(false);
        let queue = f.queue.clone();
        let running = tokio::spawn(async move { queue.run(rx).await });
        f.queue.on_network_online()?;
        tokio::time::timeout(Duration::from_secs(1), async {
            while !f.store.pending_ops("a").unwrap().is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await?;
        stop.send(true)?;
        running.await??;
        for id in ids {
            let (local, locations) = f.store.message_detail(id)?.unwrap();
            let rfc = local.rfc_message_id.unwrap();
            let server = f.server.state.lock().unwrap();
            let remote = server.get(&rfc).unwrap();
            assert_eq!(locations, remote.locations);
            assert_eq!(local.is_read, remote.is_read);
            assert_eq!(f.server.actions.lock().unwrap()[&rfc], ["move", "read"]);
        }
        assert_eq!(f.server.peak.load(Ordering::Relaxed), 2);
        assert!(
            f.events
                .0
                .lock()
                .unwrap()
                .iter()
                .any(|event| matches!(event, MailEvent::MessagesUpdated { .. }))
        );
        Ok(())
    }

    #[test]
    fn queue_retry_honors_the_gmail_throttle_window() -> StoreResult<()> {
        let f = Fixture::new()?;
        f.queue
            .enqueue_op(f.message(1, false)?, Operation::MarkRead)?;
        for (retry_after, expected) in [(600, 600), (1_800, 900)] {
            let op = &f.store.pending_ops("a")?[0];
            let before = now();
            f.queue.retry(
                op,
                &ProviderError::RateLimited(Duration::from_secs(retry_after)),
            )?;
            let next = f.store.pending_ops("a")?[0].next_retry_at.unwrap();
            assert!((before + expected..=now() + expected).contains(&next));
            assert!(f.queue.retry_pending().is_err());
            assert_eq!(f.store.pending_ops("a")?[0].next_retry_at, Some(next));
        }
        Ok(())
    }

    #[tokio::test]
    async fn retries_back_off_and_permanent_deletion_drops_dependent_ops() -> StoreResult<()> {
        let f = Fixture::new()?;
        let id = f.message(1, false)?;
        f.queue.enqueue_op(id, Operation::MarkRead)?;
        f.queue.enqueue_op(id, Operation::Star)?;
        let first = now();
        f.queue.drain().await?;
        let ops = f.store.pending_ops("a")?;
        assert_eq!(ops[0].retry_count, 1);
        assert!(ops[0].next_retry_at.unwrap() >= first + 2);
        assert_eq!(ops[1].retry_count, 0);
        let summary = f.store.pending_sync()?;
        assert_eq!(summary.len(), 1);
        assert_eq!(summary[0].count, 2);
        assert_eq!(summary[0].error.as_deref(), Some("offline"));
        f.queue.retry_pending()?;
        f.queue.drain().await?;
        let op = &f.store.pending_ops("a")?[0];
        assert_eq!(op.retry_count, 2);
        assert!(op.next_retry_at.unwrap() >= first + 4);
        f.server.state.lock().unwrap().clear();
        f.server.online.store(true, Ordering::Relaxed);
        f.queue.on_network_online()?;
        f.queue.drain().await?;
        assert!(f.store.message(id)?.is_none());
        assert!(f.store.pending_ops("a")?.is_empty());
        assert!(
            f.events
                .0
                .lock()
                .unwrap()
                .iter()
                .any(|event| matches!(event, MailEvent::Toast { .. }))
        );
        Ok(())
    }

    fn moved_state() -> RemoteMessageState {
        RemoteMessageState {
            is_read: false,
            is_starred: false,
            locations: vec![RemoteLocation {
                folder: "Target".into(),
                uid_validity: Some(2),
                uid: Some(77),
            }],
        }
    }

    #[tokio::test]
    async fn permanent_failure_refreshes_a_live_location_and_merges_an_existing_duplicate()
    -> StoreResult<()> {
        let f = Fixture::new()?;
        let id = f.message(5, false)?;
        let duplicate = f.store.upsert_imap_message(
            f.target,
            77,
            &MessageMetadata {
                rfc_message_id: Some("5@example.test".into()),
                ..Default::default()
            },
        )?;
        assert_ne!(id, duplicate);
        f.queue.enqueue_op(id, Operation::MarkRead)?;
        f.queue.enqueue_op(id, Operation::Star)?;
        f.server
            .state
            .lock()
            .unwrap()
            .insert("5@example.test".into(), moved_state());
        f.server.online.store(true, Ordering::Relaxed);
        f.server.fail_refresh.store(true, Ordering::Relaxed);
        f.queue.drain().await?;
        let pending = f.store.pending_ops("a")?;
        assert_eq!(pending.len(), 2);
        assert_eq!(pending[0].retry_count, 1);
        assert_eq!(
            pending[0].last_error.as_deref(),
            Some("temporary refresh failure")
        );
        f.queue.on_network_online()?;
        f.queue.drain().await?;
        assert!(f.store.pending_ops("a")?.is_empty());
        assert!(f.store.message(duplicate)?.is_none());
        let (message, locations) = f.store.message_detail(id)?.unwrap();
        assert_eq!(locations, moved_state().locations);
        assert!(message.is_starred);
        assert!(!message.is_read);
        assert_eq!(*f.server.attempts.lock().unwrap(), ["read", "star"]);
        assert!(
            f.events
                .0
                .lock()
                .unwrap()
                .iter()
                .any(|event| matches!(event,
            MailEvent::Toast { message, .. } if message == "message moved remotely"))
        );
        Ok(())
    }

    fn discover_copy(f: &Fixture, folder: i64, uid: u32, rfc: &str) -> StoreResult<i64> {
        let folder = f.store.folder(folder)?.unwrap();
        f.store.apply_imap_delta(
            &folder,
            &ImapDelta {
                cursor: folder.cursor(),
                messages: vec![(
                    uid,
                    MessageMetadata {
                        rfc_message_id: Some(rfc.into()),
                        ..Default::default()
                    },
                )],
                recent_uids: Some(vec![uid]),
                ..Default::default()
            },
        )?;
        Ok(f.store.messages_in_folder(folder.id, 10, 0)?[0].id)
    }

    fn sent_copy(f: &Fixture, rfc: &str) -> StoreResult<i64> {
        let folder = f
            .store
            .upsert_folder("a", &remote("Sent", Some(FolderRole::Sent)))?;
        f.store.update_imap_cursor(
            folder,
            ImapCursor {
                uid_validity: Some(3),
                ..Default::default()
            },
        )?;
        f.server.copies.lock().unwrap().insert(
            rfc.into(),
            RemoteMessageState {
                is_read: false,
                is_starred: false,
                locations: vec![RemoteLocation {
                    folder: "Sent".into(),
                    uid: Some(9),
                    uid_validity: Some(3),
                }],
            },
        );
        discover_copy(f, folder, 9, rfc)
    }

    #[tokio::test]
    async fn catch_up_sync_keeps_the_confirmed_uid_until_replay_refreshes_the_move()
    -> StoreResult<()> {
        let f = Fixture::new()?;
        let id = f.message(5, false)?;
        f.queue.enqueue_op(id, Operation::MarkRead)?;
        f.queue.enqueue_op(id, Operation::Star)?;
        f.server
            .state
            .lock()
            .unwrap()
            .insert("5@example.test".into(), moved_state());
        let inbox = f.store.folder(f.inbox)?.unwrap();
        f.store.apply_imap_delta(
            &inbox,
            &ImapDelta {
                cursor: inbox.cursor(),
                complete_membership: true,
                recent_uids: Some(vec![]),
                ..Default::default()
            },
        )?;
        let duplicate = discover_copy(&f, f.target, 77, "5@example.test")?;
        assert_ne!(duplicate, id);
        assert_eq!(f.store.message_detail(id)?.unwrap().1[0].uid, Some(5));
        f.server.online.store(true, Ordering::Relaxed);
        f.queue.drain().await?;
        assert!(f.store.pending_ops("a")?.is_empty());
        assert!(f.store.message(duplicate)?.is_none());
        let (local, locations) = f.store.message_detail(id)?.unwrap();
        assert_eq!(locations, moved_state().locations);
        assert!(!local.is_read);
        assert!(local.is_starred);
        assert_eq!(*f.server.attempts.lock().unwrap(), ["read", "star"]);
        assert_eq!(f.store.folder(f.inbox)?.unwrap().total_count, 0);
        assert_eq!(f.store.folder(f.target)?.unwrap().total_count, 1);
        Ok(())
    }

    #[tokio::test]
    async fn same_rfc_message_id_does_not_move_pending_inbox_work_to_sent() -> StoreResult<()> {
        let f = Fixture::new()?;
        let inbox = f.message_with_rfc(5, false, "self@x")?;
        let original = f.store.message_detail(inbox)?.unwrap().1;
        f.queue.enqueue_op(inbox, Operation::MarkRead)?;
        let sent = sent_copy(&f, "self@x")?;
        assert_ne!(sent, inbox);
        assert_eq!(f.store.message_detail(inbox)?.unwrap().1, original);
        f.server.online.store(true, Ordering::Relaxed);
        f.queue.drain().await?;
        assert!(f.store.pending_ops("a")?.is_empty());
        assert!(f.server.state.lock().unwrap()["self@x"].is_read);
        assert!(!f.server.copies.lock().unwrap()["self@x"].is_read);
        assert_eq!(*f.server.attempts.lock().unwrap(), ["read"]);
        let (sent_row, sent_locations) = f.store.message_detail(sent)?.unwrap();
        assert!(!sent_row.is_read);
        assert_eq!(
            sent_locations,
            f.server.copies.lock().unwrap()["self@x"].locations
        );
        assert_eq!(f.store.message_detail(inbox)?.unwrap().1, original);
        Ok(())
    }

    #[tokio::test]
    async fn ambiguous_refresh_drops_only_the_stale_row_and_its_queue() -> StoreResult<()> {
        let f = Fixture::new()?;
        let inbox = f.message_with_rfc(5, false, "self@x")?;
        f.queue.enqueue_op(inbox, Operation::MarkRead)?;
        f.queue.enqueue_op(inbox, Operation::Star)?;
        f.server
            .state
            .lock()
            .unwrap()
            .insert("self@x".into(), moved_state());
        let moved = discover_copy(&f, f.target, 77, "self@x")?;
        let sent = sent_copy(&f, "self@x")?;
        assert_ne!(inbox, moved);
        assert_ne!(inbox, sent);
        f.server.online.store(true, Ordering::Relaxed);
        f.queue.drain().await?;
        assert!(f.store.pending_ops("a")?.is_empty());
        assert!(f.store.message(inbox)?.is_none());
        assert!(!f.store.message(moved)?.unwrap().is_starred);
        assert!(!f.store.message(sent)?.unwrap().is_starred);
        assert!(!f.server.state.lock().unwrap()["self@x"].is_read);
        assert!(!f.server.copies.lock().unwrap()["self@x"].is_read);
        assert_eq!(*f.server.attempts.lock().unwrap(), ["read"]);
        assert_eq!(
            f.events
                .0
                .lock()
                .unwrap()
                .iter()
                .filter(|event| matches!(event, MailEvent::Toast { .. }))
                .count(),
            1
        );
        Ok(())
    }

    #[test]
    fn a_stale_queued_uid_cannot_displace_a_message_in_the_new_epoch() -> StoreResult<()> {
        let f = Fixture::new()?;
        let id = f.message(5, false)?;
        f.queue.enqueue_op(id, Operation::MarkRead)?;
        let inbox = f.store.folder(f.inbox)?.unwrap();
        f.store.apply_imap_delta(
            &inbox,
            &ImapDelta {
                cursor: ImapCursor {
                    uid_validity: Some(3),
                    uid_next: Some(6),
                    highest_modseq: None,
                },
                reset: true,
                complete_membership: true,
                recent_uids: Some(vec![5]),
                messages: vec![(
                    5,
                    MessageMetadata {
                        rfc_message_id: Some("distinct@example.test".into()),
                        ..Default::default()
                    },
                )],
                ..Default::default()
            },
        )?;
        f.queue.enqueue_op(id, Operation::Star)?;
        let cached = f.store.messages_in_folder(f.inbox, 10, 0)?;
        let new = cached.iter().find(|message| message.id != id).unwrap();
        assert_eq!(new.rfc_message_id.as_deref(), Some("distinct@example.test"));
        assert_eq!(f.store.message_detail(new.id)?.unwrap().1[0].uid, Some(5));
        let (message, locations) = f.store.message_detail(id)?.unwrap();
        assert!(message.needs_relocate);
        assert_eq!(locations[0].uid, None);
        Ok(())
    }

    #[tokio::test]
    async fn replay_storage_failure_backs_off_and_keeps_the_acknowledged_mutation()
    -> StoreResult<()> {
        let f = Fixture::new()?;
        let id = f.message(5, false)?;
        f.queue.enqueue_op(id, Operation::MarkRead)?;
        f.store.write_db()?.execute_batch(
            "CREATE TEMP TRIGGER fail_finish BEFORE DELETE ON pending_ops
            BEGIN SELECT RAISE(ABORT, 'fixture unable to finish'); END;",
        )?;
        f.server.online.store(true, Ordering::Relaxed);
        f.queue.drain().await?;
        let pending = f.store.pending_ops("a")?;
        assert_eq!(pending[0].retry_count, 1);
        assert!(
            pending[0]
                .last_error
                .as_deref()
                .unwrap()
                .contains("fixture unable to finish")
        );
        assert!(pending[0].next_retry_at.unwrap() > now());
        f.store
            .write_db()?
            .execute_batch("DROP TRIGGER fail_finish")?;
        f.queue.on_network_online()?;
        f.queue.drain().await?;
        assert!(f.store.pending_ops("a")?.is_empty());
        assert_eq!(*f.server.attempts.lock().unwrap(), ["read"]);
        Ok(())
    }

    #[tokio::test]
    async fn coalescing_keeps_the_running_head_and_replays_the_opposite_intent() -> StoreResult<()>
    {
        let f = Fixture::new()?;
        let id = f.message(1, false)?;
        f.queue.enqueue_op(id, Operation::MarkRead)?;
        let running = f.queue.claim()?.unwrap();
        f.queue.enqueue_op(id, Operation::MarkUnread)?;
        f.queue.enqueue_op(id, Operation::MarkUnread)?;
        let ops = f.store.pending_ops("a")?;
        assert_eq!(ops.len(), 2);
        assert_eq!(ops[0].id, running.op.id);
        assert_eq!(ops[0].state, "running");
        assert_eq!(ops[1].operation, Operation::MarkUnread);
        assert!(!f.store.message(id)?.unwrap().is_read);
        f.server.online.store(true, Ordering::Relaxed);
        f.queue.replay(&running).await?;
        f.queue.drain().await?;
        assert!(f.store.pending_ops("a")?.is_empty());
        assert!(!f.server.state.lock().unwrap()["1@example.test"].is_read);
        Ok(())
    }

    #[tokio::test]
    async fn opening_the_database_recovers_a_stale_claim() -> StoreResult<()> {
        struct TempDb(std::path::PathBuf);
        impl Drop for TempDb {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.0);
            }
        }
        let db = TempDb(std::env::temp_dir().join(format!(
                "simplemail-recovery-{}-{:?}.db",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)?
                    .as_nanos()
            )));
        let server = Arc::new(Server::default());
        let events = Arc::new(Events::default());
        let op_id = {
            let store = Arc::new(MailStore::open(&db.0)?);
            store.insert_account(&account("a", "imap"))?;
            let inbox = store.upsert_folder("a", &remote("INBOX", Some(FolderRole::Inbox)))?;
            let id = store.upsert_imap_message(
                inbox,
                1,
                &MessageMetadata {
                    rfc_message_id: Some("1@example.test".into()),
                    ..Default::default()
                },
            )?;
            server.state.lock().unwrap().insert(
                "1@example.test".into(),
                RemoteMessageState {
                    is_read: false,
                    is_starred: false,
                    locations: store.message_detail(id)?.unwrap().1,
                },
            );
            let queue =
                QueueProcessor::new(store.clone(), server.clone(), events.clone(), "a".into())?;
            queue.enqueue_op(id, Operation::MarkRead)?;
            let claim = queue.claim()?.unwrap();
            assert_eq!(store.pending_ops("a")?[0].state, "running");
            claim.op.id
        };
        let store = Arc::new(MailStore::open(&db.0)?);
        let pending = store.pending_ops("a")?;
        assert_eq!(pending[0].id, op_id);
        assert_eq!(pending[0].state, "queued");
        server.online.store(true, Ordering::Relaxed);
        QueueProcessor::new(store.clone(), server.clone(), events, "a".into())?
            .drain()
            .await?;
        assert!(store.pending_ops("a")?.is_empty());
        assert!(server.state.lock().unwrap()["1@example.test"].is_read);
        Ok(())
    }

    #[tokio::test]
    async fn rejected_folder_does_not_stop_initial_sync_idle_or_the_periodic_refresh()
    -> StoreResult<()> {
        let f = Fixture::new()?;
        let sync = Arc::new(SyncCoordinator::new(f.store.clone(), f.events.clone()));
        let initial = sync.sync_account("a", f.server.as_ref()).await?;
        assert_eq!(initial.folder_ids, [f.inbox, f.target]);
        assert!(
            f.store
                .account("a")?
                .unwrap()
                .initial_sync_done_at
                .is_some()
        );
        sync.sync_folder("a", f.target, f.server.as_ref()).await?;
        assert_eq!(
            f.server.folder_calls.lock().unwrap().last().unwrap(),
            "Target"
        );
        let runner = sync.clone();
        let server = f.server.clone();
        let task = tokio::spawn(async move {
            runner
                .run_imap_idle(
                    "a",
                    server.as_ref(),
                    None,
                    IdleConfig {
                        refresh_interval: Duration::from_secs(1),
                        folder_sync_interval: Duration::from_millis(20),
                        ..Default::default()
                    },
                )
                .await
        });
        tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                let target_calls = f
                    .server
                    .folder_calls
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|name| *name == "Target")
                    .count();
                if target_calls >= 4 && f.server.idle_calls.load(Ordering::Relaxed) > 0 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
        .await?;
        sync.cancel("a");
        task.await??;
        assert!(
            f.store
                .account("a")?
                .unwrap()
                .initial_sync_done_at
                .is_some()
        );
        Ok(())
    }

    #[tokio::test]
    async fn network_reconnect_wakes_imap_backoff_and_drains_before_folder_sync() -> StoreResult<()>
    {
        let f = Fixture::new()?;
        let id = f.message(1, false)?;
        f.queue.enqueue_op(id, Operation::MarkRead)?;
        f.server.reject_list_once.store(true, Ordering::Relaxed);
        let sync = Arc::new(SyncCoordinator::new(f.store.clone(), f.events.clone()));
        let runner = sync.clone();
        let server = f.server.clone();
        let queue = f.queue.clone();
        let task = tokio::spawn(async move {
            runner
                .run_imap_idle(
                    "a",
                    server.as_ref(),
                    Some(queue.as_ref()),
                    IdleConfig {
                        retry_base: Duration::from_secs(60),
                        ..Default::default()
                    },
                )
                .await
        });
        tokio::time::timeout(Duration::from_secs(1), async {
            while !f.events.0.lock().unwrap().iter().any(|event| {
                matches!(
                    event,
                    MailEvent::SyncStatusChanged {
                        status: crate::provider::SyncStatus::BackingOff,
                        ..
                    }
                )
            }) {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
        .await?;
        f.server.online.store(true, Ordering::Relaxed);
        f.queue.on_network_online()?;
        tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                let pending = f.store.pending_ops("a").unwrap();
                if pending.is_empty()
                    && f.store
                        .account("a")
                        .unwrap()
                        .unwrap()
                        .initial_sync_done_at
                        .is_some()
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
        .await?;
        sync.cancel("a");
        task.await??;
        Ok(())
    }

    #[tokio::test]
    async fn cancelling_the_idle_runner_releases_an_inflight_queue_claim() -> StoreResult<()> {
        let f = Fixture::new()?;
        let id = f.message(1, false)?;
        f.queue.enqueue_op(id, Operation::MarkRead)?;
        f.server.online.store(true, Ordering::Relaxed);
        f.server.block_mutation.store(true, Ordering::Relaxed);
        let sync = Arc::new(SyncCoordinator::new(f.store.clone(), f.events.clone()));
        let runner = sync.clone();
        let server = f.server.clone();
        let queue = f.queue.clone();
        let task = tokio::spawn(async move {
            runner
                .run_imap_idle(
                    "a",
                    server.as_ref(),
                    Some(queue.as_ref()),
                    IdleConfig::default(),
                )
                .await
        });
        tokio::time::timeout(Duration::from_secs(1), async {
            while f.server.attempts.lock().unwrap().is_empty() {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
        .await?;
        assert_eq!(f.store.pending_ops("a")?[0].state, "running");
        sync.cancel("a");
        tokio::time::timeout(Duration::from_secs(1), task).await???;
        assert_eq!(f.store.pending_ops("a")?[0].state, "queued");
        f.queue.enqueue_op(id, Operation::MarkUnread)?;
        assert_eq!(f.store.pending_ops("a")?.len(), 2);
        f.server.block_mutation.store(false, Ordering::Relaxed);
        f.queue.drain().await?;
        assert!(f.store.pending_ops("a")?.is_empty());
        assert!(!f.server.state.lock().unwrap()["1@example.test"].is_read);
        Ok(())
    }

    #[tokio::test]
    async fn auth_expiration_pauses_replay_until_credentials_are_restored() -> StoreResult<()> {
        let f = Fixture::new()?;
        let id = f.message(1, false)?;
        f.queue.enqueue_op(id, Operation::MarkRead)?;
        f.server.online.store(true, Ordering::Relaxed);
        f.server.auth_expired.store(true, Ordering::Relaxed);
        f.queue.drain().await?;
        f.queue.on_network_online()?;
        f.queue.drain().await?;
        assert_eq!(*f.server.attempts.lock().unwrap(), ["read"]);
        assert_eq!(
            f.events
                .0
                .lock()
                .unwrap()
                .iter()
                .filter(|e| matches!(e, MailEvent::AccountAuthError { .. }))
                .count(),
            1
        );
        f.server.auth_expired.store(false, Ordering::Relaxed);
        f.queue.on_auth_restored()?;
        f.queue.drain().await?;
        assert!(f.store.pending_ops("a")?.is_empty());
        assert!(f.server.state.lock().unwrap()["1@example.test"].is_read);
        Ok(())
    }

    #[tokio::test]
    async fn delayed_uid_still_replays_the_original_trash() -> StoreResult<()> {
        let f = Fixture::new()?;
        let id = f.message(1, false)?;
        f.store.write_db()?.execute(
            "UPDATE message_folders SET uid=NULL WHERE message_id=?1",
            [id],
        )?;
        let trash = f
            .store
            .upsert_folder("a", &remote("Trash", Some(FolderRole::Trash)))?;
        f.queue.enqueue_op(
            id,
            Operation::Trash {
                to_folder_id: Some(trash),
            },
        )?;
        let state = f
            .server
            .state
            .lock()
            .unwrap()
            .remove("1@example.test")
            .unwrap();
        f.queue.drain().await?;
        assert_eq!(f.store.pending_ops("a")?[0].retry_count, 1);
        f.server
            .state
            .lock()
            .unwrap()
            .insert("1@example.test".into(), state);
        f.server.online.store(true, Ordering::Relaxed);
        f.queue.on_network_online()?;
        f.queue.drain().await?;
        assert!(f.store.pending_ops("a")?.is_empty());
        assert_eq!(
            f.server.state.lock().unwrap()["1@example.test"].locations[0].folder,
            "Trash"
        );
        Ok(())
    }

    #[tokio::test]
    async fn unresolved_move_rechecks_server_without_trashing_a_sent_copy() -> StoreResult<()> {
        let f = Fixture::new()?;
        let id = f.message(1, false)?;
        let sent = sent_copy(&f, "1@example.test")?;
        f.server.state.lock().unwrap().clear();
        f.server.online.store(true, Ordering::Relaxed);
        f.store.write_db()?.execute(
            "UPDATE message_folders SET uid=NULL WHERE message_id=?1",
            [id],
        )?;
        let trash = f
            .store
            .upsert_folder("a", &remote("Trash", Some(FolderRole::Trash)))?;
        let op = Operation::Trash {
            to_folder_id: Some(trash),
        };
        f.queue.enqueue_op(id, op)?;
        f.queue.enqueue_op(id, op)?;
        f.queue.drain().await?;
        assert_eq!(f.store.pending_ops("a")?[0].retry_count, 1);
        f.store.write_db()?.execute(
            "UPDATE pending_ops SET retry_count=1146,next_retry_at=NULL WHERE message_id=?1",
            [id],
        )?;
        f.server.fail_refresh.store(true, Ordering::Relaxed);
        f.queue.drain().await?;
        assert_eq!(f.store.pending_ops("a")?.len(), 2);
        assert!(f.store.message(id)?.is_some());
        f.queue.on_network_online()?;
        f.queue.drain().await?;
        assert!(f.store.pending_ops("a")?.is_empty());
        assert!(f.store.message(id)?.is_none());
        assert_eq!(f.store.message_detail(sent)?.unwrap().1[0].folder, "Sent");
        assert!(f.server.attempts.lock().unwrap().is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn empty_folder_waits_for_pending_moves_in_both_directions() -> StoreResult<()> {
        let f = Fixture::new()?;
        let id = f.message(1, false)?;
        f.queue.enqueue_op(
            id,
            Operation::Move {
                to_folder_id: f.target,
            },
        )?;
        assert!(f.queue.empty_folder(f.target).await.is_err());
        assert!(f.queue.empty_folder(f.inbox).await.is_err());
        assert_eq!(f.store.pending_ops("a")?.len(), 1);
        assert_eq!(f.server.state.lock().unwrap().len(), 1);
        f.server.online.store(true, Ordering::Relaxed);
        f.queue.drain().await?;
        f.queue.empty_folder(f.target).await?;
        assert!(f.server.state.lock().unwrap().is_empty());
        assert!(f.store.message(id)?.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn empty_folder_rejects_reused_ids_and_concurrent_moves() -> StoreResult<()> {
        let f = Fixture::new()?;
        let id = f.message(1, false)?;
        let mut old = f.store.folder(f.inbox)?.unwrap();
        old.remote_name = "OldTrash".into();
        let snapshot = FolderSnapshot::Imap {
            validity: 1,
            uids: vec![1],
        };
        assert!(
            f.queue
                .empty_folder_checked(f.inbox, Some((&old, &snapshot)))
                .await
                .is_err()
        );
        let runtime = f.store.runtime("a");
        let _emptying = runtime.emptying.write().await;
        assert!(
            f.queue
                .enqueue_op(
                    id,
                    Operation::Move {
                        to_folder_id: f.target
                    }
                )
                .is_err()
        );
        assert!(f.store.pending_ops("a")?.is_empty());
        assert_eq!(f.server.state.lock().unwrap().len(), 1);
        Ok(())
    }

    #[tokio::test]
    async fn empty_folder_changes_local_membership_only_after_server_success() -> StoreResult<()> {
        let f = Fixture::new()?;
        let id = f.message(1, false)?;
        f.server.fail_empty.store(true, Ordering::Relaxed);
        assert!(f.queue.empty_folder(f.inbox).await.is_err());
        assert!(f.store.message(id)?.is_some());
        assert!(f.store.pending_ops("a")?.is_empty());
        f.server.fail_empty.store(false, Ordering::Relaxed);
        f.queue.empty_folder(f.inbox).await?;
        assert!(f.store.message(id)?.is_none());
        assert_eq!(f.store.folder(f.inbox)?.unwrap().total_count, 0);
        Ok(())
    }
}
