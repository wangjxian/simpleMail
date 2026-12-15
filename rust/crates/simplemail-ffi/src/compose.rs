use crate::{
    core::{
        drafts::{
            ComposeAttachment, ComposePayload, Importance, load_local_draft, save_local_draft,
        },
        provider::MailEvent,
        store::{Draft, OutboxItem},
    },
    runtime::AccountTasks,
    *,
};
use std::sync::Arc;

#[derive(Clone, uniffi::Record)]
pub struct FfiComposeAttachment {
    pub path: String,
    pub filename: String,
    pub mime_type: String,
}

#[derive(Clone, uniffi::Record)]
pub struct FfiComposeInput {
    pub account_id: String,
    pub to: Vec<FfiAddress>,
    pub cc: Vec<FfiAddress>,
    pub bcc: Vec<FfiAddress>,
    pub subject: String,
    pub body_html: String,
    pub importance: String,
    pub in_reply_to: Option<String>,
    pub references_hdr: Option<String>,
    pub attachments: Vec<FfiComposeAttachment>,
}

#[derive(uniffi::Record)]
pub struct FfiDraft {
    pub id: i64,
    pub input: FfiComposeInput,
    pub updated_at: i64,
    pub remote_synced_at: Option<i64>,
}

#[derive(uniffi::Record)]
pub struct FfiOutboxItem {
    pub id: i64,
    pub account_id: String,
    pub draft_id: Option<i64>,
    pub rfc_message_id: String,
    pub subject: String,
    pub send_after: i64,
    pub state: String,
    pub last_error: Option<String>,
}

impl FfiComposeInput {
    fn payload(self, from_email: String, from_name: String) -> ComposePayload {
        ComposePayload {
            from_email,
            from_name,
            to: self.to.into_iter().map(Into::into).collect(),
            cc: self.cc.into_iter().map(Into::into).collect(),
            bcc: self.bcc.into_iter().map(Into::into).collect(),
            subject: self.subject,
            body_html: self.body_html,
            importance: match self.importance.as_str() {
                "high" => Importance::High,
                "low" => Importance::Low,
                _ => Importance::Normal,
            },
            in_reply_to: self.in_reply_to,
            references_hdr: self.references_hdr,
            attachments: self
                .attachments
                .into_iter()
                .map(|a| ComposeAttachment {
                    path: a.path.into(),
                    filename: a.filename,
                    mime_type: a.mime_type,
                })
                .collect(),
        }
    }
}

impl FfiDraft {
    fn from_payload(draft: Draft, p: ComposePayload) -> Self {
        let input = FfiComposeInput {
            account_id: draft.account_id,
            to: p.to.into_iter().map(Into::into).collect(),
            cc: p.cc.into_iter().map(Into::into).collect(),
            bcc: p.bcc.into_iter().map(Into::into).collect(),
            subject: p.subject,
            body_html: p.body_html,
            importance: match p.importance {
                Importance::High => "high",
                Importance::Low => "low",
                Importance::Normal => "normal",
            }
            .into(),
            in_reply_to: p.in_reply_to,
            references_hdr: p.references_hdr,
            attachments: p
                .attachments
                .into_iter()
                .map(|a| FfiComposeAttachment {
                    path: a.path.to_string_lossy().into_owned(),
                    filename: a.filename,
                    mime_type: a.mime_type,
                })
                .collect(),
        };
        Self {
            id: draft.id,
            updated_at: draft.updated_at,
            remote_synced_at: draft.remote_synced_at,
            input,
        }
    }
}

impl FfiOutboxItem {
    fn from_row(row: OutboxItem, subject: String) -> Self {
        Self {
            id: row.id,
            account_id: row.account_id,
            draft_id: row.draft_id,
            rfc_message_id: row.rfc_message_id,
            subject,
            send_after: row.send_after,
            state: row.state,
            last_error: row.last_error,
        }
    }
}

impl SimpleMailEngine {
    fn outbox_tasks(&self, id: i64) -> Result<Arc<AccountTasks>, MailError> {
        let state = self.state()?;
        let row = state
            .store
            .outbox_item(id)
            .map_err(failure)?
            .ok_or_else(|| failure("Outbox item no longer exists"))?;
        state.tasks(&row.account_id)
    }

    fn draft_record(&self, row: Draft) -> Result<Option<FfiDraft>, MailError> {
        let store = &self.state()?.store;
        Ok(load_local_draft(store, row.id, &row.account_id)
            .map_err(failure)?
            .map(|p| FfiDraft::from_payload(row, p)))
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl SimpleMailEngine {
    pub fn list_drafts(&self, account_id: Option<String>) -> Result<Vec<FfiDraft>, MailError> {
        let state = self.state()?;
        let mut rows = state
            .store
            .editable_drafts(account_id.as_deref())
            .map_err(failure)?;
        rows.sort_by_key(|d| std::cmp::Reverse((d.updated_at, d.id)));
        let mut drafts = Vec::new();
        for row in rows {
            if let Some(draft) = self.draft_record(row)? {
                drafts.push(draft);
            }
        }
        Ok(drafts)
    }

    pub fn list_compose_attachment_paths(&self) -> Result<Vec<String>, MailError> {
        self.state()?
            .store
            .compose_attachment_paths()
            .map_err(failure)?
            .into_iter()
            .map(|path| {
                path.into_os_string()
                    .into_string()
                    .map_err(|_| failure("Invalid compose attachment path"))
            })
            .collect()
    }

    pub fn compose_attachment_budget(&self, body_html: String) -> Result<u64, MailError> {
        core::compose::compose_attachment_budget(&body_html).map_err(failure)
    }

    pub fn get_draft(&self, draft_id: i64) -> Result<Option<FfiDraft>, MailError> {
        self.state()?
            .store
            .draft(draft_id)
            .map_err(failure)?
            .map(|row| self.draft_record(row))
            .transpose()
            .map(Option::flatten)
    }

    pub fn save_draft(
        &self,
        draft_id: Option<i64>,
        input: FfiComposeInput,
    ) -> Result<FfiDraft, MailError> {
        let state = self.state()?;
        let a = state.account(&input.account_id)?;
        let tasks = state.tasks(&a.id)?;
        let payload = input.payload(a.email.clone(), a.sender_name.clone());
        let row = save_local_draft(&state.store, draft_id, &a.id, &payload).map_err(failure)?;
        state.note_edited(&a, &tasks, row.id);
        Ok(FfiDraft::from_payload(row, payload))
    }

    pub fn has_imported_share(&self, request_id: String) -> Result<bool, MailError> {
        self.state()?
            .store
            .has_imported_share(uuid::Uuid::parse_str(&request_id).map_err(failure)?)
            .map_err(failure)
    }

    pub fn save_shared_draft(
        &self,
        request_id: String,
        input: FfiComposeInput,
    ) -> Result<Option<FfiDraft>, MailError> {
        let request_id = uuid::Uuid::parse_str(&request_id).map_err(failure)?;
        let state = self.state()?;
        let a = state.account(&input.account_id)?;
        let tasks = state.tasks(&a.id)?;
        let payload = input.payload(a.email.clone(), a.sender_name.clone());
        let Some(row) = state
            .store
            .save_shared_draft(request_id, &a.id, &payload)
            .map_err(failure)?
        else {
            return Ok(None);
        };
        state.note_edited(&a, &tasks, row.id);
        Ok(Some(FfiDraft::from_payload(row, payload)))
    }

    pub async fn flush_draft(&self, draft_id: i64) -> Result<(), MailError> {
        let state = self.state()?;
        if let Some(row) = state.store.draft(draft_id).map_err(failure)? {
            let tasks = state.tasks(&row.account_id)?;
            if tasks.active {
                tasks
                    .drafts
                    .flush_on_close(draft_id)
                    .await
                    .map_err(failure)?;
            }
        }
        Ok(())
    }

    pub async fn discard_draft(&self, draft_id: i64) -> Result<(), MailError> {
        let state = self.state()?;
        if let Some(row) = state.store.draft(draft_id).map_err(failure)? {
            state
                .tasks(&row.account_id)?
                .drafts
                .discard_draft(draft_id)
                .await
                .map_err(failure)?;
        }
        Ok(())
    }

    pub async fn send_message(
        &self,
        draft_id: Option<i64>,
        input: FfiComposeInput,
    ) -> Result<FfiOutboxItem, MailError> {
        let state = self.state()?;
        let _changes = state.changes.lock().await;
        let a = state.account(&input.account_id)?;
        let tasks = state.tasks(&a.id)?;
        let payload = input.payload(a.email, a.sender_name);
        let row = save_local_draft(&state.store, draft_id, &a.id, &payload).map_err(failure)?;
        state
            .events
            .send(MailEvent::DraftsUpdated {
                account_id: a.id.clone(),
            })
            .ok();
        let subject = payload.subject.clone();
        let item = tasks
            .outbox
            .enqueue_send(Some(row.id), payload, state.general()?.recall_delay_secs)
            .await
            .map_err(failure)?;
        Ok(FfiOutboxItem::from_row(item, subject))
    }

    pub fn list_outbox(&self, account_id: Option<String>) -> Result<Vec<FfiOutboxItem>, MailError> {
        let store = &self.state()?.store;
        Ok(store
            .visible_outbox(account_id.as_deref())
            .map_err(failure)?
            .into_iter()
            .map(|(row, subject)| FfiOutboxItem::from_row(row, subject))
            .collect())
    }

    pub async fn recall_outbox(&self, outbox_id: i64) -> Result<Option<i64>, MailError> {
        self.outbox_tasks(outbox_id)?
            .outbox
            .recall(outbox_id)
            .await
            .map_err(failure)
    }

    pub fn send_outbox_now(&self, outbox_id: i64) -> Result<(), MailError> {
        self.outbox_tasks(outbox_id)?
            .outbox
            .send_now(outbox_id)
            .map_err(failure)
    }

    pub fn retry_outbox(&self, outbox_id: i64) -> Result<(), MailError> {
        self.outbox_tasks(outbox_id)?
            .outbox
            .retry_failed(outbox_id)
            .map_err(failure)
    }

    pub async fn delete_outbox(&self, outbox_id: i64) -> Result<(), MailError> {
        self.outbox_tasks(outbox_id)?
            .outbox
            .delete_failed(outbox_id)
            .await
            .map_err(failure)
    }
}
