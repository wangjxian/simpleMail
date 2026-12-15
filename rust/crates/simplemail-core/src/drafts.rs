use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use rusqlite::{Connection, params};
use tokio::task::AbortHandle;
use uuid::Uuid;

pub use crate::compose::{ComposeAttachment, ComposePayload, Importance};
use crate::{
    compose::compose,
    provider::{EventSink, MailEvent, MailProvider, ProviderError, ToastLevel},
    store::{Draft, MailStore, StoreResult, now, one},
};

impl MailStore {
    pub fn has_imported_share(&self, request_id: Uuid) -> StoreResult<bool> {
        let db = self.read_db()?;
        share_exists(&db, request_id)
    }

    pub fn save_shared_draft(
        &self,
        request_id: Uuid,
        account_id: &str,
        payload: &ComposePayload,
    ) -> StoreResult<Option<Draft>> {
        self.write(|tx| {
            if share_exists(tx, request_id)? {
                return Ok(None);
            }
            let draft = write_draft(tx, None, account_id, payload)?;
            // Keep the request consumed even after sending or discarding the draft.
            tx.execute(
                "INSERT INTO share_imports(request_id,draft_id) VALUES (?1,?2)",
                params![request_id.to_string(), draft.id],
            )?;
            Ok(Some(draft))
        })
    }

    pub fn compose_attachment_paths(&self) -> StoreResult<Vec<PathBuf>> {
        let db = self.read_db()?;
        // Outbox-linked drafts stay in this table until delivery succeeds.
        let mut stmt =
            db.prepare("SELECT attachments_json FROM drafts WHERE attachments_json <> '[]'")?;
        let mut rows = stmt.query([])?;
        let mut paths = Vec::new();
        while let Some(row) = rows.next()? {
            let json: String = row.get(0)?;
            paths.extend(
                serde_json::from_str::<Vec<ComposeAttachment>>(&json)?
                    .into_iter()
                    .map(|file| file.path),
            );
        }
        Ok(paths)
    }
}

fn share_exists(db: &Connection, request_id: Uuid) -> StoreResult<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM share_imports WHERE request_id=?1)",
        [request_id.to_string()],
        |row| row.get(0),
    )?)
}

const MAX_UPLOAD_BACKOFF: Duration = Duration::from_secs(15 * 60);

fn draft_retry_after(error: &(dyn std::error::Error + 'static)) -> Option<Duration> {
    match error.downcast_ref::<ProviderError>()? {
        ProviderError::Transient(_) => Some(Duration::ZERO),
        ProviderError::RateLimited(delay) => Some(*delay),
        _ => None,
    }
}

pub fn save_local_draft(
    store: &MailStore,
    draft_id: Option<i64>,
    account_id: &str,
    payload: &ComposePayload,
) -> StoreResult<Draft> {
    let db = store.write_db()?;
    write_draft(&db, draft_id, account_id, payload)
}

fn write_draft(
    db: &Connection,
    draft_id: Option<i64>,
    account_id: &str,
    payload: &ComposePayload,
) -> StoreResult<Draft> {
    let to = serde_json::to_string(&payload.to)?;
    let cc = serde_json::to_string(&payload.cc)?;
    let bcc = serde_json::to_string(&payload.bcc)?;
    let attachments = serde_json::to_string(&payload.attachments)?;
    let sql = if draft_id.is_some() {
        "UPDATE drafts SET to_json=?3,cc_json=?4,bcc_json=?5,subject=?6,body_html=?7,
         importance=?8,in_reply_to=?9,references_hdr=?10,attachments_json=?11,
         from_email=?12,from_name=?13,updated_at=?14,edit_version=edit_version+1
         WHERE id=?1 AND account_id=?2 AND NOT EXISTS (SELECT 1 FROM outbox WHERE draft_id=?1 AND state<>'sent') RETURNING *"
    } else {
        "INSERT INTO drafts(id,account_id,to_json,cc_json,bcc_json,subject,body_html,importance,
         in_reply_to,references_hdr,attachments_json,from_email,from_name,updated_at,edit_version)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,1) RETURNING *"
    };
    one(
        db,
        sql,
        params![
            draft_id,
            account_id,
            to,
            cc,
            bcc,
            payload.subject,
            payload.body_html,
            payload.importance.as_str(),
            payload.in_reply_to,
            payload.references_hdr,
            attachments,
            payload.from_email,
            payload.from_name,
            now(),
        ],
        Draft::row,
    )?
    .ok_or_else(|| "draft no longer exists for this account".into())
}

struct Snapshot {
    draft: Draft,
    from_email: String,
    from_name: String,
    version: i64,
    last_upload_at: Option<i64>,
}

impl Snapshot {
    fn payload(&self) -> StoreResult<ComposePayload> {
        let draft = &self.draft;
        Ok(ComposePayload {
            from_email: self.from_email.clone(),
            from_name: self.from_name.clone(),
            to: serde_json::from_str(&draft.to_json)?,
            cc: serde_json::from_str(&draft.cc_json)?,
            bcc: serde_json::from_str(&draft.bcc_json)?,
            subject: draft.subject.clone(),
            body_html: draft.body_html.clone(),
            importance: match draft.importance.as_str() {
                "high" => Importance::High,
                "low" => Importance::Low,
                _ => Importance::Normal,
            },
            in_reply_to: draft.in_reply_to.clone(),
            references_hdr: draft.references_hdr.clone(),
            attachments: serde_json::from_str(&draft.attachments_json)?,
        })
    }
}

pub fn load_local_draft(
    store: &MailStore,
    draft_id: i64,
    account_id: &str,
) -> StoreResult<Option<ComposePayload>> {
    snapshot(store, account_id, draft_id, false)?
        .map(|draft| draft.payload())
        .transpose()
}

fn snapshot(
    store: &MailStore,
    account: &str,
    id: i64,
    dirty_only: bool,
) -> StoreResult<Option<Snapshot>> {
    let db = store.read_db()?;
    one(&db,
        "SELECT d.*, COALESCE(d.from_email,a.email) AS sender_email,
         COALESCE(d.from_name,a.sender_name) AS sender_name FROM drafts d
         JOIN accounts a ON a.id=d.account_id WHERE d.id=?1 AND d.account_id=?2 AND
         (?3=0 OR ((d.edit_version>d.synced_version OR d.remote_synced_at IS NULL OR d.updated_at>d.remote_synced_at)
         AND NOT EXISTS (SELECT 1 FROM outbox WHERE draft_id=d.id AND state<>'sent')))",
        params![id, account, dirty_only],
        |row| Ok(Snapshot {
            draft: Draft::row(row)?,
            from_email: row.get("sender_email")?,
            from_name: row.get("sender_name")?,
            version: row.get("edit_version")?,
            last_upload_at: row.get("last_upload_at")?,
        }),
    )
}

#[derive(Clone)]
pub struct DraftSyncer {
    store: MailStore,
    account_id: String,
    provider: Arc<dyn MailProvider>,
    events: Arc<dyn EventSink>,
    min_upload_interval: Duration,
    pending: Arc<Mutex<HashMap<i64, AbortHandle>>>,
    clock: Arc<dyn Fn() -> i64 + Send + Sync>,
}

impl DraftSyncer {
    pub fn new(
        store: MailStore,
        account_id: String,
        provider: Arc<dyn MailProvider>,
        events: Arc<dyn EventSink>,
    ) -> Self {
        Self {
            store,
            account_id,
            provider,
            events,
            min_upload_interval: Duration::from_secs(60),
            pending: Arc::default(),
            clock: Arc::new(|| {
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis()
                    .try_into()
                    .unwrap_or(i64::MAX)
            }),
        }
    }

    pub fn with_min_upload_interval(mut self, interval: Duration) -> Self {
        self.min_upload_interval = interval;
        self
    }

    #[cfg(test)]
    pub(crate) fn with_test_clock(
        mut self,
        clock: impl Fn() -> i64 + Send + Sync + 'static,
    ) -> Self {
        self.clock = Arc::new(clock);
        self
    }

    pub fn note_edited(&self, draft_id: i64) {
        self.emit_updated();
        self.schedule(draft_id, Duration::ZERO);
    }

    pub fn resume_pending(&self) -> StoreResult<()> {
        for draft in self.store.drafts(&self.account_id)? {
            if snapshot(&self.store, &self.account_id, draft.id, true)?.is_some()
                || self.unmapped_gmail_draft(draft.id)?.is_some()
            {
                self.schedule(draft.id, Duration::ZERO);
            }
        }
        Ok(())
    }

    pub async fn stop(&self) {
        let runtime = self.store.runtime(&self.account_id);
        let _upload = runtime.drafts.lock().await;
        for (_, task) in self.pending.lock().unwrap().drain() {
            task.abort();
        }
    }

    fn schedule(&self, draft_id: i64, retry_after: Duration) {
        let mut pending = self.pending.lock().unwrap();
        pending.entry(draft_id).or_insert_with(|| {
            let syncer = self.clone();
            tokio::spawn(async move {
                let runtime = syncer.store.runtime(&syncer.account_id);
                let mut delay = syncer
                    .min_upload_interval
                    .max(retry_after.min(MAX_UPLOAD_BACKOFF));
                loop {
                    tokio::time::sleep(delay).await;
                    let _upload = runtime.drafts.lock().await;
                    let result = syncer.upload(draft_id, false).await;
                    let mut pending = syncer.pending.lock().unwrap();
                    match result
                        .and_then(|()| snapshot(&syncer.store, &syncer.account_id, draft_id, true))
                    {
                        Ok(Some(_)) => {
                            delay = syncer.min_upload_interval;
                            continue;
                        }
                        Ok(None) => {}
                        Err(error) => {
                            if let Some(retry_after) = draft_retry_after(error.as_ref()) {
                                delay = delay
                                    .saturating_mul(2)
                                    .max(Duration::from_secs(1))
                                    .max(retry_after)
                                    .min(MAX_UPLOAD_BACKOFF)
                                    .max(syncer.min_upload_interval);
                                continue;
                            }
                            syncer.events.emit(MailEvent::Toast {
                                level: ToastLevel::Warning,
                                message: "Draft saved locally. Remote draft sync failed.".into(),
                            });
                        }
                    }
                    pending.remove(&draft_id);
                    break;
                }
            })
            .abort_handle()
        });
    }

    pub async fn flush_on_close(&self, draft_id: i64) -> StoreResult<()> {
        let runtime = self.store.runtime(&self.account_id);
        let _upload = runtime.drafts.lock().await;
        self.cancel_pending(draft_id);
        let result = self.upload(draft_id, true).await;
        if let Err(error) = &result
            && let Some(retry_after) = draft_retry_after(error.as_ref())
        {
            self.schedule(draft_id, retry_after);
        }
        result
    }

    pub async fn discard_draft(&self, draft_id: i64) -> StoreResult<()> {
        let runtime = self.store.runtime(&self.account_id);
        let _upload = runtime.drafts.lock().await;
        self.cancel_pending(draft_id);
        let remote_ref = self.store.write(|tx| {
            Ok(one(
                tx,
                "DELETE FROM drafts WHERE id=?1 AND account_id=?2 AND NOT EXISTS (SELECT 1 FROM outbox WHERE draft_id=?1 AND state<>'sent') RETURNING remote_ref",
                params![draft_id, self.account_id],
                |row| row.get::<_, Option<String>>(0),
            )?
            .flatten())
        })?;
        self.emit_updated();
        if let Some(remote_ref) = remote_ref {
            self.provider.delete_remote_draft(&remote_ref).await?;
        }
        Ok(())
    }

    fn cancel_pending(&self, draft_id: i64) {
        if let Some(task) = self.pending.lock().unwrap().remove(&draft_id) {
            task.abort();
        }
    }

    fn unmapped_gmail_draft(&self, draft_id: i64) -> StoreResult<Option<String>> {
        let db = self.store.read_db()?;
        one(
            &db,
            "SELECT d.remote_ref FROM drafts d JOIN accounts a ON a.id=d.account_id
             WHERE d.id=?1 AND d.account_id=?2 AND a.transport='gmail_api'
             AND d.remote_ref IS NOT NULL
             AND NOT EXISTS (SELECT 1 FROM gmail_draft_messages g WHERE g.draft_id=d.id)
             AND NOT EXISTS (SELECT 1 FROM outbox o WHERE o.draft_id=d.id AND o.state<>'sent')",
            params![draft_id, self.account_id],
            |row| row.get(0),
        )
    }

    async fn upload(&self, draft_id: i64, flush: bool) -> StoreResult<()> {
        let Some(snapshot) = snapshot(&self.store, &self.account_id, draft_id, true)? else {
            // A legacy draft can be matched by reading the same resource it would update.
            if !flush
                && let Some(reference) = self.unmapped_gmail_draft(draft_id)?
                && let Ok(Ok(gmail_id)) = tokio::time::timeout(
                    Duration::from_secs(3),
                    self.provider.gmail_draft_message_id(&reference),
                )
                .await
            {
                self.store.write_db()?.execute(
                    "INSERT OR IGNORE INTO gmail_draft_messages(draft_id,gmail_id)
                     SELECT id,?4 FROM drafts WHERE id=?1 AND account_id=?2 AND remote_ref=?3",
                    params![draft_id, self.account_id, reference, gmail_id],
                )?;
                self.emit_updated();
            }
            return Ok(());
        };
        let interval: i64 = self
            .min_upload_interval
            .as_millis()
            .try_into()
            .unwrap_or(i64::MAX);
        let previous = snapshot.last_upload_at.or_else(|| {
            snapshot
                .draft
                .remote_synced_at
                .map(|t| t.saturating_mul(1000).saturating_add(999))
        });
        if !flush && previous.is_some_and(|last| (self.clock)() < last.saturating_add(interval)) {
            return Ok(());
        }
        let payload = snapshot.payload()?;
        let mail =
            tokio::task::spawn_blocking(move || compose(&payload, true, Some(draft_id))).await??;
        let attempted_at = (self.clock)();
        // Reserve the attempt before calling the server, including failed or interrupted uploads.
        let claimed = self.store.write_db()?.execute(
            "UPDATE drafts SET last_upload_at=?3 WHERE id=?1 AND account_id=?2 AND
             (last_upload_at IS NULL OR last_upload_at<=?4 OR ?5)",
            params![
                draft_id,
                self.account_id,
                attempted_at,
                attempted_at.saturating_sub(interval),
                flush
            ],
        )?;
        if claimed == 0 {
            return Ok(());
        }
        let outcome = self
            .provider
            .upsert_remote_draft(
                snapshot.draft.remote_ref.as_deref(),
                &mail.raw_mime,
                &mail.rfc_message_id,
            )
            .await?;
        self.store.write(|tx| {
            let changed = tx.execute(
                "UPDATE drafts SET remote_ref=?3,remote_synced_at=?4,synced_version=?5
                 WHERE id=?1 AND account_id=?2",
                params![
                    draft_id,
                    self.account_id,
                    outcome.remote_ref,
                    now(),
                    snapshot.version
                ],
            )?;
            if changed != 0 {
                if let Some(gmail_id) = &outcome.gmail_message_id {
                    tx.execute(
                        "INSERT OR REPLACE INTO gmail_draft_messages(draft_id,gmail_id) VALUES (?1,?2)",
                        params![draft_id, gmail_id],
                    )?;
                } else {
                    tx.execute("DELETE FROM gmail_draft_messages WHERE draft_id=?1", [draft_id])?;
                }
            }
            Ok(())
        })?;
        self.emit_updated();
        if let Some(message) = outcome.cleanup_warning {
            self.events.emit(MailEvent::Toast {
                level: ToastLevel::Warning,
                message,
            });
        }
        Ok(())
    }

    fn emit_updated(&self) {
        self.events.emit(MailEvent::DraftsUpdated {
            account_id: self.account_id.clone(),
        });
    }
}
