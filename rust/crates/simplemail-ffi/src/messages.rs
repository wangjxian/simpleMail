use crate::{
    core::{
        cache::CURRENT_PAPER_VERSION,
        provider::{FolderRole, MailAddress, MailEvent, ProviderError},
        queue::{ArchiveError, Operation},
        store::{
            CachedFolder, CachedMessage, Contact, MessageListFilters,
            MessagePageCursor as StorePageCursor, MessagePageResult, MessageSummary, StoreResult,
        },
    },
    *,
};
use simplemail_mime::csp_header;

#[derive(uniffi::Record)]
pub struct FfiPendingSync {
    pub account_id: String,
    pub count: u64,
    pub reason: Option<String>,
}

#[derive(uniffi::Object)]
pub struct EmptyFolderPlan {
    folder: CachedFolder,
    snapshot: core::provider::FolderSnapshot,
}

#[uniffi::export]
impl EmptyFolderPlan {
    pub fn count(&self) -> u64 {
        self.snapshot.count()
    }
}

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
    /// Total scheduled messages, including messages already read.
    pub snoozed: i64,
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

#[derive(Clone, Copy, Default, uniffi::Enum)]
pub enum FfiFocusFilter {
    #[default]
    All,
    Focused,
    Other,
}

#[derive(Default, uniffi::Record)]
pub struct FfiMessageListFilter {
    pub focus: FfiFocusFilter,
    pub unread_only: bool,
    pub starred_only: bool,
    pub has_attachments: bool,
    pub sender_addr: Option<String>,
    pub grouped_threads: bool,
}

impl FfiMessageListFilter {
    fn store_value(&self) -> MessageListFilters<'_> {
        MessageListFilters {
            focused: match self.focus {
                FfiFocusFilter::All => None,
                FfiFocusFilter::Focused => Some(true),
                FfiFocusFilter::Other => Some(false),
            },
            unread_only: self.unread_only,
            starred_only: self.starred_only,
            has_attachments: self.has_attachments,
            sender_addr: self.sender_addr.as_deref(),
            grouped_threads: self.grouped_threads,
        }
    }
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
            Self::Unified { role } if role == "all" => Ok((None, None)),
            Self::Unified { role: name } => Ok((None, Some(role(&name)?))),
        }
    }
}

#[derive(Clone, Copy, uniffi::Record)]
pub struct MessagePageCursor {
    pub received_at: i64,
    pub id: i64,
}

impl From<MessagePageCursor> for StorePageCursor {
    fn from(cursor: MessagePageCursor) -> Self {
        Self {
            received_at: cursor.received_at,
            id: cursor.id,
        }
    }
}

#[derive(uniffi::Record)]
pub struct MessagePage {
    pub items: Vec<FfiMessageSummary>,
    pub next_cursor: Option<MessagePageCursor>,
    pub has_more: bool,
}

impl From<MessagePageResult> for MessagePage {
    fn from(page: MessagePageResult) -> Self {
        Self {
            items: page.items.into_iter().map(Into::into).collect(),
            next_cursor: page.next_cursor.map(|cursor| MessagePageCursor {
                received_at: cursor.received_at,
                id: cursor.id,
            }),
            has_more: page.has_more,
        }
    }
}

#[derive(uniffi::Record)]
pub struct FfiRemoteSearchWarning {
    pub account_id: String,
    pub kind: FfiRemoteSearchWarningKind,
    pub message: String,
}

#[derive(uniffi::Enum)]
pub enum FfiRemoteSearchWarningKind {
    UnsupportedCharset,
    AuthRequired,
    NetworkOrTimeout,
    Other,
}

#[derive(Default, uniffi::Record)]
pub struct FfiRemoteSearchResult {
    pub matches: Vec<FfiMessageSummary>,
    pub warnings: Vec<FfiRemoteSearchWarning>,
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
    pub list_sort_at: i64,
    pub is_read: bool,
    pub is_starred: bool,
    pub has_attachments: bool,
    pub thread_key: String,
    pub thread_count: u32,
    pub thread_unread: bool,
    pub thread_starred: bool,
    pub thread_has_attachments: bool,
    pub is_focused: bool,
    pub snooze_wake_at: Option<i64>,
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
            list_sort_at: m.received_at,
            is_read: m.is_read,
            is_starred: m.is_starred,
            has_attachments: m.has_attachments,
            thread_key: m.thread_key,
            thread_count: 1,
            thread_unread: !m.is_read,
            thread_starred: m.is_starred,
            thread_has_attachments: m.has_attachments,
            is_focused: m.is_focused,
            snooze_wake_at: None,
        }
    }
}

impl From<MessageSummary> for FfiMessageSummary {
    fn from(m: MessageSummary) -> Self {
        Self {
            list_sort_at: m.list_sort_at,
            thread_count: m.thread_count,
            thread_unread: m.thread_unread,
            thread_starred: m.thread_starred,
            thread_has_attachments: m.thread_has_attachments,
            snooze_wake_at: m.snooze_wake_at,
            ..m.message.into()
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
    pub sender_focus_override: Option<bool>,
    pub sender_blocked: bool,
    pub csp_blocked: String,
    pub csp_allowed: String,
    pub attachments: Vec<FfiAttachment>,
}

#[derive(uniffi::Record)]
pub struct FfiReplyContext {
    pub to: Vec<FfiAddress>,
    pub in_reply_to: Option<String>,
    pub references_hdr: Option<String>,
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
        "snoozed" => Ok(FolderRole::Snoozed),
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
    fn empty_target(&self, folder_id: i64) -> Result<CachedFolder, MailError> {
        let folder = self
            .state()?
            .store
            .folder(folder_id)
            .map_err(failure)?
            .ok_or_else(|| failure("Folder no longer exists"))?;
        if !matches!(folder.role.as_deref(), Some("trash" | "junk")) {
            return Err(failure("Only Trash and Junk folders can be emptied"));
        }
        Ok(folder)
    }

    async fn empty_target_folder(
        &self,
        folder_id: i64,
        plan: Option<&EmptyFolderPlan>,
    ) -> Result<(), MailError> {
        let state = self.state()?;
        let folder = self.empty_target(folder_id)?;
        state
            .tasks(&folder.account_id)?
            .queue
            .empty_folder_checked(folder_id, plan.map(|p| (&p.folder, &p.snapshot)))
            .await
            .map_err(failure)?;
        state
            .cache
            .prune_orphans(&state.store)
            .await
            .map_err(failure)
    }

    fn apply_ops(
        &self,
        ids: Vec<i64>,
        mut op: impl FnMut(&CachedMessage) -> Result<Operation, MailError>,
    ) -> Result<(), MailError> {
        let state = self.state()?;
        let mut planned = HashMap::new();
        for id in ids {
            let message = state
                .store
                .message(id)
                .map_err(failure)?
                .ok_or_else(|| failure("Message no longer exists"))?;
            let tasks = state.tasks(&message.account_id)?;
            let operation = op(&message)?;
            let (_, batch) = planned
                .entry(message.account_id)
                .or_insert((tasks, Vec::new()));
            batch.push((id, operation));
        }
        for (tasks, batch) in planned.into_values() {
            tasks.queue.enqueue_ops(&batch).map_err(archive_error)?;
        }
        Ok(())
    }

    fn move_to_role(&self, ids: Vec<i64>, role: FolderRole) -> Result<(), MailError> {
        let state = self.state()?;
        self.apply_ops(ids, |message| {
            if role == FolderRole::Archive {
                return state
                    .store
                    .archive_operation(&message.account_id)
                    .map_err(archive_error);
            }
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
            Ok(Operation::Trash {
                to_folder_id: target,
            })
        })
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

fn archive_error(error: Box<dyn std::error::Error + Send + Sync>) -> MailError {
    match error.downcast::<ArchiveError>() {
        Ok(error) => match *error {
            ArchiveError::FolderMissing { account_id } => {
                MailError::ArchiveFolderMissing { account_id }
            }
            ArchiveError::Disabled { account_id } => MailError::ArchiveDisabled { account_id },
        },
        Err(error) => failure(error),
    }
}

impl runtime::State {
    fn messages_changed(
        &self,
        accounts: impl IntoIterator<Item = String>,
    ) -> Result<(), MailError> {
        for account_id in accounts {
            let folder_ids = self
                .store
                .folders(&account_id)
                .map_err(failure)?
                .into_iter()
                .map(|f| f.id)
                .collect();
            self.events
                .send(MailEvent::MessagesUpdated {
                    account_id,
                    folder_ids,
                })
                .ok();
        }
        Ok(())
    }

    fn sender_rule_changed(&self, update: StoreResult<()>) -> Result<(), MailError> {
        update.map_err(failure)?;
        self.messages_changed(
            self.store
                .accounts()
                .map_err(failure)?
                .into_iter()
                .map(|a| a.id),
        )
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
            snoozed: store
                .unified_counts(FolderRole::Snoozed)
                .map_err(failure)?
                .total,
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

    pub fn pending_sync(&self) -> Result<Vec<FfiPendingSync>, MailError> {
        Ok(self
            .state()?
            .store
            .pending_sync()
            .map_err(failure)?
            .into_iter()
            .map(|pending| {
                // Never expose raw transport errors or account identifiers in the status text.
                let reason = pending.error.map(|error| match error.as_str() {
                    "moved message is not visible yet" => "服务器尚未定位到移动后的邮件".into(),
                    e if e.starts_with("Gmail request rate limit exceeded") => {
                        "Gmail 限流，将按服务器要求自动重试".into()
                    }
                    e if e.starts_with("Gmail HTTP ") => {
                        let code = e
                            .split_whitespace()
                            .nth(2)
                            .and_then(|v| v.parse::<u16>().ok());
                        code.map_or_else(
                            || "Gmail 请求失败".into(),
                            |code| format!("Gmail 请求失败（HTTP {code}）"),
                        )
                    }
                    e if e.contains("timeout") || e.contains("timed out") => {
                        "连接服务器超时".into()
                    }
                    _ => "未能写回服务器，请检查网络和账户状态".into(),
                });
                FfiPendingSync {
                    account_id: pending.account_id,
                    count: pending.count,
                    reason,
                }
            })
            .collect())
    }

    pub fn retry_pending(&self, account_id: String) -> Result<(), MailError> {
        let tasks = self.state()?.tasks(&account_id)?;
        if !tasks.active {
            return Err(failure("请先恢复同步或重新授权此账户"));
        }
        tasks.queue.retry_pending().map_err(failure)
    }

    pub async fn preview_empty_folder(
        &self,
        target: FfiFolder,
    ) -> Result<Arc<EmptyFolderPlan>, MailError> {
        let folder = self.empty_target(target.id)?;
        if target.account_id != folder.account_id
            || target.role != folder.role
            || target.name != folder.display_name
        {
            return Err(failure("文件夹已变更，请重新确认"));
        }
        let snapshot = self
            .state()?
            .tasks(&folder.account_id)?
            .queue
            .folder_snapshot(&folder)
            .await
            .map_err(failure)?;
        Ok(Arc::new(EmptyFolderPlan { folder, snapshot }))
    }

    pub async fn empty_confirmed_folder(
        &self,
        plan: Arc<EmptyFolderPlan>,
    ) -> Result<(), MailError> {
        self.empty_target_folder(plan.folder.id, Some(&plan)).await
    }

    pub async fn empty_folder(&self, folder_id: i64) -> Result<(), MailError> {
        self.empty_target_folder(folder_id, None).await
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
        filter: FfiMessageListFilter,
        cursor: Option<MessagePageCursor>,
        limit: u32,
    ) -> Result<MessagePage, MailError> {
        let store = &self.state()?.store;
        let (folder, role) = scope.store_scope()?;
        store
            .list_messages_page(
                folder,
                role,
                filter.store_value(),
                cursor.map(Into::into),
                limit,
            )
            .map(Into::into)
            .map_err(failure)
    }

    pub fn message_summary(&self, message_id: i64) -> Result<Option<FfiMessageSummary>, MailError> {
        Ok(self
            .state()?
            .store
            .message_summary(message_id)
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

    pub async fn create_archive_and_archive(
        &self,
        account_id: String,
        message_ids: Vec<i64>,
    ) -> Result<(), MailError> {
        self.state()?
            .tasks(&account_id)?
            .queue
            .create_archive_and_archive(&message_ids)
            .await
            .map_err(archive_error)
    }

    pub async fn disable_archive(&self, account_id: String) -> Result<(), MailError> {
        self.set_account_archive_mode(account_id, "disabled".into())
            .await
    }

    pub async fn set_account_archive_mode(
        &self,
        account_id: String,
        mode: String,
    ) -> Result<(), MailError> {
        let state = self.state()?;
        state
            .tasks(&account_id)?
            .queue
            .set_archive_mode(&mode)
            .await
            .map_err(failure)
    }

    pub fn snooze_messages(&self, message_ids: Vec<i64>, wake_at: i64) -> Result<(), MailError> {
        let state = self.state()?;
        state.messages_changed(
            state
                .store
                .snooze_messages(&message_ids, wake_at)
                .map_err(failure)?,
        )
    }

    pub fn unsnooze_messages(&self, message_ids: Vec<i64>) -> Result<(), MailError> {
        let state = self.state()?;
        state.messages_changed(
            state
                .store
                .unsnooze_messages(&message_ids, false)
                .map_err(failure)?,
        )
    }

    pub fn list_thread_messages(
        &self,
        message_id: i64,
    ) -> Result<Vec<FfiMessageSummary>, MailError> {
        Ok(self
            .state()?
            .store
            .thread_for_message(message_id)
            .map_err(failure)?
            .into_iter()
            .map(Into::into)
            .collect())
    }

    pub fn thread_member_ids(
        &self,
        message_ids: Vec<i64>,
        scope: MessageListScope,
    ) -> Result<Vec<i64>, MailError> {
        let (folder, role) = scope.store_scope()?;
        self.state()?
            .store
            .thread_member_ids(&message_ids, folder, role)
            .map_err(failure)
    }

    pub fn search_local(
        &self,
        query: String,
        account_id: Option<String>,
        unread_only: bool,
        has_attachments: bool,
        limit: u32,
        cursor: Option<MessagePageCursor>,
    ) -> Result<MessagePage, MailError> {
        self.state()?
            .store
            .search_messages(
                &query,
                account_id.as_deref(),
                unread_only,
                has_attachments,
                limit,
                cursor.map(Into::into),
            )
            .map(Into::into)
            .map_err(failure)
    }

    pub async fn search_remote(
        &self,
        query: String,
        account_id: Option<String>,
    ) -> Result<FfiRemoteSearchResult, MailError> {
        let state = self.state()?;
        let query = query.trim();
        let mut result = FfiRemoteSearchResult::default();
        if query.is_empty() {
            return Ok(result);
        }
        let accounts = if let Some(id) = account_id {
            vec![state.account(&id)?]
        } else {
            state.store.accounts().map_err(failure)?
        };
        let query: Arc<str> = query.into();
        let mut searches = tokio::task::JoinSet::new();
        for account in accounts.into_iter().filter(|account| !account.sync_paused) {
            let provider = match state.tasks(&account.id) {
                Ok(tasks) => tasks.provider.clone(),
                Err(error) => {
                    result.warnings.push(FfiRemoteSearchWarning {
                        account_id: account.id,
                        kind: FfiRemoteSearchWarningKind::Other,
                        message: error.to_string(),
                    });
                    continue;
                }
            };
            let (sync, query) = (state.sync.clone(), query.clone());
            searches.spawn(async move {
                let hits = sync.search_remote(&account.id, &*provider, &query).await;
                (account.id, hits)
            });
        }
        while let Some(task) = searches.join_next().await {
            let (account_id, hits) = task.map_err(failure)?;
            match hits {
                Ok(hits) => {
                    result.has_more |= hits.has_more;
                    result
                        .matches
                        .extend(hits.matches.into_iter().map(FfiMessageSummary::from));
                }
                Err(error) => result.warnings.push(FfiRemoteSearchWarning {
                    account_id,
                    kind: match error {
                        ProviderError::UnsupportedSearchCharset => {
                            FfiRemoteSearchWarningKind::UnsupportedCharset
                        }
                        ProviderError::AuthExpired(_) => FfiRemoteSearchWarningKind::AuthRequired,
                        ProviderError::Transient(_) | ProviderError::RateLimited(_) => {
                            FfiRemoteSearchWarningKind::NetworkOrTimeout
                        }
                        _ => FfiRemoteSearchWarningKind::Other,
                    },
                    message: error.to_string(),
                }),
            }
        }
        result
            .warnings
            .sort_unstable_by(|a, b| a.account_id.cmp(&b.account_id));
        result
            .matches
            .sort_unstable_by_key(|m| std::cmp::Reverse((m.received_at, m.id)));
        Ok(result)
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
        let mut loaded = self.load_body(&account_id, message_id).await?;
        // Older caches retained HTTP sources but omitted them from the privacy report.
        if loaded.body.html.split("src=\"").skip(1).any(|src| {
            src.get(..7)
                .is_some_and(|s| s.eq_ignore_ascii_case("http://"))
        }) {
            (loaded.body.html, loaded.body.privacy) =
                simplemail_mime::prepare_remote_images(loaded.body.html);
        }
        let message = state
            .store
            .message_summary(message_id)
            .map_err(failure)?
            .filter(|m| m.account_id == account_id)
            .ok_or_else(|| failure("Message no longer exists"))?;
        let contact = state.store.contact(&message.from_addr).map_err(failure)?;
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
            sender_trusted: contact.as_ref().is_some_and(|c| c.trust_remote_images),
            sender_focus_override: contact.as_ref().and_then(|c| c.focus_override),
            sender_blocked: contact.is_some_and(|c| c.is_blocked),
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

    pub async fn reply_context(
        &self,
        account_id: String,
        message_id: i64,
    ) -> Result<FfiReplyContext, MailError> {
        use crate::core::compose::format_reply_message_ids;

        let state = self.state()?;
        let headers = state
            .cache
            .load_or_fetch_reply_headers(
                &state.store,
                &*state.tasks(&account_id)?.provider,
                &account_id,
                message_id,
            )
            .await
            .map_err(failure)?;
        let message = state
            .store
            .message_summary(message_id)
            .map_err(failure)?
            .filter(|message| message.account_id == account_id)
            .ok_or_else(|| failure("Message no longer exists"))?;
        let to = if headers.reply_to.is_empty() {
            vec![FfiAddress {
                email: message.from_addr.clone(),
                name: message.from_name.clone(),
            }]
        } else {
            headers
                .reply_to
                .into_iter()
                .map(|(email, name)| FfiAddress { email, name })
                .collect()
        };
        let in_reply_to = message
            .rfc_message_id
            .as_deref()
            .filter(|id| id.split_ascii_whitespace().count() == 1)
            .and_then(|id| format_reply_message_ids(id).ok());
        let mut references = headers
            .references
            .iter()
            .filter_map(|id| format_reply_message_ids(id).ok())
            .collect::<Vec<_>>();
        if let Some(parent) = &in_reply_to {
            references.retain(|reference| reference != parent);
            references.push(parent.clone());
        }
        Ok(FfiReplyContext {
            to,
            in_reply_to,
            references_hdr: (!references.is_empty()).then(|| references.join(" ")),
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
        self.state()?
            .store
            .set_sender_trusted(&email, trusted)
            .map_err(failure)
    }

    pub fn set_sender_blocked(&self, email: String, blocked: bool) -> Result<(), MailError> {
        let state = self.state()?;
        state.sender_rule_changed(state.store.set_sender_blocked(&email, blocked))
    }

    pub fn set_sender_focus_override(
        &self,
        email: String,
        focused: Option<bool>,
    ) -> Result<(), MailError> {
        let state = self.state()?;
        state.sender_rule_changed(state.store.set_sender_focus_override(&email, focused))
    }

    pub fn set_domain_focus_override(
        &self,
        domain: String,
        focused: Option<bool>,
    ) -> Result<(), MailError> {
        let state = self.state()?;
        state.sender_rule_changed(state.store.set_domain_focus_override(&domain, focused))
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
