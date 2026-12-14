use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use crate::{
    callbacks::{Apple, Notifications},
    core::{
        cache::LocalCache,
        drafts::DraftSyncer,
        outbox::OutboxRunner,
        provider::{
            MailEvent, MailProvider, MessageLocation, MoveOutcome, ProviderError, ProviderFuture,
            RemoteFolder, RemoteMessageState, SyncStatus, ToastLevel,
        },
        queue::QueueProcessor,
        snooze::SnoozeScheduler,
        store::{Account, MailStore},
        sync::{IdleConfig, PollConfig, SyncCoordinator},
    },
    *,
};
use simplemail_notify::NotificationDispatcher;
use tokio::{
    runtime::{Builder, Handle, Runtime},
    sync::{Mutex as AsyncMutex, broadcast, watch},
    task::JoinHandle,
};

pub(crate) struct State {
    pub store: Arc<MailStore>,
    pub cache: LocalCache,
    pub secrets: Arc<dyn SecretStore>,
    pub apple: Apple,
    pub sync: Arc<SyncCoordinator>,
    pub events: Arc<broadcast::Sender<MailEvent>>,
    pub accounts: Mutex<HashMap<String, Arc<AccountTasks>>>,
    pub changes: AsyncMutex<()>,
    closed: AtomicBool,
    runtime: Mutex<Option<Runtime>>,
    handle: Handle,
    listeners: Mutex<Vec<JoinHandle<()>>>,
    search_backfill: Mutex<Option<JoinHandle<()>>>,
    snooze_cancel: watch::Sender<bool>,
}

pub(crate) struct AccountTasks {
    pub provider: Arc<dyn MailProvider>,
    pub queue: Arc<QueueProcessor>,
    pub outbox: OutboxRunner,
    pub drafts: DraftSyncer,
    pub active: bool,
    cancel: watch::Sender<bool>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
}

impl AccountTasks {
    async fn stop(&self) {
        self.cancel.send_replace(true);
        let tasks = std::mem::take(&mut *self.tasks.lock().unwrap());
        for task in tasks {
            let _ = task.await;
        }
        self.drafts.stop().await;
    }
}

impl Drop for AccountTasks {
    fn drop(&mut self) {
        self.cancel.send_replace(true);
    }
}

impl Drop for State {
    fn drop(&mut self) {
        self.snooze_cancel.send_replace(true);
        for task in self.listeners.get_mut().unwrap().drain(..) {
            task.abort();
        }
        if let Some(runtime) = self.runtime.get_mut().unwrap().take() {
            runtime.shutdown_background();
        }
    }
}

struct OfflineProvider;

fn offline<'a, T>() -> ProviderFuture<'a, T> {
    Box::pin(async { Err(ProviderError::Transient("Account is offline".into())) })
}

impl MailProvider for OfflineProvider {
    fn list_folders(&self) -> ProviderFuture<'_, Vec<RemoteFolder>> {
        offline()
    }
    fn search_remote<'a>(
        &'a self,
        _: &'a str,
        _: Arc<core::provider::RemoteSearchKnown>,
        _: usize,
    ) -> ProviderFuture<'a, core::provider::RemoteSearchPage> {
        offline()
    }
    fn set_read<'a>(&'a self, _: &'a MessageLocation, _: bool) -> ProviderFuture<'a, ()> {
        offline()
    }
    fn set_starred<'a>(&'a self, _: &'a MessageLocation, _: bool) -> ProviderFuture<'a, ()> {
        offline()
    }
    fn move_message<'a>(
        &'a self,
        _: &'a MessageLocation,
        _: &'a str,
    ) -> ProviderFuture<'a, MoveOutcome> {
        offline()
    }
    fn fetch_message_state<'a>(
        &'a self,
        _: &'a MessageLocation,
    ) -> ProviderFuture<'a, Option<RemoteMessageState>> {
        offline()
    }
}

impl SimpleMailEngine {
    pub(crate) fn state(&self) -> Result<&State, MailError> {
        self.state
            .as_ref()
            .filter(|state| !state.closed.load(Ordering::Acquire))
            .ok_or_else(|| failure("Mail engine is closed"))
    }

    pub(crate) fn start_account(
        &self,
        account: &Account,
        access: Option<String>,
    ) -> Result<(), MailError> {
        let state = self.state()?;
        let (provider, active) = match self.make_provider(account, access) {
            Ok(provider) => (provider, !account.sync_paused),
            Err(error) => {
                if !account.sync_paused {
                    state
                        .events
                        .send(MailEvent::AccountAuthError {
                            account_id: account.id.clone(),
                            message: error.to_string(),
                        })
                        .ok();
                    state
                        .events
                        .send(MailEvent::SyncStatusChanged {
                            account_id: account.id.clone(),
                            status: SyncStatus::AuthRequired,
                        })
                        .ok();
                }
                (Arc::new(OfflineProvider) as Arc<dyn MailProvider>, false)
            }
        };
        let id = account.id.clone();
        let (cancel, rx) = watch::channel(false);
        let queue = Arc::new(
            QueueProcessor::new(
                state.store.clone(),
                provider.clone(),
                state.events.clone(),
                id.clone(),
            )
            .map_err(failure)?,
        );
        let outbox = OutboxRunner::new(
            (*state.store).clone(),
            state.cache.clone(),
            id.clone(),
            provider.clone(),
            state.events.clone(),
        );
        let drafts = DraftSyncer::new(
            (*state.store).clone(),
            id.clone(),
            provider.clone(),
            state.events.clone(),
        );
        let mut tasks = Vec::new();
        if active {
            queue.on_auth_restored().map_err(failure)?;
            let _guard = state.handle.enter();
            if let Err(error) = drafts.resume_pending() {
                state.warn(format!(
                    "Could not resume drafts for {}: {error}",
                    account.email
                ));
            }
            let sync = state.sync.clone();
            let sync_provider = provider.clone();
            let sync_queue = queue.clone();
            let sync_cancel = rx.clone();
            let gmail = account.transport == "gmail_api";
            let sync_id = id.clone();
            tasks.push(state.handle.spawn(async move {
                if gmail {
                    let _ = sync
                        .run_gmail_until(
                            &sync_id,
                            &*sync_provider,
                            PollConfig::default(),
                            sync_cancel,
                        )
                        .await;
                } else {
                    let _ = sync
                        .run_imap_idle_until(
                            &sync_id,
                            &*sync_provider,
                            Some(&sync_queue),
                            IdleConfig::default(),
                            sync_cancel,
                        )
                        .await;
                }
            }));
            let worker_queue = queue.clone();
            let queue_cancel = rx.clone();
            tasks.push(state.handle.spawn(async move {
                let _ = worker_queue.run(queue_cancel).await;
            }));
            let runner = outbox.clone();
            tasks.push(state.handle.spawn(async move {
                let _ = runner.run(rx).await;
            }));
        }
        state.accounts.lock().unwrap().insert(
            id,
            Arc::new(AccountTasks {
                provider,
                queue,
                drafts,
                outbox,
                active,
                cancel,
                tasks: Mutex::new(tasks),
            }),
        );
        Ok(())
    }
}

impl State {
    fn warn(&self, message: String) {
        self.events
            .send(MailEvent::Toast {
                level: ToastLevel::Warning,
                message,
            })
            .ok();
    }

    pub fn account(&self, id: &str) -> Result<Account, MailError> {
        self.store
            .account(id)
            .map_err(failure)?
            .ok_or_else(|| failure("Account no longer exists"))
    }

    pub fn tasks(&self, id: &str) -> Result<Arc<AccountTasks>, MailError> {
        self.accounts
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .ok_or_else(|| failure("Account no longer exists"))
    }

    pub async fn stop_account(&self, id: &str) {
        let tasks = self.accounts.lock().unwrap().remove(id);
        if let Some(tasks) = tasks {
            tasks.stop().await;
        }
    }

    pub fn note_edited(&self, account: &Account, tasks: &AccountTasks, id: i64) {
        if !tasks.active {
            self.events
                .send(MailEvent::DraftsUpdated {
                    account_id: account.id.clone(),
                })
                .ok();
        } else {
            let _guard = self.handle.enter();
            tasks.drafts.note_edited(id);
        }
    }

    pub async fn maintain_cache(&self) -> Result<(), MailError> {
        self.cache
            .evict_lru(
                &self.store,
                u64::from(self.general()?.cache_limit_mb) * 1024 * 1024,
                None,
            )
            .await
            .map_err(failure)?;
        Ok(())
    }
}

pub(crate) fn build_runtime() -> Result<Runtime, MailError> {
    Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(8)
        .thread_keep_alive(Duration::from_secs(15))
        .thread_stack_size(2 * 1024 * 1024) // BODYSTRUCTURE recursion. macOS commits pages on use.
        .enable_all()
        .thread_name("simplemail-runtime")
        .build()
        .map_err(failure)
}

#[uniffi::export(async_runtime = "tokio")]
impl SimpleMailEngine {
    #[uniffi::constructor]
    pub async fn open(
        db_path: String,
        cache_dir: String,
        proxy_resolver: Box<dyn SystemProxyResolver>,
        secret_store: Box<dyn SecretStore>,
        apple_translator: Arc<dyn AppleTranslatorBridge>,
        notification_bridge: Box<dyn SystemNotificationBridge>,
        event_listener: Box<dyn MailEventListener>,
    ) -> Result<Arc<Self>, MailError> {
        let store = Arc::new(
            tokio::task::spawn_blocking(move || MailStore::open(db_path))
                .await
                .map_err(failure)?
                .map_err(failure)?,
        );
        let cache = LocalCache::new(cache_dir).await.map_err(failure)?;
        #[cfg(target_os = "ios")]
        cache.rebase_ios_paths(&store).await.map_err(failure)?;
        let cache_cleanup = cache.prune_orphans(&store).await;
        let outbox_cleanup = OutboxRunner::prune_orphans(&store, &cache).await;
        let runtime = build_runtime()?;
        let handle = runtime.handle().clone();
        let (events, mut ui_events) = broadcast::channel(1024);
        let mut notification_events = events.subscribe();
        let events = Arc::new(events);
        let sync = Arc::new(SyncCoordinator::new(store.clone(), events.clone()));
        let (snooze_cancel, snooze_rx) = watch::channel(false);
        let secrets: Arc<dyn SecretStore> = Arc::from(secret_store);
        let engine = Arc::new(Self {
            resolver: proxy_resolver,
            budgets: Mutex::default(),
            state: Some(State {
                store,
                cache,
                secrets,
                apple: Apple(apple_translator),
                sync,
                events,
                accounts: Mutex::default(),
                changes: AsyncMutex::default(),
                closed: AtomicBool::default(),
                runtime: Mutex::new(Some(runtime)),
                handle,
                listeners: Mutex::default(),
                search_backfill: Mutex::default(),
                snooze_cancel,
            }),
        });
        let state = engine.state()?;
        let ui_store = state.store.clone();
        let ui_cache = state.cache.clone();
        let ui = state.handle.spawn(async move {
            let mut sweep = tokio::time::interval(Duration::from_secs(30));
            let mut dirty = false;
            loop {
                tokio::select! {
                    event = ui_events.recv() => match event {
                        Ok(event) => {
                            dirty |= matches!(event, MailEvent::MessagesUpdated { .. } | MailEvent::FoldersUpdated { .. });
                            event_listener.on_event(event.into());
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => {
                            dirty = true;
                            if let Ok(accounts) = ui_store.accounts() {
                                for account in accounts {
                                    event_listener.on_event(FfiMailEvent::FoldersUpdated { account_id: account.id });
                                }
                            }
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    },
                    _ = sweep.tick() => {
                        if dirty {
                            dirty = ui_cache.prune_orphans(&ui_store).await.is_err();
                        }
                    }
                }
            }
        });
        let weak = Arc::downgrade(&engine);
        let system = Arc::new(Notifications(notification_bridge));
        let notifications = state.handle.spawn(async move {
            let dispatcher = NotificationDispatcher::new(system.clone());
            let mut pending = tokio::task::JoinSet::new();
            loop {
                tokio::select! {
                    _ = pending.join_next(), if !pending.is_empty() => {},
                    event = notification_events.recv() => {
                        let Some(engine) = weak.upgrade() else { break };
                        let Ok(state) = engine.state() else { break };
                        let Ok(settings) = state.notification_config(&engine) else { continue };
                        let minute = system.0.local_minute();
                        let batches = match event {
                            Ok(MailEvent::NewMessages { account_id, message_ids }) => HashMap::from([(account_id, message_ids)]),
                            Ok(MailEvent::OutboxFailed { account_id, outbox_id, error }) => {
                                dispatcher.notify_outbox_failed(&account_id, outbox_id, &error, &settings, minute);
                                continue;
                            }
                            Err(broadcast::error::RecvError::Lagged(_)) => {
                                let mut grouped = HashMap::<_, Vec<_>>::new();
                                for (account, id) in state.store.recent_unnotified_messages().unwrap_or_default() {
                                    grouped.entry(account).or_default().push(id);
                                }
                                grouped
                            }
                            Err(broadcast::error::RecvError::Closed) => break,
                            _ => continue,
                        };
                        let secrets = if settings.bark_enabled {
                            state.bark_secrets(settings.bark_algorithm).ok()
                        } else {
                            None
                        };
                        for (account, ids) in batches {
                            let (dispatcher, store, settings, secrets) = (dispatcher.clone(), state.store.clone(), settings.clone(), secrets.clone());
                            pending.spawn(async move {
                                let _ = dispatcher.handle_new_messages(&store, &account, &ids, &settings, secrets.as_ref(), minute).await;
                            });
                        }
                    }
                }
            }
        });
        let mut unnotified = HashMap::<_, Vec<_>>::new();
        for (account, id) in state.store.unnotified_snooze_wakeups().map_err(failure)? {
            unnotified.entry(account).or_default().push(id);
        }
        for (account_id, message_ids) in unnotified {
            state
                .events
                .send(MailEvent::NewMessages {
                    account_id,
                    message_ids,
                })
                .ok();
        }
        let scheduler = SnoozeScheduler::new(state.store.clone(), state.events.clone());
        let snoozes = state
            .handle
            .spawn(async move { scheduler.run_until(snooze_rx).await });
        state
            .listeners
            .lock()
            .unwrap()
            .extend([ui, notifications, snoozes]);
        if let Err(error) = cache_cleanup {
            state.warn(format!("Could not clean up the mail cache: {error}"));
        }
        if let Err(error) = outbox_cleanup {
            state.warn(format!("Could not clean up the outbox: {error}"));
        }
        if engine.recover_pending_account_restore().is_err() {
            state.warn("Could not clean up credentials from an interrupted account restore".into());
        }
        for account in state.store.accounts().map_err(failure)? {
            if let Err(error) = engine.start_account(&account, None) {
                let message = format!("Could not start {}: {error}", account.email);
                state
                    .events
                    .send(MailEvent::AccountAuthError {
                        account_id: account.id,
                        message: message.clone(),
                    })
                    .ok();
                state.warn(message);
            }
        }
        let (store, cache, cancel) = (
            state.store.clone(),
            state.cache.clone(),
            state.snooze_cancel.subscribe(),
        );
        *state.search_backfill.lock().unwrap() = Some(state.handle.spawn_blocking(move || {
            let cancelled = || *cancel.borrow();
            while !cancelled() {
                match cache.backfill_search_batch(&store, cancelled) {
                    Ok(true) => break,
                    Ok(false) => {}
                    Err(error) => {
                        eprintln!("Could not backfill the mail search index: {error}");
                        break;
                    }
                }
            }
        }));
        Ok(engine)
    }

    pub fn release_memory(&self) {
        if let Ok(state) = self.state() {
            let store = state.store.clone();
            state.handle.spawn_blocking(move || {
                if let Err(error) = store.shrink_memory() {
                    eprintln!("Could not release SQLite memory: {error}");
                }
            });
        }
    }

    pub async fn shutdown(&self) {
        let Some(state) = &self.state else { return };
        let _changes = state.changes.lock().await;
        if state.closed.swap(true, Ordering::AcqRel) {
            return;
        }
        state.snooze_cancel.send_replace(true);
        let backfill = state.search_backfill.lock().unwrap().take();
        if let Some(backfill) = backfill {
            let _ = backfill.await;
        }
        let accounts = std::mem::take(&mut *state.accounts.lock().unwrap());
        for account in accounts.values() {
            account.cancel.send_replace(true);
        }
        for account in accounts.into_values() {
            account.stop().await;
        }
        let listeners = std::mem::take(&mut *state.listeners.lock().unwrap());
        for listener in listeners {
            listener.abort();
            let _ = listener.await;
        }
        if let Some(runtime) = state.runtime.lock().unwrap().take() {
            runtime.shutdown_background();
        }
    }

    pub fn on_network_online(&self) -> Result<(), MailError> {
        let state = self.state()?;
        for account in state.store.accounts().map_err(failure)? {
            if !account.sync_paused
                && let Ok(tasks) = state.tasks(&account.id)
            {
                tasks.queue.on_network_online().map_err(failure)?;
            }
        }
        Ok(())
    }

    pub async fn sync_all(&self) -> Result<(), MailError> {
        let state = self.state()?;
        let mut tasks = tokio::task::JoinSet::new();
        let mut error = None;
        for account in state.store.accounts().map_err(failure)? {
            if account.sync_paused {
                continue;
            }
            let worker = match state.tasks(&account.id) {
                Ok(worker) => worker,
                Err(failed) => {
                    error = Some(failed);
                    continue;
                }
            };
            let sync = state.sync.clone();
            tasks.spawn_on(
                async move { sync.sync_account(&account.id, &*worker.provider).await },
                &state.handle,
            );
        }
        while let Some(result) = tasks.join_next().await {
            if let Err(failed) = result
                .map_err(failure)
                .and_then(|result| result.map_err(failure))
            {
                error = Some(failed);
            }
        }
        error.map_or(Ok(()), Err)
    }

    pub async fn sync_account(&self, account_id: String) -> Result<(), MailError> {
        let state = self.state()?;
        state
            .sync
            .sync_account(&account_id, &*state.tasks(&account_id)?.provider)
            .await
            .map_err(failure)?;
        Ok(())
    }

    pub async fn sync_folder(&self, account_id: String, folder_id: i64) -> Result<(), MailError> {
        let state = self.state()?;
        state
            .sync
            .sync_folder(&account_id, folder_id, &*state.tasks(&account_id)?.provider)
            .await
            .map_err(failure)?;
        Ok(())
    }
}
