use std::{
    collections::{HashMap, HashSet, hash_map::RandomState},
    hash::BuildHasher,
    sync::{Arc, Mutex},
    time::Duration,
};

use rusqlite::params;
use tokio::{sync::watch, time::Instant};

use crate::{
    provider::{
        EventSink, FolderRole, GMAIL_ARCHIVE, GmailMessage, IdleEvent, MailEvent, MailProvider,
        ProviderError, ProviderResult, RemoteFolder, SyncStatus, backoff, cancelled,
    },
    queue::{QueueProcessor, confirmed_relocations, update_relocated},
    store::{
        Account, CachedFolder, MailStore, StoreResult, now, prune_unlinked_gmail, recount_account,
        rows, upsert_gmail,
    },
};

pub const SYNC_WINDOW: usize = 200;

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
        let idle = IdleConfig::default();
        Self {
            interval: Duration::from_secs(60),
            retry_base: idle.retry_base,
            retry_max: idle.retry_max,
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
            Err(error) => self.report_error(id, error),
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
        if let Some(start) = &account.gmail_history_id {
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
        let profile = provider.gmail_profile().await?;
        let folders = self.sync_folders(account, provider).await?;
        let mut windows = Vec::new();
        let mut ids = HashSet::new();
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
            ids.extend(recent.iter().cloned());
            windows.push((folder.id, recent));
        }
        if !missing.is_empty() {
            self.events.emit(MailEvent::FoldersUpdated {
                account_id: account.id.clone(),
            });
        }
        let mut ids: Vec<_> = ids.into_iter().collect();
        ids.sort_unstable();
        let mut times = HashMap::new();
        for chunk in ids.chunks(50) {
            let (messages, _) = metadata(provider, chunk, self.gmail_retry, |messages, gone| {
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
                    recount_account(db, &account.id)
                }))
            })
            .await?;
            times.extend(messages.into_iter().map(|m| (m.id, m.metadata.received_at)));
        }
        storage(self.store.write(|db| {
            for (folder, ids) in &windows {
                let oldest = if ids.len() < SYNC_WINDOW { Some(i64::MIN) }
                    else { ids.last().and_then(|id| times.get(id.as_str()).copied()).filter(|time| *time > 0) };
                if let Some(oldest) = oldest {
                    let expected: HashSet<_> = ids.iter().map(String::as_str).collect();
                    let cached = rows(db, "SELECT m.id,m.gmail_id FROM messages m
                        JOIN message_folders mf ON mf.message_id=m.id WHERE mf.folder_id=?1 AND m.received_at>?2
                        AND m.id NOT IN (SELECT message_id FROM pending_ops)", params![folder,oldest],
                        |r| Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?)))?;
                    for (local, remote) in cached {
                        if !expected.contains(remote.as_str()) && !times.contains_key(remote.as_str()) {
                            db.execute("DELETE FROM message_folders WHERE message_id=?1 AND folder_id=?2", params![local,folder])?;
                        }
                    }
                }
            }
            prune_unlinked_gmail(db, &account.id)?;
            db.execute("UPDATE accounts SET gmail_history_id=?2,initial_sync_done_at=COALESCE(initial_sync_done_at,?3)
                WHERE id=?1", params![account.id,profile.history_id,now()])?;
            recount_account(db,&account.id)
        }))?;
        Ok(SyncReport {
            folder_ids: folders
                .iter()
                .filter(|f| !missing.contains(&f.id))
                .map(|f| f.id)
                .collect(),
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
                Err(_) => {
                    failures = failures.saturating_add(1);
                    backoff(config.retry_base, config.retry_max, failures)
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
