use crate::{
    core::{
        cache::CURRENT_PAPER_VERSION,
        provider::{FolderRole, MailAddress, MailEvent},
        queue::Operation,
        store::{CachedFolder, CachedMessage, Contact, MessagePageCursor as StorePageCursor},
    },
    *,
};
use simplemail_mime::csp_header;

#[derive(Clone, uniffi::Record)]
pub struct FfiFolder {
    pub id: i64,
    pub account_id: String,
    pub name: String,
    pub role: Option<String>,
    pub unread: i64,
    pub total: i64,
    pub favorite: bool,
    pub favorite_order: Option<i64>,
}

impl From<CachedFolder> for FfiFolder {
    fn from(f: CachedFolder) -> Self {
        Self {
            id: f.id,
            account_id: f.account_id,
            name: f.display_name,
            role: f.role,
            unread: f.unread_count,
            total: f.total_count,
            favorite: f.is_favorite,
            favorite_order: f.favorite_order,
        }
    }
}

#[derive(Default, uniffi::Record)]
pub struct FfiUnifiedCounts {
    pub inbox: i64,
    pub drafts: i64,
    pub outbox: i64,
    pub archive: i64,
    pub sent: i64,
    pub trash: i64,
    pub junk: i64,
}

#[derive(uniffi::Enum)]
pub enum MessageListScope {
    Folder { folder_id: i64 },
    Unified { role: String },
}

#[derive(Clone, Copy, uniffi::Enum)]
pub enum MessageFilter {
    All,
    Unread,
    Starred,
    WithAttachments,
}

impl MessageFilter {
    fn store_value(self) -> u8 {
        match self {
            Self::All => 0,
            Self::Unread => 1,
            Self::Starred => 2,
            Self::WithAttachments => 3,
        }
    }
}

impl MessageListScope {
    fn store_scope(self) -> Result<(Option<i64>, Option<FolderRole>), MailError> {
        match self {
            Self::Folder { folder_id } => Ok((Some(folder_id), None)),
            Self::Unified { role: name } => Ok((None, Some(role(&name)?))),
        }
    }
}

#[derive(Clone, Copy, uniffi::Record)]
pub struct MessagePageCursor {
    pub received_at: i64,
    pub id: i64,
}

#[derive(uniffi::Record)]
pub struct MessagePage {
    pub items: Vec<FfiMessageSummary>,
    pub next_cursor: Option<MessagePageCursor>,
    pub has_more: bool,
}

#[derive(Clone, uniffi::Record)]
pub struct FfiMessageSummary {
    pub id: i64,
    pub account_id: String,
    pub subject: String,
    pub from_addr: String,
    pub from_name: String,
    pub snippet: String,
    pub received_at: i64,
    pub is_read: bool,
    pub is_starred: bool,
    pub has_attachments: bool,
}

impl From<CachedMessage> for FfiMessageSummary {
    fn from(m: CachedMessage) -> Self {
        Self {
            id: m.id,
            account_id: m.account_id,
            subject: m.subject,
            from_addr: m.from_addr,
            from_name: m.from_name,
            snippet: m.snippet,
            received_at: m.received_at,
            is_read: m.is_read,
            is_starred: m.is_starred,
            has_attachments: m.has_attachments,
        }
    }
}

#[derive(Clone, uniffi::Record)]
pub struct FfiAddress {
    pub email: String,
    pub name: String,
}

impl From<MailAddress> for FfiAddress {
    fn from(a: MailAddress) -> Self {
        Self {
            email: a.email,
            name: a.name,
        }
    }
}

impl From<FfiAddress> for MailAddress {
    fn from(a: FfiAddress) -> Self {
        Self {
            email: a.email,
            name: a.name,
        }
    }
}

#[derive(Clone, uniffi::Record)]
pub struct FfiAttachment {
    pub id: i64,
    pub filename: String,
    pub mime_type: String,
    pub size: i64,
}

#[derive(uniffi::Record)]
pub struct FfiMessageDetail {
    pub summary: FfiMessageSummary,
    pub to: Vec<FfiAddress>,
    pub cc: Vec<FfiAddress>,
    pub rfc_message_id: Option<String>,
    pub html: String,
    pub prefers_light_paper: bool,
    pub plain_text: String,
    pub has_remote_images: bool,
    pub tracker_count: u32,
    pub sender_trusted: bool,
    pub csp_blocked: String,
    pub csp_allowed: String,
    pub attachments: Vec<FfiAttachment>,
}

#[derive(uniffi::Record)]
pub struct FfiInlineAsset {
    pub mime_type: String,
    pub bytes: Vec<u8>,
}

#[derive(uniffi::Record)]
pub struct FfiContact {
    pub email: String,
    pub display_name: String,
    pub trust_remote_images: bool,
    pub is_blocked: bool,
}

impl From<Contact> for FfiContact {
    fn from(c: Contact) -> Self {
        Self {
            email: c.email,
            display_name: c.display_name,
            trust_remote_images: c.trust_remote_images,
            is_blocked: c.is_blocked,
        }
    }
}

fn role(value: &str) -> Result<FolderRole, MailError> {
    match value {
        "inbox" => Ok(FolderRole::Inbox),
        "drafts" => Ok(FolderRole::Drafts),
        "archive" => Ok(FolderRole::Archive),
        "sent" => Ok(FolderRole::Sent),
        "trash" => Ok(FolderRole::Trash),
        "junk" => Ok(FolderRole::Junk),
        "starred" => Ok(FolderRole::Starred),
        "important" => Ok(FolderRole::Important),
        _ => Err(failure("Unknown folder role")),
    }
}

fn addresses(json: &str) -> Vec<FfiAddress> {
    serde_json::from_str::<Vec<MailAddress>>(json)
        .unwrap_or_default()
        .into_iter()
        .map(Into::into)
        .collect()
}

impl SimpleMailEngine {
    fn apply_ops(
        &self,
        ids: Vec<i64>,
        mut op: impl FnMut(&CachedMessage) -> Result<Operation, MailError>,
    ) -> Result<(), MailError> {
        let state = self.state()?;
        let planned = ids
            .into_iter()
            .map(|id| {
                let message = state
                    .store
                    .message(id)
                    .map_err(failure)?
                    .ok_or_else(|| failure("Message no longer exists"))?;
                Ok((state.tasks(&message.account_id)?, id, op(&message)?))
            })
            .collect::<Result<Vec<_>, MailError>>()?;
        for (tasks, id, operation) in planned {
            tasks.queue.enqueue_op(id, operation).map_err(failure)?;
        }
        Ok(())
    }

    fn move_to_role(&self, ids: Vec<i64>, role: FolderRole) -> Result<(), MailError> {
        let state = self.state()?;
        self.apply_ops(ids, |message| {
            let a = state.account(&message.account_id)?;
            let target = if a.transport == "gmail_api" {
                None
            } else {
                Some(
                    state
                        .store
                        .folder_by_role(&a.id, role)
                        .map_err(failure)?
                        .ok_or_else(|| failure("No destination folder exists for this account"))?
                        .id,
                )
            };
            Ok(if role == FolderRole::Archive {
                Operation::Archive {
                    to_folder_id: target,
                }
            } else {
                Operation::Trash {
                    to_folder_id: target,
                }
            })
        })
    }

    fn update_contact(
        &self,
        email: String,
        update: impl FnOnce(&mut Contact),
    ) -> Result<(), MailError> {
        let store = &self.state()?.store;
        let email = email.trim().to_lowercase();
        if email.is_empty() {
            return Err(failure("Email is required"));
        }
        let mut contact = store.contact(&email).map_err(failure)?.unwrap_or(Contact {
            email,
            ..Default::default()
        });
        update(&mut contact);
        store.upsert_contact(&contact).map_err(failure)
    }

    pub(crate) async fn load_body(
        &self,
        account: &str,
        message: i64,
    ) -> Result<core::cache::LoadedMessageBody, MailError> {
        let state = self.state()?;
        state
            .cache
            .load_or_fetch_message_body(
                &state.store,
                &*state.tasks(account)?.provider,
                account,
                message,
            )
            .await
            .map_err(failure)
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl SimpleMailEngine {
    pub fn list_folders(&self, account_id: String) -> Result<Vec<FfiFolder>, MailError> {
        Ok(self
            .state()?
            .store
            .folders(&account_id)
            .map_err(failure)?
            .into_iter()
            .map(Into::into)
            .collect())
    }

    pub fn list_favorite_folders(&self) -> Result<Vec<FfiFolder>, MailError> {
        let mut folders = self.state()?.store.favorite_folders().map_err(failure)?;
        folders.sort_by_key(|f| (f.favorite_order.unwrap_or(i64::MAX), f.id));
        Ok(folders.into_iter().map(Into::into).collect())
    }

    pub fn unified_counts(&self) -> Result<FfiUnifiedCounts, MailError> {
        let store = &self.state()?.store;
        let counts = store.unified_unread_counts().map_err(failure)?;
        Ok(FfiUnifiedCounts {
            inbox: counts.inbox,
            drafts: store.editable_draft_count().map_err(failure)?,
            outbox: store.active_outbox_count().map_err(failure)?,
            archive: counts.archive,
            sent: counts.sent,
            trash: counts.trash,
            junk: counts.junk,
        })
    }

    pub fn set_folder_favorite(
        &self,
        folder_id: i64,
        is_favorite: bool,
        order: Option<i64>,
    ) -> Result<(), MailError> {
        let state = self.state()?;
        let f = state
            .store
            .folder(folder_id)
            .map_err(failure)?
            .ok_or_else(|| failure("Folder no longer exists"))?;
        state
            .store
            .set_favorite(folder_id, is_favorite, order)
            .map_err(failure)?;
        state
            .events
            .send(MailEvent::FoldersUpdated {
                account_id: f.account_id,
            })
            .ok();
        Ok(())
    }

    pub async fn create_folder(
        &self,
        account_id: String,
        name: String,
    ) -> Result<FfiFolder, MailError> {
        let state = self.state()?;
        let name = name.trim();
        if name.is_empty() || name.chars().any(char::is_control) {
            return Err(failure("Enter a folder name"));
        }
        let result = state
            .tasks(&account_id)?
            .provider
            .create_folder(name)
            .await
            .map_err(failure)?;
        let id = state
            .store
            .upsert_folder(&account_id, &result)
            .map_err(failure)?;
        state
            .events
            .send(MailEvent::FoldersUpdated { account_id })
            .ok();
        state
            .store
            .folder(id)
            .map_err(failure)?
            .map(Into::into)
            .ok_or_else(|| failure("Folder no longer exists"))
    }

    pub fn mark_folder_all_read(&self, folder_id: i64) -> Result<(), MailError> {
        let ids = self
            .state()?
            .store
            .unread_message_ids_in_folder(folder_id)
            .map_err(failure)?;
        self.mark_messages_read(ids, true)
    }

    pub async fn empty_folder(&self, folder_id: i64) -> Result<(), MailError> {
        let state = self.state()?;
        let folder = state
            .store
            .folder(folder_id)
            .map_err(failure)?
            .ok_or_else(|| failure("Folder no longer exists"))?;
        if !matches!(folder.role.as_deref(), Some("trash" | "junk")) {
            return Err(failure("Only Trash and Junk folders can be emptied"));
        }
        state
            .tasks(&folder.account_id)?
            .queue
            .empty_folder(folder_id)
            .await
            .map_err(failure)?;
        state
            .cache
            .prune_orphans(&state.store)
            .await
            .map_err(failure)
    }

    pub fn list_messages(
        &self,
        scope: MessageListScope,
        filter: MessageFilter,
        limit: u32,
        offset: u32,
    ) -> Result<Vec<FfiMessageSummary>, MailError> {
        let store = &self.state()?.store;
        let (folder, role) = scope.store_scope()?;
        let found = store
            .filtered_messages(folder, role, filter.store_value(), limit, offset)
            .map_err(failure)?;
        Ok(found.into_iter().map(Into::into).collect())
    }

    pub fn list_messages_page(
        &self,
        scope: MessageListScope,
        filter: MessageFilter,
        cursor: Option<MessagePageCursor>,
        limit: u32,
    ) -> Result<MessagePage, MailError> {
        let store = &self.state()?.store;
        let (folder, role) = scope.store_scope()?;
        let cursor = cursor.map(|cursor| StorePageCursor {
            received_at: cursor.received_at,
            id: cursor.id,
        });
        let page = store
            .list_messages_page(folder, role, filter.store_value(), cursor, limit)
            .map_err(failure)?;
        Ok(MessagePage {
            items: page.items.into_iter().map(Into::into).collect(),
            next_cursor: page.next_cursor.map(|cursor| MessagePageCursor {
                received_at: cursor.received_at,
                id: cursor.id,
            }),
            has_more: page.has_more,
        })
    }

    pub fn message_summary(&self, message_id: i64) -> Result<Option<FfiMessageSummary>, MailError> {
        Ok(self
            .state()?
            .store
            .message(message_id)
            .map_err(failure)?
            .map(Into::into))
    }

    pub fn mark_messages_read(
        &self,
        message_ids: Vec<i64>,
        is_read: bool,
    ) -> Result<(), MailError> {
        self.apply_ops(message_ids, |_| {
            Ok(if is_read {
                Operation::MarkRead
            } else {
                Operation::MarkUnread
            })
        })
    }

    pub fn set_messages_starred(
        &self,
        message_ids: Vec<i64>,
        is_starred: bool,
    ) -> Result<(), MailError> {
        self.apply_ops(message_ids, |_| {
            Ok(if is_starred {
                Operation::Star
            } else {
                Operation::Unstar
            })
        })
    }

    pub fn move_messages(&self, message_ids: Vec<i64>, to_folder_id: i64) -> Result<(), MailError> {
        let folder = self
            .state()?
            .store
            .folder(to_folder_id)
            .map_err(failure)?
            .ok_or_else(|| failure("Folder no longer exists"))?;
        self.apply_ops(message_ids, |message| {
            if message.account_id != folder.account_id {
                return Err(failure("Messages cannot move between accounts"));
            }
            Ok(Operation::Move { to_folder_id })
        })
    }

    pub fn archive_messages(&self, message_ids: Vec<i64>) -> Result<(), MailError> {
        self.move_to_role(message_ids, FolderRole::Archive)
    }

    pub fn trash_messages(&self, message_ids: Vec<i64>) -> Result<(), MailError> {
        self.move_to_role(message_ids, FolderRole::Trash)
    }

    pub async fn load_message_detail(
        &self,
        account_id: String,
        message_id: i64,
    ) -> Result<FfiMessageDetail, MailError> {
        let state = self.state()?;
        let loaded = self.load_body(&account_id, message_id).await?;
        let message = state
            .store
            .message(message_id)
            .map_err(failure)?
            .filter(|m| m.account_id == account_id)
            .ok_or_else(|| failure("Message no longer exists"))?;
        let trust = state
            .store
            .contact(&message.from_addr)
            .map_err(failure)?
            .is_some_and(|c| c.trust_remote_images);
        Ok(FfiMessageDetail {
            to: addresses(&message.to_json),
            cc: addresses(&message.cc_json),
            rfc_message_id: message.rfc_message_id.clone(),
            summary: message.into(),
            prefers_light_paper: loaded
                .body
                .prefers_light_paper
                .filter(|_| loaded.body.paper_version >= CURRENT_PAPER_VERSION)
                .unwrap_or_else(|| {
                    simplemail_mime::sanitized_prefers_light_paper(&loaded.body.html)
                }),
            html: loaded.body.html,
            plain_text: loaded.body.plain_text,
            has_remote_images: loaded.body.privacy.has_remote_images,
            tracker_count: loaded.body.privacy.tracker_count,
            sender_trusted: trust,
            csp_blocked: csp_header(false).into(),
            csp_allowed: csp_header(true).into(),
            attachments: loaded
                .attachments
                .into_iter()
                .filter(|a| a.content_id.is_none() || !a.filename.is_empty())
                .map(|a| FfiAttachment {
                    id: a.id,
                    filename: a.filename,
                    mime_type: a.mime_type,
                    size: a.size,
                })
                .collect(),
        })
    }

    pub async fn read_inline_cid(
        &self,
        account_id: String,
        message_id: i64,
        cid_key: String,
    ) -> Result<Option<FfiInlineAsset>, MailError> {
        let state = self.state()?;
        if state
            .store
            .message(message_id)
            .map_err(failure)?
            .is_none_or(|m| m.account_id != account_id)
        {
            return Ok(None);
        }
        Ok(state
            .cache
            .read_inline_cid(&account_id, message_id, &cid_key)
            .await
            .map(|a| FfiInlineAsset {
                mime_type: a.mime_type,
                bytes: a.bytes,
            }))
    }

    pub async fn download_attachment(
        &self,
        account_id: String,
        attachment_id: i64,
    ) -> Result<String, MailError> {
        let state = self.state()?;
        let path = state
            .cache
            .ensure_attachment(
                &state.store,
                &*state.tasks(&account_id)?.provider,
                &account_id,
                attachment_id,
                u64::from(state.general()?.cache_limit_mb) * 1024 * 1024,
            )
            .await
            .map_err(failure)?;
        path.into_os_string()
            .into_string()
            .map_err(|_| failure("Attachment path is invalid"))
    }

    pub fn set_sender_trust_remote_images(
        &self,
        email: String,
        trusted: bool,
    ) -> Result<(), MailError> {
        self.update_contact(email, |contact| contact.trust_remote_images = trusted)
    }

    pub fn set_sender_blocked(&self, email: String, blocked: bool) -> Result<(), MailError> {
        self.update_contact(email, |contact| contact.is_blocked = blocked)
    }

    pub fn list_contacts(&self) -> Result<Vec<FfiContact>, MailError> {
        Ok(self
            .state()?
            .store
            .contacts()
            .map_err(failure)?
            .into_iter()
            .map(Into::into)
            .collect())
    }

    pub fn autocomplete_contacts(
        &self,
        query: String,
        limit: u32,
    ) -> Result<Vec<FfiContact>, MailError> {
        Ok(self
            .state()?
            .store
            .matching_contacts(query.trim(), limit)
            .map_err(failure)?
            .into_iter()
            .map(Into::into)
            .collect())
    }
}
