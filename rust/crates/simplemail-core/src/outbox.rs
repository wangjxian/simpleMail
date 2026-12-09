use std::{
    collections::HashSet,
    fmt,
    fs::{self, File},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

use rusqlite::params;
use serde::{Deserialize, Serialize};
use tokio::{sync::watch, task::spawn_blocking};
use uuid::Uuid;

pub use crate::compose::{ComposeAttachment, ComposePayload, Importance, compose_message};
use crate::{
    cache::LocalCache,
    provider::{
        EventSink, MailEvent, MailProvider, SendOutcome, SentCopyStatus, ToastLevel, cancelled,
    },
    store::{MailStore, OutboxItem, StoreResult, now, one, record_sent_contact, rows},
};

const INTERRUPTED: &str = "App restarted while sending; please check Sent before retrying";

#[derive(Debug, PartialEq, Eq)]
pub struct AlreadySendingOrSent;

impl fmt::Display for AlreadySendingOrSent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Mail is already sending or has left the recall queue")
    }
}

impl std::error::Error for AlreadySendingOrSent {}

#[derive(Serialize, Deserialize)]
struct Envelope {
    from: String,
    recipients: Vec<String>,
    subject: String,
}

#[derive(Clone)]
pub struct OutboxRunner {
    store: MailStore,
    cache: LocalCache,
    account_id: String,
    provider: Arc<dyn MailProvider>,
    events: Arc<dyn EventSink>,
}

impl OutboxRunner {
    pub fn new(
        store: MailStore,
        cache: LocalCache,
        account_id: String,
        provider: Arc<dyn MailProvider>,
        events: Arc<dyn EventSink>,
    ) -> Self {
        Self {
            store,
            cache,
            account_id,
            provider,
            events,
        }
    }

    pub async fn enqueue_send(
        &self,
        draft_id: Option<i64>,
        payload: ComposePayload,
        recall_delay_secs: u32,
    ) -> StoreResult<OutboxItem> {
        let runner = self.clone();
        let item = spawn_blocking(move || {
            let account = runner.store.account(&runner.account_id)?.ok_or("account no longer exists")?;
            let mail = compose_message(&payload, account.transport == "gmail_api")?;
            let envelope = serde_json::to_string(&Envelope {
                from: mail.envelope_from,
                recipients: mail.envelope_recipients,
                subject: payload.subject,
            })?;

            // An ID that remains unique after recall prevents old file cleanup from deleting a new send.
            let id = (Uuid::new_v4().as_u128() as u64 & i64::MAX as u64) as i64;
            let path = runner.mime_path(id);
            let mime_path = path.to_str().ok_or("outbox path must use UTF-8")?.to_owned();
            let staged = runner.cache.stage(path.clone(), &mail.raw_mime)?;
            // Keep startup cleanup from seeing a published file before its row commits.
            let files = runner.store.cache_files.lock().map_err(|_| "mail cache lock poisoned")?;
            staged.publish()?;
            let result = (|| -> StoreResult<_> {
                File::open(path.parent().unwrap())?.sync_all()?;
                File::open(&runner.cache.cache_dir)?.sync_all()?;
                let db = runner.store.write_db()?;
                let created_at = now();
                let item = OutboxItem {
                    id, draft_id,
                    account_id: runner.account_id.clone(),
                    mime_path,
                    rfc_message_id: mail.rfc_message_id,
                    send_after: created_at + i64::from(recall_delay_secs),
                    created_at,
                    ..Default::default()
                };
                if db.execute(
                    "INSERT INTO outbox(id,account_id,draft_id,mime_path,rfc_message_id,send_after,created_at,envelope_json)
                     SELECT ?1,?2,?3,?4,?5,?6,?7,?8
                     WHERE ?3 IS NULL OR (EXISTS (SELECT 1 FROM drafts WHERE id=?3 AND account_id=?2)
                     AND NOT EXISTS (SELECT 1 FROM outbox WHERE draft_id=?3 AND state<>'sent'))",
                    params![item.id, item.account_id, item.draft_id, item.mime_path, item.rfc_message_id, item.send_after, item.created_at, envelope],
                )? != 1 {
                    return Err("linked draft no longer exists for this account".into());
                }
                Ok(item)
            })();
            drop(files);
            if result.is_err() {
                runner.cleanup(id);
            }
            if result.is_ok() {
                runner.changed();
            }
            result
        }).await??;
        Ok(item)
    }

    pub async fn recall(&self, id: i64) -> StoreResult<Option<i64>> {
        let runner = self.clone();
        spawn_blocking(move || -> StoreResult<_> {
            let draft = runner.remove(id, "waiting")?.ok_or(AlreadySendingOrSent)?;
            runner.cleanup(id);
            runner.changed();
            Ok(draft)
        })
        .await?
    }

    pub fn send_now(&self, id: i64) -> StoreResult<()> {
        self.reschedule(id, "waiting")
    }

    pub fn retry_failed(&self, id: i64) -> StoreResult<()> {
        self.reschedule(id, "failed")
    }

    pub async fn delete_failed(&self, id: i64) -> StoreResult<()> {
        let runner = self.clone();
        spawn_blocking(move || -> StoreResult<()> {
            if runner.remove(id, "failed")?.is_none() {
                return Err("outbox item is no longer failed".into());
            }
            runner.cleanup(id);
            runner.changed();
            Ok(())
        })
        .await?
    }

    fn remove(&self, id: i64, state: &str) -> StoreResult<Option<Option<i64>>> {
        let db = self.store.write_db()?;
        one(
            &db,
            "DELETE FROM outbox WHERE id=?1 AND account_id=?2 AND state=?3 RETURNING draft_id",
            params![id, self.account_id, state],
            |row| row.get(0),
        )
    }

    fn reschedule(&self, id: i64, state: &str) -> StoreResult<()> {
        let changed = self.store.write_db()?.execute(
            "UPDATE outbox SET state='waiting',send_after=?4,last_error=NULL WHERE id=?1 AND account_id=?2 AND state=?3",
            params![id, self.account_id, state, now()],
        )?;
        if changed != 1 {
            return Err(AlreadySendingOrSent.into());
        }
        self.changed();
        Ok(())
    }

    pub async fn run(&self, mut cancel: watch::Receiver<bool>) -> StoreResult<()> {
        let runtime = self.store.runtime(&self.account_id);
        let mut recovered = false;
        loop {
            if *cancel.borrow() {
                return Ok(());
            }
            let iteration: StoreResult<_> = async {
                if !recovered {
                    self.recover_interrupted_sends().await?;
                    recovered = true;
                }
                self.tick_until(|| *cancel.borrow()).await?;
                let deadline = self.store.read_db()?.query_row(
                    "SELECT MIN(send_after) FROM outbox WHERE account_id=?1 AND state='waiting'",
                    [&self.account_id],
                    |row| row.get::<_, Option<i64>>(0),
                )?;
                Ok(deadline)
            }
            .await;
            let deadline = match iteration {
                Ok(deadline) => deadline,
                Err(error) => {
                    eprintln!("Outbox iteration failed: {error}");
                    tokio::select! {
                        _ = cancelled(&mut cancel) => return Ok(()),
                        _ = tokio::time::sleep(Duration::from_secs(5)) => continue,
                    }
                }
            };
            let delay = async {
                if let Some(deadline) = deadline {
                    tokio::time::sleep(Duration::from_secs(
                        deadline.saturating_sub(now()).max(0) as u64
                    ))
                    .await;
                } else {
                    std::future::pending::<()>().await;
                }
            };
            tokio::select! {
                _ = cancelled(&mut cancel) => return Ok(()),
                _ = runtime.outbox_wakeup.notified() => {}
                _ = delay => {}
            }
        }
    }

    pub async fn recover_interrupted_sends(&self) -> StoreResult<()> {
        let runtime = self.store.runtime(&self.account_id);
        let _runner = runtime.outbox_runner.lock().await;
        if let Err(error) = Self::prune_orphans(&self.store, &self.cache).await {
            eprintln!("Outbox file cleanup failed: {error}");
        }
        self.recover().await
    }

    pub async fn prune_orphans(store: &MailStore, cache: &LocalCache) -> StoreResult<()> {
        let (store, cache) = (store.clone(), cache.clone());
        spawn_blocking(move || Self::sweep_orphaned_mime(&store, &cache)).await?
    }

    fn sweep_orphaned_mime(store: &MailStore, cache: &LocalCache) -> StoreResult<()> {
        let _files = store
            .cache_files
            .lock()
            .map_err(|_| "mail cache lock poisoned")?;
        let dir = cache.cache_dir.join("outbox");
        if !cache.check_dirs(&dir, false)? {
            return Ok(());
        }
        let retained: HashSet<PathBuf> = {
            let db = store.read_db()?;
            rows(
                &db,
                "SELECT mime_path FROM outbox WHERE state<>'sent'",
                [],
                |row| row.get::<_, String>(0),
            )?
            .into_iter()
            .map(PathBuf::from)
            .collect()
        };
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "eml")
                && entry.file_type()?.is_file()
                && !retained.contains(&path)
            {
                cache.remove_file(&path)?;
            }
        }
        Ok(())
    }

    async fn recover(&self) -> StoreResult<()> {
        let sending = {
            let db = self.store.read_db()?;
            rows(
                &db,
                "SELECT * FROM outbox WHERE account_id=?1 AND state='sending' ORDER BY id",
                [&self.account_id],
                OutboxItem::row,
            )?
        };
        for item in sending {
            match self
                .provider
                .find_sent_by_message_id(&item.rfc_message_id)
                .await
            {
                Ok(true) => self.complete(&item, None).await?,
                Ok(false) | Err(_) => self.fail(&item, INTERRUPTED.into())?,
            }
        }
        Ok(())
    }

    pub async fn tick(&self) -> StoreResult<()> {
        self.tick_until(|| false).await
    }

    async fn tick_until(&self, stopping: impl Fn() -> bool) -> StoreResult<()> {
        let runtime = self.store.runtime(&self.account_id);
        let _runner = runtime.outbox_runner.lock().await;
        let due = {
            let db = self.store.read_db()?;
            rows(
                &db,
                "SELECT * FROM outbox WHERE account_id=?1 AND state='waiting' AND send_after<=?2
                ORDER BY send_after,id",
                params![self.account_id, now()],
                OutboxItem::row,
            )?
        };
        for item in due {
            if stopping() {
                break;
            }
            let claimed = self.store.write_db()?.execute(
                "UPDATE outbox SET state='sending' WHERE id=?1 AND account_id=?2 AND state='waiting' AND send_after<=?3",
                params![item.id, self.account_id, now()],
            )?;
            if claimed != 1 {
                continue;
            }
            self.emit_updated();
            match self.send(&item).await {
                Ok(outcome) => self.complete(&item, Some(outcome)).await?,
                Err(error) => self.fail(&item, error.to_string())?,
            }
        }
        Ok(())
    }

    async fn send(&self, item: &OutboxItem) -> StoreResult<SendOutcome> {
        let path = self.mime_path(item.id);
        if path.to_str() != Some(item.mime_path.as_str()) {
            return Err("Invalid outbox file path".into());
        }
        let cache = self.cache.clone();
        let raw = spawn_blocking(move || cache.read_file(&path))
            .await??
            .ok_or("Staged outbox email is missing")?;
        let json: Option<String> = self.store.read_db()?.query_row(
            "SELECT envelope_json FROM outbox WHERE id=?1",
            [item.id],
            |row| row.get(0),
        )?;
        let envelope: Envelope =
            serde_json::from_str(json.as_deref().ok_or("Staged outbox envelope is missing")?)?;
        let account = self
            .store
            .account(&self.account_id)?
            .ok_or("account no longer exists")?;
        let outcome = self
            .provider
            .send_raw_message(
                &envelope.from,
                &envelope.recipients,
                &raw,
                &item.rfc_message_id,
                Some(&envelope.subject),
                account.sent_autosave,
            )
            .await?;
        Ok(outcome)
    }

    async fn complete(&self, item: &OutboxItem, outcome: Option<SendOutcome>) -> StoreResult<()> {
        let runtime = self.store.runtime(&self.account_id);
        let _drafts = runtime.drafts.lock().await;
        let Some((draft_ref, envelope)) = self.store.write(|tx| {
            let Some((draft_id, envelope)) = one(tx, "UPDATE outbox SET state='sent',last_error=NULL
                WHERE id=?1 AND state='sending' RETURNING draft_id,envelope_json",
                [item.id], |row| Ok((row.get::<_, Option<i64>>(0)?, row.get::<_, Option<String>>(1)?)))?
            else { return Ok(None) };
            if envelope.is_some() {
                tx.execute("UPDATE outbox SET envelope_json=NULL WHERE id=?1", [item.id])?;
            }
            if let Some(SendOutcome { sent_copy: SentCopyStatus::Confirmed, detected_sent_autosave: Some(autosave), .. }) = &outcome {
                tx.execute("UPDATE accounts SET sent_autosave=?2,updated_at=?3 WHERE id=?1 AND sent_autosave IS NULL",
                    params![self.account_id, autosave, now()])?;
            }
            let remote = if let Some(draft_id) = draft_id {
                one(tx, "DELETE FROM drafts WHERE id=?1 AND account_id=?2 RETURNING remote_ref",
                    params![draft_id, self.account_id], |row| row.get::<_, Option<String>>(0))?
            } else {
                None
            };
            Ok(Some((remote, envelope)))
        })? else { return Ok(()) };
        let runner = self.clone();
        let id = item.id;
        spawn_blocking(move || {
            if let Some(envelope) = envelope {
                let record_contacts = || -> StoreResult<()> {
                    let envelope: Envelope = serde_json::from_str(&envelope)?;
                    runner.store.write(|db| {
                        for recipient in envelope.recipients {
                            record_sent_contact(db, &recipient)?;
                        }
                        Ok(())
                    })
                };
                if record_contacts().is_err() {
                    eprintln!("Could not record contacts for sent outbox item {id}");
                }
            }
            runner.cleanup(id);
        })
        .await?;
        self.events.emit(MailEvent::OutboxSent {
            account_id: self.account_id.clone(),
            outbox_id: item.id,
            rfc_message_id: item.rfc_message_id.clone(),
        });
        if let Some(SendOutcome {
            sent_copy: SentCopyStatus::Unconfirmed(message),
            ..
        }) = outcome
        {
            self.events.emit(MailEvent::Toast {
                level: ToastLevel::Warning,
                message,
            });
        }
        self.emit_updated();
        if let Some(remote) = draft_ref {
            self.events.emit(MailEvent::DraftsUpdated {
                account_id: self.account_id.clone(),
            });
            if let Some(remote) = remote {
                let _ = self.provider.delete_remote_draft(&remote).await;
            }
        }
        Ok(())
    }

    fn fail(&self, item: &OutboxItem, error: String) -> StoreResult<()> {
        if self.store.write_db()?.execute(
            "UPDATE outbox SET state='failed',last_error=?2 WHERE id=?1 AND state='sending'",
            params![item.id, error],
        )? == 1
        {
            self.events.emit(MailEvent::OutboxFailed {
                account_id: self.account_id.clone(),
                outbox_id: item.id,
                error,
            });
            self.emit_updated();
        }
        Ok(())
    }

    fn mime_path(&self, id: i64) -> PathBuf {
        self.cache
            .cache_dir
            .join("outbox")
            .join(format!("{id}.eml"))
    }

    fn cleanup(&self, id: i64) {
        if self.cache.remove_file(&self.mime_path(id)).is_err() {
            self.events.emit(MailEvent::Toast {
                level: ToastLevel::Warning,
                message: "Could not remove the staged outbox file".into(),
            });
        }
    }

    fn emit_updated(&self) {
        self.events.emit(MailEvent::OutboxUpdated {
            account_id: self.account_id.clone(),
        });
    }

    fn changed(&self) {
        self.store
            .runtime(&self.account_id)
            .outbox_wakeup
            .notify_one();
        self.emit_updated();
    }
}
