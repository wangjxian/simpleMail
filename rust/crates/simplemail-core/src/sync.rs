use std::{
    collections::{HashMap, HashSet, hash_map::RandomState},
    hash::BuildHasher,
    sync::{Arc, Mutex},
    time::Duration,
};

use rusqlite::params;
use serde::{Deserialize, Serialize};
use tokio::{sync::watch, time::Instant};

use crate::{
    provider::{
        EventSink, FolderRole, GMAIL_ARCHIVE, GMAIL_METADATA_BATCH_SIZE, GmailMessage, IdleEvent,
        MAX_GMAIL_RETRY_AFTER, MailEvent, MailProvider, ProviderError, ProviderResult,
        REMOTE_SEARCH_LIMIT, REMOTE_SEARCH_TIMEOUT, RemoteFolder, RemoteSearchHits,
        RemoteSearchKnown, SyncStatus, backoff, cancelled,
    },
    queue::{QueueProcessor, confirmed_relocations, update_relocated},
    store::{
        Account, CachedFolder, MailStore, MessageSummary, StoreResult, folder_by_id,
        folder_by_remote, gmail_bootstrap_key, now, one, prune_unlinked_gmail, recount_account,
        rows, upsert_folder, upsert_gmail, upsert_imap, write_setting,
    },
};

pub const SYNC_WINDOW: usize = 200;

#[derive(Default)]
pub struct RemoteSearchResult {
    pub matches: Vec<MessageSummary>,
    pub has_more: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct IdleConfig {
    pub refresh_interval: Duration,
    pub folder_sync_interval: Duration,
    pub retry_base: Duration,
    pub retry_max: Duration,
}

impl Default for IdleConfig {
    fn default() -> Self {
        Self {
            refresh_interval: Duration::from_secs(540),
            folder_sync_interval: Duration::from_secs(300),
            retry_base: Duration::from_secs(2),
            retry_max: Duration::from_secs(300),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct PollConfig {
    pub interval: Duration,
    pub retry_base: Duration,
    pub retry_max: Duration,
}

impl Default for PollConfig {
    fn default() -> Self {
        let interval = Duration::from_secs(60);
        Self {
            interval,
            retry_base: IdleConfig::default().retry_base,
            // A healthy account polls every minute, so a failed one should not wait longer than that
            // to recover. Gmail's own Retry-After still extends the wait when it rate limits.
            retry_max: interval,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SyncReport {
    pub folder_ids: Vec<i64>,
    pub new_message_ids: Vec<i64>,
}

#[derive(Default)]
struct AccountControl {
    cancel: Mutex<Option<watch::Sender<bool>>>,
    gmail_retry_at: Mutex<Option<Instant>>,
}

#[derive(Deserialize, Serialize)]
struct GmailBootstrap {
    history_id: String,
    completed: HashMap<String, Option<i64>>,
}

pub struct SyncCoordinator {
    store: Arc<MailStore>,
    events: Arc<dyn EventSink>,
    controls: Mutex<HashMap<String, Arc<AccountControl>>>,
    gmail_retry: (Duration, Duration),
}

fn storage<T>(result: StoreResult<T>) -> ProviderResult<T> {
    result.map_err(|e| ProviderError::Other(e.to_string()))
}

impl SyncCoordinator {
    pub fn new(store: Arc<MailStore>, events: Arc<dyn EventSink>) -> Self {
        Self {
            store,
            events,
            controls: Mutex::new(HashMap::new()),
            gmail_retry: (Duration::from_secs(2), Duration::from_secs(30)),
        }
    }

    pub fn with_gmail_retry(mut self, base: Duration, max: Duration) -> Self {
        self.gmail_retry = (base, max);
        self
    }

    pub fn on_network_online(&self, account_id: &str) -> StoreResult<()> {
        self.store.on_network_online(account_id)
    }

    fn control(&self, id: &str) -> Arc<AccountControl> {
        self.controls
            .lock()
            .expect("sync control lock poisoned")
            .entry(id.to_owned())
            .or_default()
            .clone()
    }

    pub fn remove_account_control(&self, id: &str) {
        self.controls.lock().unwrap().remove(id);
    }

    pub fn cancel(&self, id: &str) {
        if let Some(cancel) = self
            .control(id)
            .cancel
            .lock()
            .expect("sync control lock poisoned")
            .as_ref()
        {
            cancel.send_replace(true);
        }
    }

    pub fn set_paused(&self, id: &str, paused: bool) -> StoreResult<()> {
        self.store.set_sync_paused(id, paused)?;
        if paused {
            self.cancel(id);
            self.status(id, SyncStatus::Paused);
        }
        Ok(())
    }

    fn register(&self, id: &str) -> (watch::Sender<bool>, watch::Receiver<bool>) {
        let (tx, rx) = watch::channel(false);
        if let Some(previous) = self
            .control(id)
            .cancel
            .lock()
            .expect("sync control lock poisoned")
            .replace(tx.clone())
        {
            previous.send_replace(true);
        }
        (tx, rx)
    }

    fn account(&self, id: &str) -> ProviderResult<Account> {
        storage(self.store.account(id))?
            .ok_or_else(|| ProviderError::Permanent("account removed".into()))
    }

    fn status(&self, account: &str, status: SyncStatus) {
        self.events.emit(MailEvent::SyncStatusChanged {
            account_id: account.into(),
            status,
        });
    }

    fn report_error(&self, account: &str, error: &ProviderError) {
        if let ProviderError::AuthExpired(message) = error {
            self.events.emit(MailEvent::AccountAuthError {
                account_id: account.into(),
                message: message.clone(),
            });
            self.status(account, SyncStatus::AuthRequired);
        } else {
            self.status(account, SyncStatus::BackingOff);
        }
    }

    fn emit_report(&self, account: &Account, report: &SyncReport) {
        if !report.folder_ids.is_empty() {
            self.events.emit(MailEvent::MessagesUpdated {
                account_id: account.id.clone(),
                folder_ids: report.folder_ids.clone(),
            });
        }
        if account.initial_sync_done_at.is_some() && !report.new_message_ids.is_empty() {
            self.events.emit(MailEvent::NewMessages {
                account_id: account.id.clone(),
                message_ids: report.new_message_ids.clone(),
            });
        }
    }

    pub async fn sync_account(
        &self,
        id: &str,
        provider: &dyn MailProvider,
    ) -> ProviderResult<SyncReport> {
        let account = self.account(id)?;
        if account.sync_paused {
            self.status(id, SyncStatus::Paused);
            return Ok(SyncReport::default());
        }
        self.status(id, SyncStatus::Syncing);
        let result = if account.transport == "gmail_api" {
            let runtime = self.store.runtime(id);
            let _serial = runtime.gate.write().await;
            self.sync_gmail(&self.account(id)?, provider).await
        } else {
            self.sync_imap(&account, provider).await
        };
        match &result {
            Ok(report) => {
                if account.transport == "gmail_api" {
                    self.emit_report(&account, report);
                }
                self.status(id, SyncStatus::Idle);
            }
            Err(error) => {
                if account.transport == "gmail_api" {
                    eprintln!("Gmail sync failed: {error}");
                }
                self.report_error(id, error);
            }
        }
        result
    }

    async fn sync_folders(
        &self,
        account: &Account,
        provider: &dyn MailProvider,
    ) -> ProviderResult<Vec<CachedFolder>> {
        let mut remote = provider.list_folders().await?;
        if account.transport == "gmail_api" {
            remote.push(RemoteFolder {
                remote_name: GMAIL_ARCHIVE.into(),
                display_name: "Archive".into(),
                role: Some(FolderRole::Archive),
                delimiter: None,
            });
        }
        storage(self.store.reconcile_folders(&account.id, &remote))?;
        self.events.emit(MailEvent::FoldersUpdated {
            account_id: account.id.clone(),
        });
        storage(self.store.folders(&account.id))
    }

    pub async fn search_remote(
        &self,
        id: &str,
        provider: &dyn MailProvider,
        query: &str,
    ) -> ProviderResult<RemoteSearchResult> {
        let account = self.account(id)?;
        if account.sync_paused {
            return Ok(RemoteSearchResult::default());
        }
        let known = storage(self.remote_search_known(&account))?;
        let deadline = Instant::now() + REMOTE_SEARCH_TIMEOUT;
        let timed_out = |_| ProviderError::Transient("Remote search timed out".into());
        let (page, gmail_folders) = tokio::time::timeout_at(deadline, async {
            let page = provider
                .search_remote(query, Arc::new(known), REMOTE_SEARCH_LIMIT)
                .await?;
            let mut discovered = Vec::new();
            if let RemoteSearchHits::Gmail(messages) = &page.hits
                && !messages.is_empty()
            {
                let folders = storage(self.store.folders(id))?;
                let known: HashSet<_> = folders.iter().map(|f| f.remote_name.as_str()).collect();
                if messages.iter().flat_map(|m| &m.labels).any(|label| {
                    label != "UNREAD"
                        && !label.starts_with("CATEGORY_")
                        && !known.contains(label.as_str())
                }) {
                    discovered = provider.list_folders().await?;
                }
                if !known.contains(GMAIL_ARCHIVE) {
                    discovered.push(RemoteFolder {
                        remote_name: GMAIL_ARCHIVE.into(),
                        display_name: "Archive".into(),
                        role: Some(FolderRole::Archive),
                        delimiter: None,
                    });
                }
            }
            Ok::<_, ProviderError>((page, discovered))
        })
        .await
        .map_err(timed_out)??;

        let empty = match &page.hits {
            RemoteSearchHits::Gmail(messages) => messages.is_empty(),
            RemoteSearchHits::Imap(mailboxes) => mailboxes.is_empty(),
        };
        if empty {
            return Ok(RemoteSearchResult {
                has_more: page.has_more,
                ..Default::default()
            });
        }
        let runtime = self.store.runtime(id);
        let serial = tokio::time::timeout_at(deadline, runtime.gate.write())
            .await
            .map_err(timed_out)?;
        if self.account(id)?.sync_paused {
            return Ok(RemoteSearchResult::default());
        }
        let (ids, folder_ids, folders_changed, stale_epoch) = storage(self.store.write(|db| {
            let mut ids = Vec::new();
            let mut folder_ids = Vec::new();
            let mut folders_changed = false;
            let mut stale_epoch = false;
            match page.hits {
                RemoteSearchHits::Gmail(messages) => {
                    folders_changed = !gmail_folders.is_empty();
                    for folder in &gmail_folders {
                        upsert_folder(db, id, folder)?;
                    }
                    for message in &messages {
                        if one(db, "SELECT id FROM messages WHERE account_id=?1 AND gmail_id=?2",
                            params![id, message.id], |r| r.get::<_, i64>(0))?.is_none()
                        {
                            ids.push(upsert_gmail(db, id, message)?.0);
                        }
                    }
                    if !ids.is_empty() {
                        folder_ids = rows(db, "SELECT id FROM folders WHERE account_id=?1", [id], |r| r.get(0))?;
                    }
                }
                RemoteSearchHits::Imap(mailboxes) => {
                    for hits in mailboxes {
                        let current = folder_by_remote(db, id, &hits.folder.remote_name)?;
                        if current.as_ref().is_some_and(|folder| {
                            folder.uid_validity != Some(hits.uid_validity)
                                && (folder.uid_validity.is_some() || folder.total_count > 0)
                        }) {
                            stale_epoch = true;
                            continue;
                        }
                        let folder_id = if let Some(folder) = current {
                            folder.id
                        } else {
                            folders_changed = true;
                            upsert_folder(db, id, &hits.folder)?
                        };
                        db.execute("UPDATE folders SET uid_validity=?2 WHERE id=?1 AND uid_validity IS NULL",
                            params![folder_id, hits.uid_validity])?;
                        let folder = folder_by_id(db, folder_id)?.ok_or("IMAP mailbox no longer exists")?;
                        let before = ids.len();
                        for (uid, message) in &hits.messages {
                            if one(db, "SELECT message_id FROM message_folders WHERE folder_id=?1 AND uid=?2",
                                params![folder_id, uid], |r| r.get::<_, i64>(0))?.is_none()
                                && let (message_id, true) = upsert_imap(db, &folder, *uid, message)?
                            {
                                ids.push(message_id);
                            }
                        }
                        if ids.len() != before { folder_ids.push(folder_id); }
                    }
                }
            }
            if !ids.is_empty() { recount_account(db, id)?; }
            Ok((ids, folder_ids, folders_changed, stale_epoch))
        }))?;
        drop(serial);
        if folders_changed {
            self.events.emit(MailEvent::FoldersUpdated {
                account_id: id.into(),
            });
        }
        if stale_epoch && ids.is_empty() {
            return Err(ProviderError::Transient(
                "An IMAP mailbox changed during remote search. Try again after sync.".into(),
            ));
        }
        if !folder_ids.is_empty() {
            self.events.emit(MailEvent::MessagesUpdated {
                account_id: id.into(),
                folder_ids,
            });
        }
        let mut matches = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(summary) = storage(self.store.message_summary(id))? {
                matches.push(summary);
            }
        }
        Ok(RemoteSearchResult {
            matches,
            has_more: page.has_more || stale_epoch,
        })
    }

    fn remote_search_known(&self, account: &Account) -> StoreResult<RemoteSearchKnown> {
        let db = self.store.read_db()?;
        let mut known = RemoteSearchKnown::default();
        if account.transport == "gmail_api" {
            known.gmail_ids = rows(
                &db,
                "SELECT gmail_id FROM messages WHERE account_id=?1 AND gmail_id IS NOT NULL",
                [&account.id],
                |r| r.get(0),
            )?
            .into_iter()
            .collect();
        } else {
            let mut stmt = db.prepare_cached(
                "SELECT f.remote_name,f.uid_validity,mf.uid FROM folders f
                JOIN message_folders mf ON mf.folder_id=f.id WHERE f.account_id=?1
                AND f.uid_validity IS NOT NULL AND mf.uid IS NOT NULL",
            )?;
            for row in stmt.query_map([&account.id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, u32>(1)?,
                    r.get::<_, u32>(2)?,
                ))
            })? {
                let (folder, epoch, uid) = row?;
                known
                    .imap_uids
                    .entry(folder)
                    .or_insert_with(|| (epoch, HashSet::new()))
                    .1
                    .insert(uid);
            }
        }
        Ok(known)
    }

    async fn sync_imap(
        &self,
        account: &Account,
        provider: &dyn MailProvider,
    ) -> ProviderResult<SyncReport> {
        let runtime = self.store.runtime(&account.id);
        let folders = {
            let _serial = runtime.gate.write().await;
            self.sync_folders(account, provider).await?
        };
        let mut report = SyncReport::default();
        for folder in &folders {
            let partial = self.sync_folder(&account.id, folder.id, provider).await?;
            report.folder_ids.extend(partial.folder_ids);
            report.new_message_ids.extend(partial.new_message_ids);
        }
        if !self.account(&account.id)?.sync_paused && account.initial_sync_done_at.is_none() {
            storage(
                self.store
                    .set_initial_sync_done_at(&account.id, Some(now())),
            )?;
        }
        Ok(report)
    }

    pub async fn sync_folder(
        &self,
        account_id: &str,
        folder_id: i64,
        provider: &dyn MailProvider,
    ) -> ProviderResult<SyncReport> {
        let runtime = self.store.runtime(account_id);
        let _serial = runtime.gate.write().await;
        let account = self.account(account_id)?;
        if account.sync_paused {
            return Ok(SyncReport::default());
        }
        let folder =
            storage(self.store.folder(folder_id))?.filter(|folder| folder.account_id == account_id);
        let Some(folder) = folder else {
            return Ok(SyncReport::default());
        };
        if account.transport == "gmail_api" {
            let report = self.sync_gmail(&account, provider).await?;
            self.emit_report(&account, &report);
            return Ok(report);
        }
        self.imap_folder(&account, provider, &folder).await
    }

    async fn imap_folder(
        &self,
        account: &Account,
        provider: &dyn MailProvider,
        folder: &CachedFolder,
    ) -> ProviderResult<SyncReport> {
        let delta = match provider
            .sync_folder_imap(&folder.remote_name, folder.cursor())
            .await
        {
            Ok(delta) => delta,
            Err(ProviderError::MailboxUnavailable(error) | ProviderError::Permanent(error)) => {
                eprintln!("Skipping IMAP sync for folder {}: {error}", folder.id);
                return Ok(SyncReport::default());
            }
            Err(error) => return Err(error),
        };
        let mut arrivals = storage(self.store.apply_imap_delta(folder, &delta))?;
        let mut folder = folder.clone();
        folder.uid_validity = delta.cursor.uid_validity;
        let unresolved = storage((|| {
            let db = self.store.read_db()?;
            confirmed_relocations(&db, &folder)
        })())?;
        if account.initial_sync_done_at.is_none() {
            arrivals.clear();
        }
        let report = SyncReport {
            folder_ids: vec![folder.id],
            new_message_ids: arrivals,
        };
        for (id, rfc) in unresolved {
            match provider.relocate_message(&folder.remote_name, &rfc).await {
                Ok(Some(uid)) => {
                    if let Err(error) = self
                        .store
                        .write(|db| update_relocated(db, &folder, id, uid))
                    {
                        eprintln!("Could not reconcile IMAP message {id}: {error}");
                    }
                }
                Ok(None) => {}
                Err(error @ ProviderError::AuthExpired(_)) => return Err(error),
                Err(error) => eprintln!("Skipping relocation for IMAP message {id}: {error}"),
            }
        }
        self.emit_report(account, &report);
        Ok(report)
    }

    async fn sync_gmail(
        &self,
        account: &Account,
        provider: &dyn MailProvider,
    ) -> ProviderResult<SyncReport> {
        let control = self.control(&account.id);
        if let Some(delay) = control
            .gmail_retry_at
            .lock()
            .unwrap()
            .and_then(|until| until.checked_duration_since(Instant::now()))
            .filter(|delay| !delay.is_zero())
        {
            return Err(ProviderError::RateLimited(delay));
        }
        match self.sync_gmail_once(account, provider).await {
            Err(ProviderError::RateLimited(delay)) => {
                let delay = delay.min(MAX_GMAIL_RETRY_AFTER);
                *control.gmail_retry_at.lock().unwrap() = Instant::now().checked_add(delay);
                Err(ProviderError::RateLimited(delay))
            }
            result => result,
        }
    }

    async fn sync_gmail_once(
        &self,
        account: &Account,
        provider: &dyn MailProvider,
    ) -> ProviderResult<SyncReport> {
        let bootstrap_key = gmail_bootstrap_key(&account.id);
        let bootstrap: Option<GmailBootstrap> = storage(self.store.setting(&bootstrap_key))?;
        if bootstrap.is_none()
            && let Some(start) = &account.gmail_history_id
        {
            match provider.list_history(start).await {
                Ok(history) => {
                    let deleted: HashSet<_> = history.deleted.into_iter().collect();
                    let added: HashSet<_> = history.added.into_iter().collect();
                    let ids: Vec<_> = added
                        .iter()
                        .cloned()
                        .chain(history.labels_changed)
                        .collect::<HashSet<_>>()
                        .into_iter()
                        .filter(|id| !deleted.contains(id))
                        .collect();
                    let (messages, gone) =
                        metadata(provider, &ids, self.gmail_retry, |_, _| Ok(())).await?;
                    let folders = storage(self.store.folders(&account.id))?;
                    let known: HashSet<_> =
                        folders.iter().map(|f| f.remote_name.as_str()).collect();
                    let folders = if messages.iter().flat_map(|m| &m.labels).any(|f| {
                        !matches!(
                            f.as_str(),
                            "UNREAD"
                                | "CATEGORY_PERSONAL"
                                | "CATEGORY_SOCIAL"
                                | "CATEGORY_PROMOTIONS"
                                | "CATEGORY_UPDATES"
                                | "CATEGORY_FORUMS"
                        ) && !known.contains(f.as_str())
                    }) {
                        self.sync_folders(account, provider).await?
                    } else {
                        folders
                    };
                    let arrivals = storage(self.store.write(|db| {
                        for id in deleted.iter().chain(&gone) {
                            db.execute(
                                "DELETE FROM messages WHERE account_id=?1 AND gmail_id=?2",
                                params![account.id, id],
                            )?;
                        }
                        let mut arrivals = Vec::new();
                        for message in &messages {
                            let (id, inserted) = upsert_gmail(db, &account.id, message)?;
                            if account.initial_sync_done_at.is_some()
                                && inserted
                                && added.contains(&message.id)
                                && message.labels.iter().any(|label| label == "INBOX")
                            {
                                arrivals.push(id);
                            }
                        }
                        db.execute(
                            "UPDATE accounts SET gmail_history_id=?2 WHERE id=?1",
                            params![account.id, history.history_id],
                        )?;
                        recount_account(db, &account.id)?;
                        Ok(arrivals)
                    }))?;
                    return Ok(SyncReport {
                        folder_ids: folders.iter().map(|f| f.id).collect(),
                        new_message_ids: arrivals,
                    });
                }
                Err(ProviderError::HistoryExpired) => {}
                Err(error) => return Err(error),
            }
        }
        let mut bootstrap = match bootstrap {
            Some(bootstrap) => bootstrap,
            None => {
                let bootstrap = GmailBootstrap {
                    history_id: provider.gmail_profile().await?.history_id,
                    completed: HashMap::new(),
                };
                storage(self.store.set_setting(&bootstrap_key, &bootstrap))?;
                bootstrap
            }
        };
        let mut folders = self.sync_folders(account, provider).await?;
        folders.sort_by_key(|folder| match folder.role.as_deref() {
            Some("inbox") => 0,
            Some("sent") => 1,
            _ => 2,
        });
        let mut windows = Vec::new();
        let mut scheduled = HashSet::new();
        let mut ids = Vec::new();
        let mut missing = HashSet::new();
        for folder in &folders {
            if folder.remote_name == "UNREAD" {
                continue;
            }
            if self.account(&account.id)?.sync_paused {
                return Ok(SyncReport::default());
            }
            let recent = match provider
                .list_message_ids(&folder.remote_name, SYNC_WINDOW)
                .await
            {
                Ok(ids) => ids,
                Err(ProviderError::MailboxUnavailable(_)) => {
                    storage(self.store.delete_folder(folder.id))?;
                    missing.insert(folder.id);
                    continue;
                }
                Err(error) => return Err(error),
            };
            ids.extend(
                recent
                    .iter()
                    .filter(|id| scheduled.insert((*id).clone()))
                    .cloned(),
            );
            windows.push((folder.id, recent));
        }
        if !missing.is_empty() {
            self.events.emit(MailEvent::FoldersUpdated {
                account_id: account.id.clone(),
            });
        }
        let folder_ids: Vec<_> = folders
            .iter()
            .filter(|folder| !missing.contains(&folder.id))
            .map(|folder| folder.id)
            .collect();
        ids.retain(|id| !bootstrap.completed.contains_key(id));
        let mut persisted_batches = 0usize;
        let mut unannounced = false;
        let announce_progress = || {
            self.events.emit(MailEvent::MessagesUpdated {
                account_id: account.id.clone(),
                folder_ids: folder_ids.clone(),
            });
        };
        for chunk in ids.chunks(GMAIL_METADATA_BATCH_SIZE) {
            let result = metadata(provider, chunk, self.gmail_retry, |messages, gone| {
                if messages.is_empty() && gone.is_empty() {
                    return Ok(());
                }
                bootstrap.completed.extend(
                    messages
                        .iter()
                        .map(|message| (message.id.clone(), Some(message.metadata.received_at))),
                );
                bootstrap
                    .completed
                    .extend(gone.iter().cloned().map(|id| (id, None)));
                storage(self.store.write(|db| {
                    for id in gone {
                        db.execute(
                            "DELETE FROM messages WHERE account_id=?1 AND gmail_id=?2
                            AND id NOT IN (SELECT message_id FROM pending_ops)",
                            params![account.id, id],
                        )?;
                    }
                    for message in messages {
                        upsert_gmail(db, &account.id, message)?;
                    }
                    write_setting(db, &bootstrap_key, &bootstrap)?;
                    recount_account(db, &account.id)
                }))?;
                unannounced = !persisted_batches.is_multiple_of(5);
                if !unannounced {
                    announce_progress();
                }
                persisted_batches += 1;
                Ok(())
            })
            .await;
            if let Err(error) = result {
                if unannounced {
                    announce_progress();
                }
                return Err(error);
            }
        }
        storage(self.store.write(|db| {
            for (folder, ids) in &windows {
                let oldest = if ids.len() < SYNC_WINDOW { Some(i64::MIN) }
                    else { ids.last().and_then(|id| bootstrap.completed.get(id).copied().flatten()).filter(|time| *time > 0) };
                if let Some(oldest) = oldest {
                    let expected: HashSet<_> = ids.iter().map(String::as_str).collect();
                    let cached = rows(db, "SELECT m.id,m.gmail_id FROM messages m
                        JOIN message_folders mf ON mf.message_id=m.id WHERE mf.folder_id=?1 AND m.received_at>?2
                        AND m.id NOT IN (SELECT message_id FROM pending_ops)", params![folder,oldest],
                        |r| Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?)))?;
                    for (local, remote) in cached {
                        if !expected.contains(remote.as_str()) && !matches!(bootstrap.completed.get(&remote), Some(Some(_))) {
                            db.execute("DELETE FROM message_folders WHERE message_id=?1 AND folder_id=?2", params![local,folder])?;
                        }
                    }
                }
            }
            prune_unlinked_gmail(db, &account.id)?;
            db.execute("UPDATE accounts SET gmail_history_id=?2,initial_sync_done_at=COALESCE(initial_sync_done_at,?3)
                WHERE id=?1", params![account.id,bootstrap.history_id,now()])?;
            db.execute("DELETE FROM settings WHERE key=?1", [&bootstrap_key])?;
            recount_account(db,&account.id)
        }))?;
        Ok(SyncReport {
            folder_ids,
            new_message_ids: vec![],
        })
    }

    pub async fn run_gmail(
        &self,
        id: &str,
        provider: &dyn MailProvider,
        config: PollConfig,
    ) -> ProviderResult<()> {
        let (_keep_alive, cancel) = self.register(id);
        self.run_gmail_until(id, provider, config, cancel).await
    }

    pub async fn run_gmail_until(
        &self,
        id: &str,
        provider: &dyn MailProvider,
        config: PollConfig,
        mut cancel: watch::Receiver<bool>,
    ) -> ProviderResult<()> {
        let mut network = self.store.runtime(id).network.subscribe();
        let mut failures: u32 = 0;
        while !*cancel.borrow() && !self.account(id)?.sync_paused {
            let result = tokio::select! {
                _ = cancelled(&mut cancel) => return Ok(()),
                result = self.sync_account(id,provider) => result,
            };
            let delay = match result {
                Ok(_) => {
                    failures = 0;
                    config.interval
                }
                Err(error @ ProviderError::AuthExpired(_)) => return Err(error),
                Err(error) => {
                    failures = failures.saturating_add(1);
                    let delay = backoff(config.retry_base, config.retry_max, failures);
                    match error {
                        ProviderError::RateLimited(retry_after) => {
                            delay.max(retry_after.min(MAX_GMAIL_RETRY_AFTER))
                        }
                        _ => delay,
                    }
                }
            };
            tokio::select! {
                _ = cancelled(&mut cancel) => break,
                _ = tokio::time::sleep(delay) => {},
                _ = network.changed() => { failures = 0; },
            }
        }
        Ok(())
    }

    pub async fn run_imap_idle(
        &self,
        id: &str,
        provider: &dyn MailProvider,
        queue: Option<&QueueProcessor>,
        config: IdleConfig,
    ) -> ProviderResult<()> {
        let (_keep_alive, cancel) = self.register(id);
        self.run_imap_idle_until(id, provider, queue, config, cancel)
            .await
    }

    pub async fn run_imap_idle_until(
        &self,
        id: &str,
        provider: &dyn MailProvider,
        queue: Option<&QueueProcessor>,
        config: IdleConfig,
        mut cancel: watch::Receiver<bool>,
    ) -> ProviderResult<()> {
        let mut network = self.store.runtime(id).network.subscribe();
        let mut failures: u32 = 0;
        let mut full_at = Instant::now();
        let mut idle_supported = true;
        while !*cancel.borrow() && !self.account(id)?.sync_paused {
            if network.has_changed().unwrap_or(false) {
                network.borrow_and_update();
                failures = 0;
                full_at = Instant::now();
            }
            if let Some(queue) = queue {
                // Let pending work use the connection before starting a potentially long folder pass.
                let result = tokio::select! {
                    _ = cancelled(&mut cancel) => break,
                    result = queue.drain() => result,
                };
                if let Err(error) = result {
                    self.report_error(id, &ProviderError::Other(error.to_string()));
                }
            }
            let full = Instant::now() >= full_at;
            let result = if full {
                tokio::select! {
                    _ = cancelled(&mut cancel) => break,
                    result = self.sync_account(id,provider) => result.map(|_| ()),
                }
            } else {
                let refresh = config
                    .refresh_interval
                    .min(full_at.saturating_duration_since(Instant::now()));
                let event = if idle_supported {
                    provider.idle_once(refresh, cancel.clone()).await
                } else {
                    tokio::select! {
                        _ = cancelled(&mut cancel) => break,
                        _ = tokio::time::sleep(refresh) => Ok(IdleEvent::Timeout),
                        _ = network.changed() => {
                            failures = 0;
                            full_at = Instant::now();
                            continue;
                        }
                    }
                };
                match event {
                    Ok(IdleEvent::Cancelled) => break,
                    Ok(IdleEvent::Unsupported) => {
                        idle_supported = false;
                        continue;
                    }
                    Ok(IdleEvent::Timeout) if Instant::now() >= full_at => continue,
                    Ok(IdleEvent::Changed | IdleEvent::Timeout) => {
                        if let Some(inbox) =
                            storage(self.store.folder_by_role(id, FolderRole::Inbox))?
                        {
                            tokio::select! {
                                _ = cancelled(&mut cancel) => break,
                                result = self.sync_folder(id,inbox.id,provider) => result.map(|_| ()),
                            }
                        } else {
                            Ok(())
                        }
                    }
                    Err(error) => Err(error),
                }
            };
            match result {
                Ok(()) => {
                    failures = 0;
                    if full {
                        full_at = Instant::now() + config.folder_sync_interval;
                    }
                }
                Err(error) => {
                    if !full {
                        self.report_error(id, &error);
                    }
                    if matches!(error, ProviderError::AuthExpired(_)) {
                        return Err(error);
                    }
                    failures = failures.saturating_add(1);
                    full_at = Instant::now();
                    tokio::select! {
                        _ = cancelled(&mut cancel) => break,
                        _ = tokio::time::sleep(backoff(config.retry_base,config.retry_max,failures)) => {},
                        _ = network.changed() => { failures = 0; },
                    }
                }
            }
        }
        Ok(())
    }
}

async fn metadata(
    provider: &dyn MailProvider,
    ids: &[String],
    retry: (Duration, Duration),
    mut persist: impl FnMut(&[GmailMessage], &[String]) -> ProviderResult<()>,
) -> ProviderResult<(Vec<GmailMessage>, Vec<String>)> {
    let mut remaining: HashSet<_> = ids.iter().cloned().collect();
    let mut messages = Vec::new();
    let mut gone = Vec::new();
    for attempt in 1..=3 {
        if remaining.is_empty() {
            return Ok((messages, gone));
        }
        let request: Vec<_> = remaining.iter().cloned().collect();
        let mut last_error = None;
        let mut hard_error = None;
        let mut rate_delay = None;
        match provider.batch_get_metadata(&request).await {
            Ok(results) => {
                let mut fetched = Vec::new();
                let mut deleted = Vec::new();
                for (id, result) in results {
                    match result {
                        Ok(message) => {
                            if remaining.remove(&id) {
                                fetched.push(message);
                            }
                        }
                        Err(ProviderError::Permanent(_)) => {
                            if remaining.remove(&id) {
                                deleted.push(id);
                            }
                        }
                        Err(error @ ProviderError::Transient(_)) => last_error = Some(error),
                        Err(ProviderError::RateLimited(delay)) => {
                            rate_delay = Some(
                                rate_delay.map_or(delay, |current: Duration| current.max(delay)),
                            );
                        }
                        Err(error @ ProviderError::AuthExpired(_)) => hard_error = Some(error),
                        Err(error) => {
                            hard_error.get_or_insert(error);
                        }
                    }
                }
                persist(&fetched, &deleted)?;
                messages.extend(fetched);
                gone.extend(deleted);
            }
            Err(error @ ProviderError::Transient(_)) => last_error = Some(error),
            Err(error) => return Err(error),
        }
        if let Some(error) = hard_error {
            return Err(error);
        }
        if let Some(delay) = rate_delay {
            return Err(ProviderError::RateLimited(delay));
        }
        if remaining.is_empty() {
            return Ok((messages, gone));
        }
        if attempt == 3 {
            return Err(last_error.unwrap_or_else(|| {
                ProviderError::Transient(
                    "Gmail metadata response omitted requested messages".into(),
                )
            }));
        }
        let delay = backoff(retry.0, retry.1, attempt);
        let jitter = RandomState::new().hash_one(attempt) % 251;
        tokio::time::sleep(delay.mul_f64(1.0 + jitter as f64 / 1000.0).min(retry.1)).await;
    }
    unreachable!()
}
