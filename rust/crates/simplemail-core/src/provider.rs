use std::{
    collections::{HashMap, HashSet},
    fmt,
    future::Future,
    pin::Pin,
    sync::Arc,
    time::Duration,
};

use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, watch};

pub const MAX_GMAIL_RETRY_AFTER: Duration = Duration::from_secs(15 * 60);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProviderError {
    Transient(String),
    RateLimited(Duration),
    AuthExpired(String),
    Permanent(String),
    MailboxUnavailable(String),
    AmbiguousMessage(String),
    HistoryExpired,
    UnsupportedSearchCharset,
    Other(String),
}

impl fmt::Display for ProviderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Transient(s)
            | Self::AuthExpired(s)
            | Self::Permanent(s)
            | Self::MailboxUnavailable(s)
            | Self::AmbiguousMessage(s)
            | Self::Other(s) => f.write_str(s),
            Self::RateLimited(delay) => write!(
                f,
                "Gmail request rate limit exceeded (retry in {}s)",
                delay.as_secs().max(1)
            ),
            Self::HistoryExpired => f.write_str("Gmail history cursor expired"),
            Self::UnsupportedSearchCharset => f.write_str("This IMAP server does not support UTF-8 remote search. Try an English keyword or search locally."),
        }
    }
}

impl std::error::Error for ProviderError {}

pub type ProviderResult<T> = Result<T, ProviderError>;
pub type ProviderFuture<'a, T> = Pin<Box<dyn Future<Output = ProviderResult<T>> + Send + 'a>>;

pub const GMAIL_METADATA_BATCH_SIZE: usize = 10;
pub const REMOTE_SEARCH_LIMIT: usize = 50;
pub const REMOTE_SEARCH_TIMEOUT: Duration = Duration::from_secs(45);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SendOutcome {
    pub rfc_message_id: String,
    pub detected_sent_autosave: Option<bool>,
    pub sent_copy: SentCopyStatus,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SentCopyStatus {
    Confirmed,
    Unconfirmed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DraftUploadOutcome {
    pub remote_ref: String,
    pub gmail_message_id: Option<String>,
    pub cleanup_warning: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FolderRole {
    Inbox,
    Drafts,
    Sent,
    Archive,
    Trash,
    Junk,
    Starred,
    Important,
    Snoozed,
}

impl FolderRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Inbox => "inbox",
            Self::Drafts => "drafts",
            Self::Sent => "sent",
            Self::Archive => "archive",
            Self::Trash => "trash",
            Self::Junk => "junk",
            Self::Starred => "starred",
            Self::Important => "important",
            Self::Snoozed => "snoozed",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RemoteFolder {
    pub remote_name: String,
    pub display_name: String,
    pub role: Option<FolderRole>,
    pub delimiter: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ImapCursor {
    pub uid_validity: Option<u32>,
    pub uid_next: Option<u32>,
    pub highest_modseq: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MessageMetadata {
    pub rfc_message_id: Option<String>,
    pub thread_parent: Option<String>,
    pub thread_key: String,
    pub subject: String,
    pub from_addr: String,
    pub from_name: String,
    pub to: Vec<MailAddress>,
    pub cc: Vec<MailAddress>,
    pub snippet: String,
    pub received_at: i64,
    pub is_read: bool,
    pub is_starred: bool,
    pub has_attachments: bool,
    pub is_bulk: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct MailAddress {
    pub email: String,
    pub name: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImapFlags {
    pub uid: u32,
    pub is_read: bool,
    pub is_starred: bool,
}

#[derive(Clone, Debug, Default)]
pub struct ImapDelta {
    pub cursor: ImapCursor,
    pub reset: bool,
    pub suppress_arrivals: bool,
    pub complete_membership: bool,
    pub messages: Vec<(u32, MessageMetadata)>,
    pub flags: Vec<ImapFlags>,
    // The recent suffix of mailbox membership, starting at its smallest UID.
    pub recent_uids: Option<Vec<u32>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GmailProfile {
    pub email_address: String,
    pub history_id: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GmailMessage {
    pub id: String,
    pub labels: Vec<String>,
    pub metadata: MessageMetadata,
}

pub type MetadataResults = Vec<(String, ProviderResult<GmailMessage>)>;

#[derive(Default)]
pub struct RemoteSearchKnown {
    pub gmail_ids: HashSet<String>,
    pub imap_uids: HashMap<String, (u32, HashSet<u32>)>,
}

pub struct ImapFolderSearchHits {
    pub folder: RemoteFolder,
    pub uid_validity: u32,
    pub messages: Vec<(u32, MessageMetadata)>,
}

pub enum RemoteSearchHits {
    Gmail(Vec<GmailMessage>),
    Imap(Vec<ImapFolderSearchHits>),
}

pub struct RemoteSearchPage {
    pub hits: RemoteSearchHits,
    pub has_more: bool,
}

#[derive(Clone, Debug, Default)]
pub struct HistoryResult {
    pub history_id: String,
    pub added: Vec<String>,
    pub deleted: Vec<String>,
    pub labels_changed: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct RemoteLocation {
    pub folder: String,
    pub uid_validity: Option<u32>,
    pub uid: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MessageLocation {
    pub gmail_id: Option<String>,
    pub rfc_message_id: Option<String>,
    pub locations: Vec<RemoteLocation>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct RemoteMessageState {
    pub is_read: bool,
    pub is_starred: bool,
    pub locations: Vec<RemoteLocation>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MoveOutcome {
    pub new_uid: Option<u32>,
    pub uid_validity: Option<u32>,
    pub needs_relocate: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdleEvent {
    Unsupported,
    Changed,
    Timeout,
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FolderSnapshot {
    Gmail(Vec<String>),
    Imap { validity: u32, uids: Vec<u32> },
}

impl FolderSnapshot {
    pub fn count(&self) -> u64 {
        match self {
            Self::Gmail(ids) => ids.len() as u64,
            Self::Imap { uids, .. } => uids.len() as u64,
        }
    }
}

fn unsupported<T>() -> ProviderFuture<'static, T> {
    Box::pin(async {
        Err(ProviderError::Other(
            "operation unsupported by provider".into(),
        ))
    })
}

pub trait MailProvider: Send + Sync {
    fn list_folders(&self) -> ProviderFuture<'_, Vec<RemoteFolder>>;
    fn search_remote<'a>(
        &'a self,
        _query: &'a str,
        _known: Arc<RemoteSearchKnown>,
        _limit: usize,
    ) -> ProviderFuture<'a, RemoteSearchPage> {
        unsupported()
    }
    fn sync_folder_imap<'a>(
        &'a self,
        _folder: &'a str,
        _cursor: ImapCursor,
    ) -> ProviderFuture<'a, ImapDelta> {
        unsupported()
    }
    fn gmail_profile(&self) -> ProviderFuture<'_, GmailProfile> {
        unsupported()
    }
    fn list_message_ids<'a>(
        &'a self,
        _label: &'a str,
        _limit: usize,
    ) -> ProviderFuture<'a, Vec<String>> {
        unsupported()
    }
    fn batch_get_metadata<'a>(&'a self, _ids: &'a [String]) -> ProviderFuture<'a, MetadataResults> {
        unsupported()
    }
    fn list_history<'a>(&'a self, _history_id: &'a str) -> ProviderFuture<'a, HistoryResult> {
        unsupported()
    }
    fn idle_once(
        &self,
        _refresh: Duration,
        _cancel: watch::Receiver<bool>,
    ) -> ProviderFuture<'_, IdleEvent> {
        unsupported()
    }

    fn set_read<'a>(&'a self, loc: &'a MessageLocation, is_read: bool) -> ProviderFuture<'a, ()>;
    fn set_starred<'a>(
        &'a self,
        loc: &'a MessageLocation,
        is_starred: bool,
    ) -> ProviderFuture<'a, ()>;
    fn move_message<'a>(
        &'a self,
        loc: &'a MessageLocation,
        to_folder: &'a str,
    ) -> ProviderFuture<'a, MoveOutcome>;
    fn archive_message<'a>(
        &'a self,
        loc: &'a MessageLocation,
        archive_folder: Option<&'a str>,
    ) -> ProviderFuture<'a, MoveOutcome> {
        match archive_folder {
            Some(folder) => self.move_message(loc, folder),
            None => Box::pin(async {
                Err(ProviderError::Permanent(
                    "no archive folder configured".into(),
                ))
            }),
        }
    }
    fn trash_message<'a>(
        &'a self,
        loc: &'a MessageLocation,
        trash_folder: Option<&'a str>,
    ) -> ProviderFuture<'a, MoveOutcome> {
        match trash_folder {
            Some(folder) => self.move_message(loc, folder),
            None => Box::pin(async {
                Err(ProviderError::Permanent(
                    "no trash folder configured".into(),
                ))
            }),
        }
    }
    fn fetch_message_state<'a>(
        &'a self,
        loc: &'a MessageLocation,
    ) -> ProviderFuture<'a, Option<RemoteMessageState>>;
    fn relocate_message<'a>(
        &'a self,
        _folder: &'a str,
        _rfc_message_id: &'a str,
    ) -> ProviderFuture<'a, Option<u32>> {
        unsupported()
    }
    fn folder_snapshot<'a>(&'a self, _folder: &'a str) -> ProviderFuture<'a, FolderSnapshot> {
        unsupported()
    }
    fn empty_folder<'a>(
        &'a self,
        _folder: &'a str,
        _expected: Option<&'a FolderSnapshot>,
    ) -> ProviderFuture<'a, ()> {
        unsupported()
    }
    fn create_folder<'a>(&'a self, _remote_name: &'a str) -> ProviderFuture<'a, RemoteFolder> {
        unsupported()
    }
    fn ensure_snoozed_folder(&self) -> ProviderFuture<'_, RemoteFolder> {
        unsupported()
    }
    fn snooze_message<'a>(
        &'a self,
        loc: &'a MessageLocation,
        snoozed: &'a str,
    ) -> ProviderFuture<'a, MoveOutcome> {
        self.move_message(loc, snoozed)
    }
    fn move_snoozed_message<'a>(
        &'a self,
        loc: &'a MessageLocation,
        _snoozed: &'a str,
        destination: &'a str,
    ) -> ProviderFuture<'a, MoveOutcome> {
        self.move_message(loc, destination)
    }
    fn unsnooze_message<'a>(
        &'a self,
        loc: &'a MessageLocation,
        inbox: &'a str,
        _snoozed: Option<&'a str>,
        mark_unread: bool,
    ) -> ProviderFuture<'a, MoveOutcome> {
        Box::pin(async move {
            if mark_unread {
                self.set_read(loc, false).await?;
            }
            if loc
                .locations
                .iter()
                .any(|location| location.folder == inbox)
            {
                return Ok(MoveOutcome::default());
            }
            self.move_message(loc, inbox).await
        })
    }
    fn fetch_raw_message<'a>(&'a self, _loc: &'a MessageLocation) -> ProviderFuture<'a, Vec<u8>> {
        unsupported()
    }
    fn fetch_body<'a>(
        &'a self,
        loc: &'a MessageLocation,
    ) -> ProviderFuture<'a, simplemail_mime::BodySource> {
        Box::pin(async move {
            self.fetch_raw_message(loc)
                .await
                .map(simplemail_mime::BodySource::Raw)
        })
    }
    fn fetch_attachment<'a>(
        &'a self,
        _loc: &'a MessageLocation,
        _part_id: &'a str,
    ) -> ProviderFuture<'a, Vec<u8>> {
        unsupported()
    }
    fn upsert_remote_draft<'a>(
        &'a self,
        _existing_ref: Option<&'a str>,
        _raw_mime: &'a [u8],
        _rfc_message_id: &'a str,
    ) -> ProviderFuture<'a, DraftUploadOutcome> {
        unsupported()
    }
    fn delete_remote_draft<'a>(&'a self, _remote_ref: &'a str) -> ProviderFuture<'a, ()> {
        unsupported()
    }
    fn gmail_draft_message_id<'a>(
        &'a self,
        _remote_ref: &'a str,
    ) -> ProviderFuture<'a, Option<String>> {
        unsupported()
    }
    fn send_raw_message<'a>(
        &'a self,
        _envelope_from: &'a str,
        _envelope_to: &'a [String],
        _raw_mime: &'a [u8],
        _rfc_message_id: &'a str,
        _subject: Option<&'a str>,
        _sent_autosave: Option<bool>,
    ) -> ProviderFuture<'a, SendOutcome> {
        unsupported()
    }
    fn find_sent_by_message_id<'a>(&'a self, _rfc_message_id: &'a str) -> ProviderFuture<'a, bool> {
        unsupported()
    }
}

pub const GMAIL_ARCHIVE: &str = "simplemail:archive";
pub const SNOOZED_FOLDER: &str = "SimpleMail/Snoozed";

pub fn imap_personal_folder_name<'a>(folders: &'a [RemoteFolder], name: &str) -> (String, &'a str) {
    let delimiter = folders
        .iter()
        .find(|f| f.remote_name.eq_ignore_ascii_case("INBOX"))
        .and_then(|f| f.delimiter.as_deref())
        .or_else(|| folders.iter().find_map(|f| f.delimiter.as_deref()))
        .unwrap_or("/");
    let mut folders = folders
        .iter()
        .filter(|f| !f.remote_name.eq_ignore_ascii_case("INBOX"))
        .peekable();
    let inbox_namespace = folders.peek().is_some()
        && folders.all(|f| {
            f.remote_name
                .split_once(delimiter)
                .is_some_and(|(parent, _)| parent.eq_ignore_ascii_case("INBOX"))
        });
    let path = name.replace('/', delimiter);
    (
        if inbox_namespace {
            format!("INBOX{delimiter}{path}")
        } else {
            path
        },
        delimiter,
    )
}

pub fn gmail_in_archive(labels: impl IntoIterator<Item = impl AsRef<str>>) -> bool {
    !labels.into_iter().any(|label| {
        matches!(
            label.as_ref(),
            "INBOX" | "SENT" | "DRAFT" | "SPAM" | "TRASH"
        )
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncStatus {
    Syncing,
    Idle,
    Paused,
    BackingOff,
    AuthRequired,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToastLevel {
    Warning,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MailEvent {
    AccountsUpdated,
    FoldersUpdated {
        account_id: String,
    },
    MessagesUpdated {
        account_id: String,
        folder_ids: Vec<i64>,
    },
    NewMessages {
        account_id: String,
        message_ids: Vec<i64>,
    },
    DraftsUpdated {
        account_id: String,
    },
    OutboxUpdated {
        account_id: String,
    },
    OutboxSent {
        account_id: String,
        outbox_id: i64,
        rfc_message_id: String,
    },
    OutboxFailed {
        account_id: String,
        outbox_id: i64,
        error: String,
    },
    AccountAuthError {
        account_id: String,
        message: String,
    },
    SyncStatusChanged {
        account_id: String,
        status: SyncStatus,
    },
    Toast {
        level: ToastLevel,
        message: String,
    },
}

pub trait EventSink: Send + Sync {
    fn emit(&self, event: MailEvent);
}

impl EventSink for broadcast::Sender<MailEvent> {
    fn emit(&self, event: MailEvent) {
        let _ = self.send(event);
    }
}

pub(crate) async fn cancelled(rx: &mut watch::Receiver<bool>) {
    let _ = rx.wait_for(|value| *value).await;
}

pub(crate) fn backoff(base: Duration, max: Duration, failures: u32) -> Duration {
    base.saturating_mul(1 << failures.saturating_sub(1).min(30))
        .min(max)
}

pub fn gmail_move_source<'a>(
    labels: impl IntoIterator<Item = &'a str>,
    destination: &str,
) -> Option<&'a str> {
    let mut labels = labels.into_iter().filter(|label| {
        *label != destination
            && !matches!(
                *label,
                GMAIL_ARCHIVE
                    | "UNREAD"
                    | "STARRED"
                    | "IMPORTANT"
                    | "SENT"
                    | "DRAFT"
                    | "CATEGORY_PERSONAL"
                    | "CATEGORY_SOCIAL"
                    | "CATEGORY_PROMOTIONS"
                    | "CATEGORY_UPDATES"
                    | "CATEGORY_FORUMS"
            )
    });
    let first = labels.next()?;
    let preferred = if destination == "INBOX" {
        "TRASH"
    } else {
        "INBOX"
    };
    if first == preferred || labels.any(|label| label == preferred) {
        Some(preferred)
    } else {
        Some(first)
    }
}
