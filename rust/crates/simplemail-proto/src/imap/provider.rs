use std::{fmt::Debug, sync::Arc, time::Duration};

use async_imap::{
    Session,
    error::Error as ImapError,
    imap_proto::{
        AttributeValue, BodyStructure, MailboxDatum, MessageSection, RequestId, Response,
        ResponseCode, SectionPath, Status, rfc4315::UidSetMember,
    },
    types::{Capabilities, Capability, NameAttribute},
};
use futures_util::StreamExt;
use simplemail_core::{
    provider::{
        DraftUploadOutcome, FolderRole, FolderSnapshot, IdleEvent, ImapCursor, ImapDelta,
        ImapFlags, ImapFolderSearchHits, MailProvider, MessageLocation, MessageMetadata,
        MoveOutcome, ProviderError, ProviderFuture, ProviderResult, REMOTE_SEARCH_LIMIT,
        REMOTE_SEARCH_TIMEOUT, RemoteFolder, RemoteLocation, RemoteMessageState, RemoteSearchHits,
        RemoteSearchKnown, RemoteSearchPage, SNOOZED_FOLDER, SendOutcome,
    },
    sync::SYNC_WINDOW,
};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::TcpStream,
    sync::{Mutex, Notify, OwnedSemaphorePermit, watch},
    task::AbortHandle,
    time::{Instant, timeout},
};
use tokio_rustls::client::TlsStream;

use crate::{
    account::{AccountBudget, DirectAccount, DirectConfig},
    metadata::header_metadata,
    transport::{BULK_TIMEOUT, TIMEOUT},
};

mod body;
mod compose;

type ImapSession = Session<TlsStream<TcpStream>>;

const WORKER_IDLE: Duration = Duration::from_secs(15);
const LOGOUT_TIMEOUT: Duration = Duration::from_secs(1);
const MOVE_DESTINATION_TIMEOUT: Duration = Duration::from_secs(5);
const COMMAND_REJECTED: &str = "IMAP server rejected the command or mailbox";
const FLAT_SNOOZED_FOLDER: &str = "SimpleMail Snoozed";

struct Worker {
    session: ImapSession,
    _permit: OwnedSemaphorePermit,
}

impl Worker {
    async fn logout(mut self) {
        let _ = timeout(LOGOUT_TIMEOUT, self.session.logout()).await;
    }
}

struct IdleWorker {
    worker: Worker,
    deadline: Instant,
    expiry: AbortHandle,
}

#[derive(Default)]
pub(crate) struct ImapPool {
    idle: Arc<Mutex<Option<IdleWorker>>>,
    returned: Notify,
}

impl ImapPool {
    async fn checkout(&self, account: &DirectAccount) -> ProviderResult<Worker> {
        loop {
            let returned = self.returned.notified();
            tokio::pin!(returned);
            returned.as_mut().enable();
            if let Some(cached) = self.idle.lock().await.take() {
                cached.expiry.abort();
                return Ok(cached.worker);
            }
            tokio::select! {
                permit = account.budget.connections.clone().acquire_owned() => {
                    let permit = permit.map_err(|_| disconnected())?;
                    let session = account.imap().await.map_err(connect_error)?;
                    return Ok(Worker { session, _permit: permit });
                }
                _ = &mut returned => {}
            }
        }
    }

    #[cfg(test)]
    pub(crate) async fn idle_port(&self) -> Option<u16> {
        let idle = self.idle.lock().await;
        Some(
            idle.as_ref()?
                .worker
                .session
                .get_ref()
                .get_ref()
                .0
                .local_addr()
                .ok()?
                .port(),
        )
    }

    async fn checkin(&self, worker: Worker) {
        while worker.session.unsolicited_responses.try_recv().is_ok() {}
        let mut idle = self.idle.lock().await;
        if idle.is_some() {
            tokio::spawn(worker.logout());
            return;
        }
        let deadline = Instant::now() + WORKER_IDLE;
        let weak = Arc::downgrade(&self.idle);
        let expiry = tokio::spawn(async move {
            tokio::time::sleep_until(deadline).await;
            if let Some(idle) = weak.upgrade() {
                let expired = {
                    let mut idle = idle.lock().await;
                    if idle
                        .as_ref()
                        .is_some_and(|cached| cached.deadline == deadline)
                    {
                        idle.take()
                    } else {
                        None
                    }
                };
                if let Some(expired) = expired {
                    expired.worker.logout().await;
                }
            }
        })
        .abort_handle();
        *idle = Some(IdleWorker {
            worker,
            deadline,
            expiry,
        });
        self.returned.notify_one();
    }
}

pub struct ImapProvider {
    account: Arc<DirectAccount>,
    pub disable_uidplus: bool,
    pub disable_move: bool,
    fallback_moves: Arc<Mutex<()>>,
}

impl ImapProvider {
    pub fn new(config: DirectConfig, budget: Arc<AccountBudget>) -> crate::Result<Self> {
        Ok(Self::from_account(Arc::new(DirectAccount::new(
            config, budget,
        )?)))
    }

    pub fn from_account(account: Arc<DirectAccount>) -> Self {
        Self {
            account,
            disable_uidplus: false,
            disable_move: false,
            fallback_moves: Arc::default(),
        }
    }

    async fn with_session<T>(
        &self,
        operation: impl for<'a> FnOnce(&'a mut ImapSession) -> ProviderFuture<'a, T>,
    ) -> ProviderResult<T> {
        self.with_session_timeout(TIMEOUT, operation).await
    }

    async fn with_session_timeout<T>(
        &self,
        limit: Duration,
        operation: impl for<'a> FnOnce(&'a mut ImapSession) -> ProviderFuture<'a, T>,
    ) -> ProviderResult<T> {
        let mut worker = self.account.imap_workers.checkout(&self.account).await?;
        let result = timeout(limit, operation(&mut worker.session))
            .await
            .map_err(|_| timed_out())?;
        if result.is_ok() {
            self.account.imap_workers.checkin(worker).await;
        }
        result
    }

    async fn set_flag(
        &self,
        location: &MessageLocation,
        flag: &'static str,
        value: bool,
    ) -> ProviderResult<()> {
        let location = location.clone();
        self.with_session(|session| {
            Box::pin(async move { set_flag(session, &location, flag, value).await })
        })
        .await
    }
}

fn connect_error(error: crate::Error) -> ProviderError {
    if let Some(provider) = error.downcast_ref::<ProviderError>() {
        provider.clone()
    } else if error.to_string().starts_with("IMAP login rejected") {
        ProviderError::AuthExpired("IMAP login rejected".into())
    } else if let Some(error) = error.downcast_ref::<ImapError>() {
        protocol_error_ref(error)
    } else {
        ProviderError::Transient("IMAP connection failed".into())
    }
}

fn protocol_error(error: ImapError) -> ProviderError {
    protocol_error_ref(&error)
}

fn protocol_error_ref(error: &ImapError) -> ProviderError {
    match error {
        ImapError::Io(_) | ImapError::ConnectionLost => disconnected(),
        ImapError::No(message)
            if message.to_ascii_uppercase().contains("UNAVAILABLE")
                || message.to_ascii_uppercase().contains("TRYLATER") =>
        {
            ProviderError::Transient("IMAP server temporarily unavailable".into())
        }
        ImapError::No(_) | ImapError::Bad(_) | ImapError::Validate(_) => {
            ProviderError::Permanent("IMAP server rejected the command or mailbox".into())
        }
        _ => ProviderError::Other("invalid IMAP response".into()),
    }
}

fn selection_error(folder: &str, error: ImapError) -> ProviderError {
    if matches!(&error, ImapError::No(message) | ImapError::Bad(message)
        if folder.eq_ignore_ascii_case("INBOX") && message.to_ascii_lowercase().contains("unsafe login"))
    {
        return ProviderError::AuthExpired("IMAP INBOX rejected an unsafe login".into());
    }
    let is_selection_rejection = matches!(&error, ImapError::No(_) | ImapError::Bad(_));
    match protocol_error(error) {
        ProviderError::Permanent(message) if is_selection_rejection => {
            ProviderError::MailboxUnavailable(message)
        }
        error => error,
    }
}

fn disconnected() -> ProviderError {
    ProviderError::Transient("IMAP connection closed".into())
}
fn timed_out() -> ProviderError {
    ProviderError::Transient("IMAP command timed out".into())
}
fn missing() -> ProviderError {
    ProviderError::Permanent("message is no longer in its IMAP folder".into())
}

fn has(caps: &Capabilities, capability: &str) -> bool {
    caps.iter()
        .any(|cap| matches!(cap, Capability::Atom(name) if name.eq_ignore_ascii_case(capability)))
}

fn quoted(value: &str) -> ProviderResult<String> {
    if value.chars().any(char::is_control) {
        return Err(ProviderError::Permanent("invalid IMAP string".into()));
    }
    Ok(format!(
        "\"{}\"",
        value.replace('\\', "\\\\").replace('"', "\\\"")
    ))
}

fn folder_info(
    name: &str,
    delimiter: Option<&str>,
    attributes: &[NameAttribute<'_>],
) -> RemoteFolder {
    let display_name = super::display_name(name).unwrap_or_else(|| name.into());
    let leaf = delimiter
        .and_then(|d| display_name.rsplit_once(d))
        .map_or(display_name.as_str(), |(_, leaf)| leaf);
    let archive_name = under_inbox(&display_name, delimiter);
    let fallback = match leaf.to_lowercase().as_str() {
        "inbox" | "收件箱" | "受信トレイ" | "posteingang" => Some(FolderRole::Inbox),
        "sent" | "sent mail" | "sent messages" | "sent items" | "已发送" | "已发送邮件"
        | "送信済み" | "gesendet" => Some(FolderRole::Sent),
        "drafts" | "draft" | "草稿" | "草稿箱" | "下書き" | "entwürfe" => {
            Some(FolderRole::Drafts)
        }
        "trash" | "deleted" | "deleted items" | "deleted messages" | "已删除" | "废纸篓"
        | "ゴミ箱" | "papierkorb" => Some(FolderRole::Trash),
        "spam" | "junk" | "junk e-mail" | "垃圾邮件" | "垃圾箱" | "迷惑メール" => {
            Some(FolderRole::Junk)
        }
        "archive" | "archives" | "存档" | "归档"
            if !delimiter.is_some_and(|d| archive_name.contains(d)) =>
        {
            Some(FolderRole::Archive)
        }
        "starred" | "flagged" | "星标邮件" => Some(FolderRole::Starred),
        "important" | "重要邮件" => Some(FolderRole::Important),
        _ => None,
    };
    let special = attributes.iter().find_map(|attr| match attr {
        NameAttribute::Sent => Some(FolderRole::Sent),
        NameAttribute::Drafts => Some(FolderRole::Drafts),
        NameAttribute::Trash => Some(FolderRole::Trash),
        NameAttribute::Junk => Some(FolderRole::Junk),
        NameAttribute::Archive => Some(FolderRole::Archive),
        NameAttribute::Flagged => Some(FolderRole::Starred),
        NameAttribute::Extension(s) if s.eq_ignore_ascii_case("\\Important") => {
            Some(FolderRole::Important)
        }
        _ => None,
    });
    let snoozed_name = SNOOZED_FOLDER.replace('/', delimiter.unwrap_or("/"));
    let is_flat_snoozed =
        name == FLAT_SNOOZED_FOLDER && !delimiter.is_some_and(|delimiter| name.contains(delimiter));
    RemoteFolder {
        remote_name: name.into(),
        display_name,
        role: if under_inbox(name, delimiter) == snoozed_name || is_flat_snoozed {
            Some(FolderRole::Snoozed)
        } else {
            special.or(fallback)
        },
        delimiter: delimiter.map(str::to_owned),
    }
}

fn under_inbox<'a>(name: &'a str, delimiter: Option<&str>) -> &'a str {
    delimiter
        .and_then(|d| name.split_once(d))
        .filter(|(parent, _)| parent.eq_ignore_ascii_case("INBOX"))
        .map_or(name, |(_, child)| child)
}

async fn list_folders<T: AsyncRead + AsyncWrite + Unpin + Debug + Send>(
    session: &mut Session<T>,
) -> ProviderResult<Vec<RemoteFolder>> {
    let caps = session.capabilities().await.map_err(protocol_error)?;
    if has(&caps, "SPECIAL-USE") {
        match list_mailboxes(session, "LIST \"\" \"*\" RETURN (SPECIAL-USE)").await {
            // Some servers advertise SPECIAL-USE but reject LIST-EXTENDED.
            Err(ProviderError::Permanent(_)) => {}
            result => return result,
        }
    }
    list_mailboxes(session, "LIST \"\" \"*\"").await
}

fn preferred_snoozed_folder(folders: &[RemoteFolder]) -> Option<&RemoteFolder> {
    folders
        .iter()
        .filter(|folder| folder.role == Some(FolderRole::Snoozed))
        .min_by_key(|folder| {
            let name = folder.remote_name.as_str();
            (name == FLAT_SNOOZED_FOLDER, name)
        })
}

async fn ensure_snoozed_folder<T: AsyncRead + AsyncWrite + Unpin + Debug + Send>(
    session: &mut Session<T>,
) -> ProviderResult<RemoteFolder> {
    let folders = list_folders(session).await?;
    if let Some(folder) = preferred_snoozed_folder(&folders) {
        return Ok(folder.clone());
    }
    let (nested, delimiter) =
        simplemail_core::provider::imap_personal_folder_name(&folders, SNOOZED_FOLDER);
    let mut name = nested.as_str();
    loop {
        let error = match session.create(name).await {
            Ok(()) => return Ok(folder_info(name, Some(delimiter), &[])),
            Err(error) => error,
        };
        // QQ reports an invalid parent when it rejects a nested CREATE.
        let invalid_parent = matches!(&error, ImapError::No(message)
            if message.to_ascii_lowercase().contains("invalid top folder"));
        let error = protocol_error(error);
        if !matches!(error, ProviderError::Permanent(_)) {
            return Err(error);
        }
        // Another client may have created a snoozed mailbox since LIST.
        if let Some(folder) = preferred_snoozed_folder(&list_folders(session).await?) {
            return Ok(folder.clone());
        }
        if !invalid_parent || name == FLAT_SNOOZED_FOLDER || FLAT_SNOOZED_FOLDER.contains(delimiter)
        {
            return Err(error);
        }
        name = FLAT_SNOOZED_FOLDER;
    }
}

async fn list_mailboxes<T: AsyncRead + AsyncWrite + Unpin + Debug + Send>(
    session: &mut Session<T>,
    command: &str,
) -> ProviderResult<Vec<RemoteFolder>> {
    let mut folders = Vec::new();
    let mut archive_priority = 0;
    read_command(session, command, None, |response| {
        if let Response::MailboxData(MailboxDatum::List(data)) = response
            && !data.name_attributes.contains(&NameAttribute::NoSelect)
        {
            let mut folder =
                folder_info(&data.name, data.delimiter.as_deref(), &data.name_attributes);
            if folder.role == Some(FolderRole::Archive) {
                let priority = if data.name_attributes.contains(&NameAttribute::Archive) {
                    3
                } else if under_inbox(&data.name, data.delimiter.as_deref()) == data.name {
                    2
                } else {
                    1
                };
                if priority > archive_priority {
                    for prior in &mut folders {
                        demote_archive(prior);
                    }
                    archive_priority = priority;
                } else if priority < archive_priority {
                    demote_archive(&mut folder);
                }
            }
            folders.push(folder);
        }
    })
    .await?;
    Ok(folders)
}

fn demote_archive(folder: &mut RemoteFolder) {
    if folder.role == Some(FolderRole::Archive) {
        folder.role = None;
    }
}

const RICH_FETCH: &str = "(UID FLAGS INTERNALDATE BODYSTRUCTURE BODY.PEEK[HEADER.FIELDS (MESSAGE-ID SUBJECT FROM TO CC DATE REFERENCES IN-REPLY-TO LIST-UNSUBSCRIBE PRECEDENCE)])";
const HEADER_FETCH: &str = "(UID FLAGS INTERNALDATE BODY.PEEK[HEADER.FIELDS (MESSAGE-ID SUBJECT FROM TO CC DATE REFERENCES IN-REPLY-TO LIST-UNSUBSCRIBE PRECEDENCE)])";

// The async-imap FETCH/SEARCH streams stop at the tag without exposing its status.
async fn read_command<T: AsyncRead + AsyncWrite + Unpin + Debug + Send>(
    session: &mut Session<T>,
    command: &str,
    parse_error: Option<&'static str>,
    response: impl FnMut(&Response<'_>) + Send,
) -> ProviderResult<()> {
    let tag = session.run_command(command).await.map_err(protocol_error)?;
    read_tagged(session, tag, parse_error, response).await
}

async fn read_tagged<T: AsyncRead + AsyncWrite + Unpin + Debug + Send>(
    session: &mut Session<T>,
    tag: RequestId,
    parse_error: Option<&'static str>,
    mut response: impl FnMut(&Response<'_>) + Send,
) -> ProviderResult<()> {
    while let Some(data) = session.read_response().await.map_err(|error| {
        if let Some(reason) = parse_error
            && error.kind() == std::io::ErrorKind::Other
        {
            ProviderError::Other(reason.into())
        } else {
            disconnected()
        }
    })? {
        let parsed = data.parsed();
        response(parsed);
        match parsed {
            Response::Done {
                tag: returned,
                status,
                outcome,
            } if *returned == tag => {
                return match status {
                    Status::Ok => Ok(()),
                    Status::No
                        if outcome.information.as_ref().is_some_and(|info| {
                            let info = info.to_ascii_uppercase();
                            info.contains("UNAVAILABLE") || info.contains("TRYLATER")
                        }) =>
                    {
                        Err(ProviderError::Transient(
                            "IMAP server temporarily unavailable".into(),
                        ))
                    }
                    Status::No | Status::Bad => {
                        Err(ProviderError::Permanent(COMMAND_REJECTED.into()))
                    }
                    _ => Err(disconnected()),
                };
            }
            Response::Data {
                status: Status::Bye,
                ..
            } => return Err(disconnected()),
            _ => {}
        }
    }
    Err(disconnected())
}

async fn checked_fetch<T: AsyncRead + AsyncWrite + Unpin + Debug + Send, R: Send>(
    session: &mut Session<T>,
    command: &str,
    map: impl FnMut(u32, &[AttributeValue<'_>]) -> Option<R> + Send,
) -> ProviderResult<Vec<R>> {
    checked_fetch_with_parse_error(session, command, None, map).await
}

async fn checked_fetch_with_parse_error<
    T: AsyncRead + AsyncWrite + Unpin + Debug + Send,
    R: Send,
>(
    session: &mut Session<T>,
    command: &str,
    parse_error: Option<&'static str>,
    mut map: impl FnMut(u32, &[AttributeValue<'_>]) -> Option<R> + Send,
) -> ProviderResult<Vec<R>> {
    let mut result = Vec::new();
    read_command(session, command, parse_error, |response| {
        if let Response::Fetch(_, attrs) = response
            && let Some(uid) = attrs.iter().find_map(|attr| match attr {
                AttributeValue::Uid(uid) => Some(*uid),
                _ => None,
            })
            && let Some(value) = map(uid, attrs)
        {
            result.push(value);
        }
    })
    .await?;
    Ok(result)
}

fn flags(attrs: &[AttributeValue<'_>]) -> Option<(bool, bool, bool)> {
    let flags = attrs.iter().find_map(|attr| match attr {
        AttributeValue::Flags(flags) => Some(flags),
        _ => None,
    })?;
    let contains = |name: &str| flags.iter().any(|flag| flag.eq_ignore_ascii_case(name));
    Some((
        contains("\\Seen"),
        contains("\\Flagged"),
        contains("\\Deleted"),
    ))
}

fn header<'a>(attrs: &'a [AttributeValue<'_>]) -> Option<&'a [u8]> {
    attrs.iter().find_map(|attr| match attr {
        AttributeValue::BodySection {
            section: Some(SectionPath::Full(MessageSection::Header)),
            data: Some(data),
            ..
        }
        | AttributeValue::Rfc822Header(Some(data)) => Some(data.as_ref()),
        _ => None,
    })
}

fn attachments(body: &BodyStructure<'_>) -> bool {
    let common = match body {
        BodyStructure::Basic { common, .. } | BodyStructure::Text { common, .. } => common,
        BodyStructure::Message { common, body, .. } => {
            if attachments(body) {
                return true;
            }
            common
        }
        BodyStructure::Multipart { common, bodies, .. } => {
            if bodies.iter().any(attachments) {
                return true;
            }
            common
        }
    };
    common.disposition.as_ref().is_some_and(|disp| {
        disp.ty.eq_ignore_ascii_case("ATTACHMENT")
            || disp
                .params
                .iter()
                .flatten()
                .any(|(name, _)| name.eq_ignore_ascii_case("FILENAME"))
    }) || common
        .ty
        .params
        .iter()
        .flatten()
        .any(|(name, _)| name.eq_ignore_ascii_case("NAME"))
}

fn fetch_metadata(attrs: &[AttributeValue<'_>]) -> Option<MessageMetadata> {
    let mut data = header_metadata(header(attrs)?);
    if let Some((read, starred, _)) = flags(attrs) {
        data.is_read = read;
        data.is_starred = starred;
    }
    for attr in attrs {
        match attr {
            AttributeValue::InternalDate(date) => {
                let date = date.replacen('-', " ", 2);
                if let Some(date) = mail_parser::DateTime::parse_rfc822(&date) {
                    data.received_at = date.to_timestamp();
                }
            }
            AttributeValue::BodyStructure(body) => data.has_attachments = attachments(body),
            _ => {}
        }
    }
    Some(data)
}

async fn sync_folder<T: AsyncRead + AsyncWrite + Unpin + Debug + Send>(
    session: &mut Session<T>,
    folder: &str,
    cursor: ImapCursor,
    fetch: &str,
) -> ProviderResult<ImapDelta> {
    let caps = session.capabilities().await.map_err(protocol_error)?;
    let condstore = has(&caps, "CONDSTORE");
    let mailbox = if condstore {
        session.select_condstore(folder).await
    } else {
        session.examine(folder).await
    }
    .map_err(|error| selection_error(folder, error))?;
    let large_gap = cursor
        .uid_next
        .zip(mailbox.uid_next)
        .is_some_and(|(local, remote)| remote.saturating_sub(local) > SYNC_WINDOW as u32);
    let missing_remote_cursor = mailbox.uid_next.is_none();
    let reset = cursor.uid_validity != mailbox.uid_validity
        || cursor.uid_next.is_none()
        || large_gap
        || missing_remote_cursor
        || mailbox
            .highest_modseq
            .zip(cursor.highest_modseq)
            .is_some_and(|(actual, old)| actual < old);
    let mut delta = ImapDelta {
        cursor: ImapCursor {
            uid_validity: mailbox.uid_validity,
            uid_next: mailbox.uid_next,
            highest_modseq: mailbox.highest_modseq,
        },
        reset,
        suppress_arrivals: large_gap || (missing_remote_cursor && cursor.uid_next.is_some()),
        complete_membership: mailbox.exists as usize <= SYNC_WINDOW,
        ..Default::default()
    };
    if mailbox.exists == 0 {
        delta.recent_uids = Some(vec![]);
        return Ok(delta);
    }
    let recent = format!(
        "{}:{}",
        mailbox.exists.saturating_sub(SYNC_WINDOW as u32 - 1).max(1),
        mailbox.exists
    );
    let parse_error = (fetch == RICH_FETCH).then_some(body::UNPARSEABLE_STRUCTURE);
    if reset {
        let mut known = Vec::new();
        delta.messages = checked_fetch_with_parse_error(
            session,
            &format!("FETCH {recent} {fetch}"),
            parse_error,
            |uid, attrs| {
                known.push(uid);
                fetch_metadata(attrs).map(|data| (uid, data))
            },
        )
        .await?;
        delta.recent_uids = Some(known);
        return Ok(delta);
    }
    let next = cursor.uid_next.expect("reset checked");
    let remote_next = mailbox.uid_next.expect("reset checked");
    if remote_next > next {
        delta.messages = checked_fetch_with_parse_error(
            session,
            &format!("UID FETCH {next}:{} {fetch}", remote_next - 1),
            parse_error,
            |uid, attrs| {
                if (next..remote_next).contains(&uid) {
                    fetch_metadata(attrs).map(|data| (uid, data))
                } else {
                    None
                }
            },
        )
        .await?;
    }
    let changed_since = cursor
        .highest_modseq
        .filter(|_| condstore && mailbox.highest_modseq.is_some());
    if let Some(modseq) = changed_since {
        delta.flags = checked_fetch(
            session,
            &format!("UID FETCH 1:* (UID FLAGS) (CHANGEDSINCE {modseq})"),
            imap_flags,
        )
        .await?;
    }
    let attrs = if changed_since.is_some() {
        "(UID)"
    } else {
        "(UID FLAGS)"
    };
    delta.recent_uids = Some(
        checked_fetch(session, &format!("FETCH {recent} {attrs}"), |uid, attrs| {
            if changed_since.is_none()
                && let Some(flags) = imap_flags(uid, attrs)
            {
                delta.flags.push(flags);
            }
            Some(uid)
        })
        .await?,
    );
    Ok(delta)
}

fn imap_flags(uid: u32, attrs: &[AttributeValue<'_>]) -> Option<ImapFlags> {
    let (is_read, is_starred, _) = flags(attrs)?;
    Some(ImapFlags {
        uid,
        is_read,
        is_starred,
    })
}

async fn search_uids<T: AsyncRead + AsyncWrite + Unpin + Debug + Send>(
    session: &mut Session<T>,
    query: &str,
) -> ProviderResult<Vec<u32>> {
    let mut found = Vec::new();
    read_command(session, &format!("UID SEARCH {query}"), None, |response| {
        if let Response::MailboxData(MailboxDatum::Search(uids)) = response {
            found.extend_from_slice(uids);
        }
    })
    .await?;
    Ok(found)
}

async fn folder_snapshot<T: AsyncRead + AsyncWrite + Unpin + Debug + Send>(
    session: &mut Session<T>,
    folder: &str,
    writable: bool,
) -> ProviderResult<FolderSnapshot> {
    let mailbox = if writable {
        session.select(folder).await
    } else {
        session.examine(folder).await
    }
    .map_err(|error| selection_error(folder, error))?;
    let validity = mailbox
        .uid_validity
        .filter(|v| *v != 0)
        .ok_or_else(|| ProviderError::Other("IMAP 未提供 UIDVALIDITY".into()))?;
    // As in folder sync, an empty selection has no UIDs to search or delete.
    if mailbox.exists == 0 {
        return Ok(FolderSnapshot::Imap {
            validity,
            uids: Vec::new(),
        });
    }
    let mut uids = search_uids(session, "ALL").await?;
    uids.sort_unstable();
    uids.dedup();
    if uids.len() != mailbox.exists as usize || uids.first() == Some(&0) {
        // Check incomplete SEARCH results independently without fetching message bodies.
        let mut fetched = checked_fetch(session, "UID FETCH 1:* (UID)", |uid, _| Some(uid)).await?;
        fetched.sort_unstable();
        fetched.dedup();
        if fetched.len() != mailbox.exists as usize
            || fetched.first() == Some(&0)
            || uids
                .iter()
                .any(|uid| *uid != 0 && fetched.binary_search(uid).is_err())
        {
            return Err(ProviderError::Other("文件夹内容已变化，请重新确认".into()));
        }
        uids = fetched;
    }
    Ok(FolderSnapshot::Imap { validity, uids })
}

async fn empty_folder<T: AsyncRead + AsyncWrite + Unpin + Debug + Send>(
    session: &mut Session<T>,
    folder: &str,
    expected: Option<&FolderSnapshot>,
    disable_uidplus: bool,
) -> ProviderResult<()> {
    let current = folder_snapshot(session, folder, true).await?;
    if expected.is_some_and(|saved| *saved != current) {
        return Err(ProviderError::Permanent(
            "文件夹内容已变化，请重新确认".into(),
        ));
    }
    let FolderSnapshot::Imap { validity, uids } = current else {
        unreachable!()
    };
    if uids.is_empty() {
        return Ok(());
    }
    let caps = session.capabilities().await.map_err(protocol_error)?;
    let uidplus = !disable_uidplus && (has(&caps, "UIDPLUS") || has(&caps, "IMAP4rev2"));
    // ALL includes every live UID up to this point. Newly delivered UIDs must be higher.
    let range = format!("1:{}", uids.last().unwrap());
    session
        .run_command_and_check_ok(format!("UID STORE {range} +FLAGS.SILENT (\\Deleted)"))
        .await
        .map_err(protocol_error)?;
    let expunge = if uidplus {
        format!("UID EXPUNGE {range}")
    } else {
        let mut deleted = search_uids(session, "DELETED").await?;
        deleted.sort_unstable();
        if deleted != uids {
            return Err(ProviderError::Other(
                "待永久删除的邮件已变化，已停止清空".into(),
            ));
        }
        "EXPUNGE".into()
    };
    session
        .run_command_and_check_ok(expunge)
        .await
        .map_err(protocol_error)?;
    if !matches!(folder_snapshot(session, folder, false).await?,
        FolderSnapshot::Imap { validity: epoch, uids } if epoch == validity && uids.is_empty())
    {
        return Err(ProviderError::Other(
            "文件夹仍有邮件或已重建，请刷新后重新确认".into(),
        ));
    }
    Ok(())
}

async fn utf8_search<T: AsyncRead + AsyncWrite + Unpin + Debug + Send>(
    session: &mut Session<T>,
    query: &str,
) -> ProviderResult<Vec<u32>> {
    let literal = format!("{{{}}}", query.len());
    let (request, pieces) = if query.is_ascii() {
        let q = quoted(query)?;
        (
            format!("UID SEARCH CHARSET UTF-8 OR SUBJECT {q} OR FROM {q} TEXT {q}"),
            None,
        )
    } else {
        (
            format!("UID SEARCH CHARSET UTF-8 OR SUBJECT {literal}"),
            Some([
                format!("{query} OR FROM {literal}"),
                format!("{query} TEXT {literal}"),
                query.to_owned(),
            ]),
        )
    };
    let mut pieces = pieces.into_iter().flatten();
    let tag = session.run_command(request).await.map_err(protocol_error)?;
    let mut found = Vec::new();
    while let Some(data) = session.read_response().await.map_err(|_| disconnected())? {
        match data.parsed() {
            Response::Continue { .. } => {
                let piece = pieces.next().ok_or_else(|| {
                    ProviderError::Other("Unexpected IMAP search continuation".into())
                })?;
                session
                    .run_command_untagged(piece)
                    .await
                    .map_err(protocol_error)?;
            }
            Response::MailboxData(MailboxDatum::Search(uids)) => found.extend_from_slice(uids),
            Response::Done {
                tag: returned,
                status,
                outcome,
            } if *returned == tag => {
                return match status {
                    Status::Ok => Ok(found),
                    Status::Bad | Status::No
                        if matches!(outcome.code, Some(ResponseCode::BadCharset(_)))
                            || outcome.information.as_ref().is_some_and(|info| {
                                info.to_ascii_uppercase().contains("CHARSET")
                            }) =>
                    {
                        Err(ProviderError::UnsupportedSearchCharset)
                    }
                    Status::No => Err(protocol_error(ImapError::No(
                        outcome.information.as_deref().unwrap_or_default().into(),
                    ))),
                    Status::Bad => Err(protocol_error(ImapError::Bad(
                        outcome.information.as_deref().unwrap_or_default().into(),
                    ))),
                    _ => Err(disconnected()),
                };
            }
            Response::Data {
                status: Status::Bye,
                ..
            } => return Err(disconnected()),
            _ => {}
        }
    }
    Err(disconnected())
}

async fn search_mailbox<T: AsyncRead + AsyncWrite + Unpin + Debug + Send>(
    session: &mut Session<T>,
    folder: RemoteFolder,
    query: &str,
    known: &RemoteSearchKnown,
    limit: usize,
    attributes: &str,
) -> ProviderResult<ImapFolderSearchHits> {
    if query.chars().any(char::is_control) {
        return Err(ProviderError::Permanent("Invalid IMAP search text".into()));
    }
    let mailbox = session
        .examine(&folder.remote_name)
        .await
        .map_err(|error| selection_error(&folder.remote_name, error))?;
    let uid_validity = mailbox
        .uid_validity
        .ok_or_else(|| ProviderError::Other("IMAP mailbox did not report UIDVALIDITY".into()))?;
    if mailbox.exists == 0 {
        return Ok(ImapFolderSearchHits {
            folder,
            uid_validity,
            messages: Vec::new(),
        });
    }
    let mut uids = match utf8_search(session, query).await {
        Err(ProviderError::UnsupportedSearchCharset) if query.is_ascii() => {
            let q = quoted(query)?;
            search_uids(session, &format!("OR SUBJECT {q} OR FROM {q} TEXT {q}")).await?
        }
        result => result?,
    };
    uids.sort_unstable_by(|a, b| b.cmp(a));
    uids.dedup();
    if let Some((epoch, existing)) = known.imap_uids.get(&folder.remote_name)
        && *epoch == uid_validity
    {
        uids.retain(|uid| !existing.contains(uid));
    }
    uids.truncate(limit);
    let mut messages = Vec::new();
    if !uids.is_empty() {
        let sequence = uids
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(",");
        messages = checked_fetch_with_parse_error(
            session,
            &format!("UID FETCH {sequence} {attributes}"),
            (attributes == RICH_FETCH).then_some(body::UNPARSEABLE_STRUCTURE),
            |uid, attrs| {
                uids.contains(&uid)
                    .then(|| fetch_metadata(attrs))
                    .flatten()
                    .map(|metadata| (uid, metadata))
            },
        )
        .await?;
        messages.sort_unstable_by_key(|(uid, _)| std::cmp::Reverse(*uid));
        messages.dedup_by_key(|(uid, _)| *uid);
    }
    Ok(ImapFolderSearchHits {
        folder,
        uid_validity,
        messages,
    })
}

pub(super) async fn search_rfc_matches<T: AsyncRead + AsyncWrite + Unpin + Debug + Send>(
    session: &mut Session<T>,
    rfc: &str,
) -> ProviderResult<Vec<u32>> {
    let rfc = rfc.trim_matches(['<', '>']);
    if rfc.is_empty() {
        return Ok(Vec::new());
    }
    let mut matches = search_uids(session, &format!("HEADER Message-ID {}", quoted(rfc)?)).await?;
    if matches.is_empty() {
        return Ok(Vec::new());
    }
    matches.sort_unstable();
    matches.dedup();
    let ids = matches
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(",");
    checked_fetch(
        session,
        &format!("UID FETCH {ids} (UID BODY.PEEK[HEADER.FIELDS (MESSAGE-ID)])"),
        |uid, attrs| message_id_matches(attrs, rfc).then_some(uid),
    )
    .await
}

fn message_id_matches(attrs: &[AttributeValue<'_>], rfc: &str) -> bool {
    let rfc = rfc.trim_matches(['<', '>']);
    !rfc.is_empty()
        && header(attrs)
            .and_then(|data| mail_parser::MessageParser::default().parse_headers(data))
            .is_some_and(|parsed| parsed.message_id() == Some(rfc))
}

async fn search_rfc<T: AsyncRead + AsyncWrite + Unpin + Debug + Send>(
    session: &mut Session<T>,
    rfc: &str,
) -> ProviderResult<Option<u32>> {
    match search_rfc_matches(session, rfc).await?.as_slice() {
        [uid] => Ok(Some(*uid)),
        _ => Ok(None),
    }
}

struct SelectedMessage {
    location: RemoteLocation,
    uid: u32,
    is_read: bool,
    is_starred: bool,
    deleted: bool,
    verified_stale_uid: bool,
}

impl SelectedMessage {
    fn into_state(self) -> RemoteMessageState {
        RemoteMessageState {
            is_read: self.is_read,
            is_starred: self.is_starred,
            locations: vec![self.location],
        }
    }
}

async fn select_location<T: AsyncRead + AsyncWrite + Unpin + Debug + Send>(
    session: &mut Session<T>,
    location: &MessageLocation,
    writable: bool,
) -> ProviderResult<Option<SelectedMessage>> {
    let mut unverified = false;
    for loc in &location.locations {
        let selected = if writable {
            session.select(&loc.folder).await
        } else {
            session.examine(&loc.folder).await
        };
        let mailbox = match selected.map_err(|error| selection_error(&loc.folder, error)) {
            Ok(mailbox) => mailbox,
            Err(ProviderError::MailboxUnavailable(_)) if !writable => continue,
            Err(ProviderError::MailboxUnavailable(_)) => return Err(missing()),
            Err(error) => return Err(error),
        };
        let same_epoch = mailbox.uid_validity.is_some() && mailbox.uid_validity == loc.uid_validity;
        let stale_uid = mailbox.uid_validity.is_some()
            && loc.uid_validity.is_some()
            && loc.uid.is_some()
            && !same_epoch;
        unverified |= stale_uid;
        let (uid, verify_id) = if same_epoch && loc.uid.is_some() {
            (loc.uid, None)
        } else if let Some(rfc) = &location.rfc_message_id {
            let matches = match search_rfc_matches(session, rfc).await {
                Err(ProviderError::Permanent(_)) if writable && stale_uid => continue,
                result => result?,
            };
            match matches.as_slice() {
                [uid] => (Some(*uid), None),
                // Some servers miss exact Message-IDs in SEARCH. The stale UID is only a read hint.
                [] if stale_uid => (loc.uid, Some(rfc.as_str())),
                _ => (None, None),
            }
        } else {
            (None, None)
        };
        if let Some(uid) = uid {
            let attributes = if verify_id.is_some() {
                "(UID FLAGS BODY.PEEK[HEADER.FIELDS (MESSAGE-ID)])"
            } else {
                "(UID FLAGS)"
            };
            let mut messages = match checked_fetch(
                session,
                &format!("UID FETCH {uid} {attributes}"),
                |found, attrs| {
                    if found == uid && verify_id.is_none_or(|rfc| message_id_matches(attrs, rfc)) {
                        flags(attrs)
                    } else {
                        None
                    }
                },
            )
            .await
            {
                Err(ProviderError::Permanent(_)) if writable && stale_uid => continue,
                result => result?,
            };
            if let Some((is_read, is_starred, deleted)) = messages.pop() {
                return Ok(Some(SelectedMessage {
                    location: RemoteLocation {
                        folder: loc.folder.clone(),
                        uid_validity: mailbox.uid_validity,
                        uid: Some(uid),
                    },
                    uid,
                    is_read,
                    is_starred,
                    deleted,
                    verified_stale_uid: verify_id.is_some(),
                }));
            }
        }
    }
    if writable && unverified {
        Err(ProviderError::Transient(
            "IMAP message could not be verified after UIDVALIDITY changed".into(),
        ))
    } else {
        Ok(None)
    }
}

async fn set_flag<T: AsyncRead + AsyncWrite + Unpin + Debug + Send>(
    session: &mut Session<T>,
    location: &MessageLocation,
    flag: &str,
    value: bool,
) -> ProviderResult<()> {
    let uid = select_location(session, location, true)
        .await?
        .ok_or_else(missing)?
        .uid;
    let command = format!(
        "UID STORE {uid} {}FLAGS.SILENT ({flag})",
        if value { '+' } else { '-' }
    );
    session
        .run_command_and_check_ok(command)
        .await
        .map_err(protocol_error)
}

fn single_uid(set: &[UidSetMember]) -> Option<u32> {
    match set {
        [UidSetMember::Uid(uid)] => Some(*uid),
        [UidSetMember::UidRange(range)] if range.start() == range.end() => Some(*range.start()),
        _ => None,
    }
}

fn unresolved_move() -> MoveOutcome {
    MoveOutcome {
        needs_relocate: true,
        ..Default::default()
    }
}

async fn copy_or_move<T: AsyncRead + AsyncWrite + Unpin + Debug + Send>(
    session: &mut Session<T>,
    uid: u32,
    folder: &str,
    command: &str,
) -> ProviderResult<MoveOutcome> {
    let command = format!("UID {command} {uid} {}", quoted(folder)?);
    let mut result = unresolved_move();
    read_command(session, &command, None, |response| {
        let code = match response {
            Response::Data {
                outcome,
                status: Status::Ok,
            }
            | Response::Done {
                outcome,
                status: Status::Ok,
                ..
            } => &outcome.code,
            _ => return,
        };
        if let Some(ResponseCode::CopyUid(validity, source, destination)) = code
            && single_uid(source) == Some(uid)
            && let Some(new_uid) = single_uid(destination)
        {
            result = MoveOutcome {
                new_uid: Some(new_uid),
                uid_validity: Some(*validity),
                needs_relocate: false,
            };
        }
    })
    .await?;
    Ok(result)
}

async fn confirm_move_destination<T: AsyncRead + AsyncWrite + Unpin + Debug + Send>(
    session: &mut Session<T>,
    folder: &str,
    uid: u32,
    reported_validity: Option<u32>,
    rfc: Option<&str>,
) -> ProviderResult<MoveOutcome> {
    let mailbox = session.examine(folder).await.map_err(protocol_error)?;
    let Some(actual_validity) = mailbox.uid_validity else {
        return Ok(unresolved_move());
    };
    if Some(actual_validity) != reported_validity {
        let Some(rfc) = rfc else {
            return Ok(unresolved_move());
        };
        // A MOVE reply can echo the source epoch. Check its target UID without changing the message.
        let verified = checked_fetch(
            session,
            &format!("UID FETCH {uid} (UID BODY.PEEK[HEADER.FIELDS (MESSAGE-ID)])"),
            |found, attrs| (found == uid && message_id_matches(attrs, rfc)).then_some(()),
        )
        .await?;
        if verified.is_empty() {
            return Ok(unresolved_move());
        }
    }
    Ok(MoveOutcome {
        new_uid: Some(uid),
        uid_validity: Some(actual_validity),
        needs_relocate: false,
    })
}

async fn confirmed_move_or_relocate(
    probe: impl std::future::Future<Output = ProviderResult<MoveOutcome>>,
) -> MoveOutcome {
    // The mutation has already succeeded. Only the cache hint depends on this probe.
    match timeout(MOVE_DESTINATION_TIMEOUT, probe).await {
        Ok(Ok(outcome)) => outcome,
        _ => unresolved_move(),
    }
}

async fn uid_move<T: AsyncRead + AsyncWrite + Unpin + Debug + Send>(
    session: &mut Session<T>,
    location: &MessageLocation,
    folder: &str,
    disable_uidplus: bool,
    disable_move: bool,
    fallback_moves: &Mutex<()>,
) -> ProviderResult<(MoveOutcome, bool)> {
    let caps = session.capabilities().await.map_err(protocol_error)?;
    let uidplus = has(&caps, "UIDPLUS") && !disable_uidplus;
    let can_move = has(&caps, "MOVE") && !disable_move;
    let _fallback = if !can_move && !uidplus {
        Some(fallback_moves.lock().await)
    } else {
        None
    };
    let selected = select_location(session, location, true).await;
    let selected = match selected {
        Ok(Some(selected)) => selected,
        Ok(None) | Err(ProviderError::Permanent(_)) => {
            if let Some(rfc) = &location.rfc_message_id {
                let mailbox = session.examine(folder).await.map_err(protocol_error)?;
                if let Some(uid) = search_rfc(session, rfc).await? {
                    return Ok((
                        MoveOutcome {
                            new_uid: Some(uid),
                            uid_validity: mailbox.uid_validity,
                            needs_relocate: false,
                        },
                        false,
                    ));
                }
            }
            return Err(missing());
        }
        Err(error) => return Err(error),
    };
    let uid = selected.uid;
    let outcome = if can_move {
        copy_or_move(session, uid, folder, "MOVE").await?
    } else {
        if !uidplus {
            let deleted = search_uids(session, "DELETED").await?;
            if deleted.iter().any(|other| *other != uid) {
                return Err(ProviderError::Permanent(
                    "another message is marked deleted; a global EXPUNGE would remove it".into(),
                ));
            }
        }
        let mut copied = None;
        if selected.deleted
            && let Some(rfc) = &location.rfc_message_id
        {
            let mailbox = session.examine(folder).await.map_err(protocol_error)?;
            if let Some(new_uid) = search_rfc(session, rfc).await? {
                copied = Some(MoveOutcome {
                    new_uid: Some(new_uid),
                    uid_validity: mailbox.uid_validity,
                    needs_relocate: false,
                });
            } else if selected.verified_stale_uid {
                return Err(ProviderError::Transient(
                    "IMAP destination could not be verified after a possible partial move".into(),
                ));
            }
            let source = session
                .select(&selected.location.folder)
                .await
                .map_err(protocol_error)?;
            if source.uid_validity != selected.location.uid_validity {
                return Err(ProviderError::Transient(
                    "source IMAP UIDVALIDITY changed".into(),
                ));
            }
        }
        let outcome = match copied {
            Some(outcome) => outcome,
            // shortcut: a lost COPY response can leave a duplicate; persist the destination UID watermark for recovery when needed.
            None => copy_or_move(session, uid, folder, "COPY").await?,
        };
        session
            .run_command_and_check_ok(format!("UID STORE {uid} +FLAGS.SILENT (\\Deleted)"))
            .await
            .map_err(protocol_error)?;
        let expunge = if uidplus {
            format!("UID EXPUNGE {uid}")
        } else {
            "EXPUNGE".into()
        };
        session
            .run_command_and_check_ok(expunge)
            .await
            .map_err(protocol_error)?;
        outcome
    };
    Ok((if uidplus { outcome } else { unresolved_move() }, can_move))
}

async fn idle<T: AsyncRead + AsyncWrite + Unpin + Debug + Send>(
    mut session: Session<T>,
    refresh: Duration,
    mut cancel: watch::Receiver<bool>,
) -> ProviderResult<IdleEvent> {
    let caps = timeout(TIMEOUT, session.capabilities())
        .await
        .map_err(|_| timed_out())?
        .map_err(protocol_error)?;
    if !has(&caps, "IDLE") {
        let _ = timeout(LOGOUT_TIMEOUT, session.logout()).await;
        return Ok(IdleEvent::Unsupported);
    }
    timeout(TIMEOUT, session.examine("INBOX"))
        .await
        .map_err(|_| timed_out())?
        .map_err(|error| selection_error("INBOX", error))?;
    let mut idle = session.idle();
    timeout(TIMEOUT, idle.init())
        .await
        .map_err(|_| timed_out())?
        .map_err(protocol_error)?;
    let refresh = tokio::time::sleep(refresh);
    tokio::pin!(refresh);
    let event = loop {
        tokio::select! {
            _ = cancel.wait_for(|value| *value) => break IdleEvent::Cancelled,
            _ = &mut refresh => break IdleEvent::Timeout,
            response = idle.next() => match response {
                Some(Ok(response)) => match response.parsed() {
                    Response::MailboxData(MailboxDatum::Exists(_)) | Response::Expunge(_) | Response::Fetch(..) => break IdleEvent::Changed,
                    Response::Done { .. } | Response::Data {status: Status::Bye,..} => return Err(disconnected()),
                    _ => {}
                },
                _ => return Err(disconnected()),
            }
        }
    };
    let mut session = timeout(TIMEOUT, idle.done())
        .await
        .map_err(|_| timed_out())?
        .map_err(protocol_error)?;
    let _ = timeout(LOGOUT_TIMEOUT, session.logout()).await;
    Ok(event)
}

impl MailProvider for ImapProvider {
    fn upsert_remote_draft<'a>(
        &'a self,
        existing_ref: Option<&'a str>,
        raw_mime: &'a [u8],
        rfc_message_id: &'a str,
    ) -> ProviderFuture<'a, DraftUploadOutcome> {
        let raw = raw_mime.to_owned();
        let rfc = rfc_message_id.to_owned();
        let uidplus = !self.disable_uidplus;
        Box::pin(async move {
            let remote_ref = self
                .with_session_timeout(BULK_TIMEOUT, move |session| {
                    Box::pin(compose::upsert_draft(session, raw, rfc, !uidplus))
                })
                .await?;
            let cleanup_warning = if let Some(old) = existing_ref.filter(|old| *old != remote_ref) {
                let old = old.to_owned();
                match self
                    .with_session(move |session| {
                        Box::pin(async move { compose::delete_draft(session, &old, uidplus).await })
                    })
                    .await
                {
                    Ok(warning) => warning,
                    Err(_) => Some(
                        "The new draft was uploaded. The previous draft could not be removed."
                            .into(),
                    ),
                }
            } else {
                None
            };
            Ok(DraftUploadOutcome {
                remote_ref,
                gmail_message_id: None,
                cleanup_warning,
            })
        })
    }

    fn delete_remote_draft<'a>(&'a self, remote_ref: &'a str) -> ProviderFuture<'a, ()> {
        let reference = remote_ref.to_owned();
        let uidplus = !self.disable_uidplus;
        Box::pin(self.with_session(move |session| {
            Box::pin(async move {
                compose::delete_draft(session, &reference, uidplus)
                    .await
                    .map(|_| ())
            })
        }))
    }

    fn send_raw_message<'a>(
        &'a self,
        envelope_from: &'a str,
        envelope_to: &'a [String],
        raw_mime: &'a [u8],
        rfc_message_id: &'a str,
        subject: Option<&'a str>,
        sent_autosave: Option<bool>,
    ) -> ProviderFuture<'a, SendOutcome> {
        Box::pin(async move {
            let envelope = compose::smtp_envelope(envelope_from, envelope_to, raw_mime)?;
            self.account
                .submit_mail(envelope, raw_mime, rfc_message_id, subject, sent_autosave)
                .await
        })
    }

    fn find_sent_by_message_id<'a>(&'a self, rfc_message_id: &'a str) -> ProviderFuture<'a, bool> {
        let rfc = rfc_message_id.to_owned();
        Box::pin(self.with_session(move |session| {
            Box::pin(async move {
                let sent = super::sent_folder(session).await.map_err(|_| {
                    ProviderError::MailboxUnavailable("No accessible Sent mailbox".into())
                })?;
                session.examine(&sent).await.map_err(protocol_error)?;
                Ok(!search_rfc_matches(session, &rfc).await?.is_empty())
            })
        }))
    }

    fn list_folders(&self) -> ProviderFuture<'_, Vec<RemoteFolder>> {
        Box::pin(self.with_session(|session| Box::pin(list_folders(session))))
    }

    fn search_remote<'a>(
        &'a self,
        query: &'a str,
        known: Arc<RemoteSearchKnown>,
        limit: usize,
    ) -> ProviderFuture<'a, RemoteSearchPage> {
        Box::pin(async move {
            let limit = limit.min(REMOTE_SEARCH_LIMIT);
            let run = |attributes| {
                let query = query.to_owned();
                let known = known.clone();
                self.with_session_timeout(REMOTE_SEARCH_TIMEOUT, move |session| {
                    Box::pin(async move {
                        let mut remaining = limit + 1;
                        let mut results = Vec::new();
                        for folder in list_folders(session).await? {
                            if matches!(
                                folder.role,
                                Some(FolderRole::Trash | FolderRole::Junk | FolderRole::Drafts)
                            ) {
                                continue;
                            }
                            let hits = match search_mailbox(
                                session, folder, &query, &known, remaining, attributes,
                            )
                            .await
                            {
                                Err(ProviderError::MailboxUnavailable(_)) => continue,
                                result => result?,
                            };
                            remaining -= hits.messages.len();
                            if !hits.messages.is_empty() {
                                results.push(hits);
                            }
                            if remaining == 0 {
                                if let Some(last) = results.last_mut() {
                                    last.messages.pop();
                                }
                                results.retain(|hits| !hits.messages.is_empty());
                                break;
                            }
                        }
                        Ok(RemoteSearchPage {
                            hits: RemoteSearchHits::Imap(results),
                            has_more: remaining == 0,
                        })
                    })
                })
            };
            match run(RICH_FETCH).await {
                Err(ProviderError::Other(reason)) if reason == body::UNPARSEABLE_STRUCTURE => {
                    run(HEADER_FETCH).await
                }
                result => result,
            }
        })
    }

    fn sync_folder_imap<'a>(
        &'a self,
        folder: &'a str,
        cursor: ImapCursor,
    ) -> ProviderFuture<'a, ImapDelta> {
        Box::pin(async move {
            let run = |fetch: &'static str| {
                let folder = folder.to_owned();
                self.with_session(move |session| {
                    Box::pin(async move { sync_folder(session, &folder, cursor, fetch).await })
                })
            };
            match run(RICH_FETCH).await {
                // Retry on a fresh session. Attachment indicators are filled when the message opens.
                Err(ProviderError::Other(reason)) if reason == body::UNPARSEABLE_STRUCTURE => {
                    run(HEADER_FETCH).await
                }
                result => result,
            }
        })
    }

    fn set_read<'a>(&'a self, loc: &'a MessageLocation, value: bool) -> ProviderFuture<'a, ()> {
        Box::pin(self.set_flag(loc, "\\Seen", value))
    }

    fn set_starred<'a>(&'a self, loc: &'a MessageLocation, value: bool) -> ProviderFuture<'a, ()> {
        Box::pin(self.set_flag(loc, "\\Flagged", value))
    }

    fn move_message<'a>(
        &'a self,
        loc: &'a MessageLocation,
        folder: &'a str,
    ) -> ProviderFuture<'a, MoveOutcome> {
        let loc = loc.clone();
        let folder = folder.to_owned();
        let (disable_uidplus, disable_move) = (self.disable_uidplus, self.disable_move);
        let fallback_moves = self.fallback_moves.clone();
        Box::pin(async move {
            let target = folder.clone();
            let rfc = loc.rfc_message_id.clone();
            let (outcome, native_move) = self
                .with_session(move |session| {
                    Box::pin(async move {
                        uid_move(
                            session,
                            &loc,
                            &target,
                            disable_uidplus,
                            disable_move,
                            &fallback_moves,
                        )
                        .await
                    })
                })
                .await?;
            let Some(uid) = outcome.new_uid.filter(|_| native_move) else {
                return Ok(outcome);
            };
            let probe = self.with_session(move |session| {
                Box::pin(async move {
                    confirm_move_destination(
                        session,
                        &folder,
                        uid,
                        outcome.uid_validity,
                        rfc.as_deref(),
                    )
                    .await
                })
            });
            Ok(confirmed_move_or_relocate(probe).await)
        })
    }

    fn fetch_message_state<'a>(
        &'a self,
        loc: &'a MessageLocation,
    ) -> ProviderFuture<'a, Option<RemoteMessageState>> {
        Box::pin(async move {
            let known = loc.clone();
            let selected = self
                .with_session(|session| {
                    Box::pin(async move { select_location(session, &known, false).await })
                })
                .await?;
            if let Some(found) = selected {
                return Ok(Some(found.into_state()));
            }
            let Some(rfc) = &loc.rfc_message_id else {
                return Ok(None);
            };
            let mut candidate = None;
            let mut unresolved = None;
            for folder in self.list_folders().await? {
                let name = folder.remote_name;
                let rfc = rfc.clone();
                let result = self
                    .with_session(|session| {
                        Box::pin(async move {
                            let mailbox = session
                                .examine(&name)
                                .await
                                .map_err(|error| selection_error(&name, error))?;
                            match search_rfc_matches(session, &rfc).await?.as_slice() {
                                [] => Ok(None),
                                [uid] => {
                                    let loc = MessageLocation {
                                        gmail_id: None,
                                        rfc_message_id: Some(rfc),
                                        locations: vec![RemoteLocation {
                                            folder: name,
                                            uid_validity: mailbox.uid_validity,
                                            uid: Some(*uid),
                                        }],
                                    };
                                    select_location(session, &loc, false).await
                                }
                                _ => Err(ProviderError::AmbiguousMessage(
                                    "IMAP Message-ID matches multiple messages in a mailbox".into(),
                                )),
                            }
                        })
                    })
                    .await;
                match result {
                    Ok(Some(found)) if candidate.is_none() => candidate = Some(found),
                    Ok(Some(_)) => {
                        return Err(ProviderError::AmbiguousMessage(
                            "IMAP Message-ID exists in several mailboxes".into(),
                        ));
                    }
                    Ok(None) | Err(ProviderError::MailboxUnavailable(_)) => {}
                    Err(
                        error
                        @ (ProviderError::AuthExpired(_) | ProviderError::AmbiguousMessage(_)),
                    ) => return Err(error),
                    Err(error) => {
                        unresolved.get_or_insert(error);
                    }
                }
            }
            if let Some(error) = unresolved {
                return Err(error);
            }
            Ok(candidate.map(SelectedMessage::into_state))
        })
    }

    fn relocate_message<'a>(
        &'a self,
        folder: &'a str,
        rfc: &'a str,
    ) -> ProviderFuture<'a, Option<u32>> {
        let (folder, rfc) = (folder.to_owned(), rfc.to_owned());
        Box::pin(self.with_session(|session| {
            Box::pin(async move {
                session
                    .examine(&folder)
                    .await
                    .map_err(|error| selection_error(&folder, error))?;
                search_rfc(session, &rfc).await
            })
        }))
    }

    fn folder_snapshot<'a>(&'a self, folder: &'a str) -> ProviderFuture<'a, FolderSnapshot> {
        let folder = folder.to_owned();
        Box::pin(self.with_session(move |session| {
            Box::pin(async move { folder_snapshot(session, &folder, false).await })
        }))
    }

    fn empty_folder<'a>(
        &'a self,
        folder: &'a str,
        expected: Option<&'a FolderSnapshot>,
    ) -> ProviderFuture<'a, ()> {
        let folder = folder.to_owned();
        let expected = expected.cloned();
        let disable_uidplus = self.disable_uidplus;
        let fallback_moves = self.fallback_moves.clone();
        Box::pin(self.with_session(move |session| {
            Box::pin(async move {
                let _guard = fallback_moves.lock().await;
                empty_folder(session, &folder, expected.as_ref(), disable_uidplus).await
            })
        }))
    }

    fn create_folder<'a>(&'a self, name: &'a str) -> ProviderFuture<'a, RemoteFolder> {
        let name = name.to_owned();
        Box::pin(self.with_session(|session| {
            Box::pin(async move {
                session.create(&name).await.map_err(protocol_error)?;
                Ok(list_folders(session)
                    .await?
                    .into_iter()
                    .find(|folder| folder.remote_name == name)
                    .unwrap_or_else(|| folder_info(&name, None, &[])))
            })
        }))
    }

    fn ensure_snoozed_folder(&self) -> ProviderFuture<'_, RemoteFolder> {
        Box::pin(self.with_session(|session| Box::pin(ensure_snoozed_folder(session))))
    }

    fn fetch_raw_message<'a>(&'a self, loc: &'a MessageLocation) -> ProviderFuture<'a, Vec<u8>> {
        let loc = loc.clone();
        Box::pin(self.with_session_timeout(BULK_TIMEOUT, |session| {
            Box::pin(async move {
                let uid = select_location(session, &loc, false)
                    .await?
                    .ok_or_else(missing)?
                    .uid;
                body::raw(session, uid).await
            })
        }))
    }

    fn fetch_body<'a>(
        &'a self,
        loc: &'a MessageLocation,
    ) -> ProviderFuture<'a, simplemail_mime::BodySource> {
        Box::pin(async move {
            let location = loc.clone();
            let result = self
                .with_session_timeout(BULK_TIMEOUT, |session| {
                    Box::pin(async move {
                        let uid = select_location(session, &location, false)
                            .await?
                            .ok_or_else(missing)?
                            .uid;
                        body::fetch(session, uid).await
                    })
                })
                .await;
            match result {
                Err(ProviderError::Other(reason)) if reason == body::UNPARSEABLE_STRUCTURE => self
                    .fetch_raw_message(loc)
                    .await
                    .map(simplemail_mime::BodySource::Raw),
                result => result,
            }
        })
    }

    fn fetch_attachment<'a>(
        &'a self,
        loc: &'a MessageLocation,
        part_id: &'a str,
    ) -> ProviderFuture<'a, Vec<u8>> {
        Box::pin(async move {
            if let Some(section) = part_id.strip_prefix("imap:") {
                let section = body::section_path(section).ok_or_else(body::invalid_part)?;
                let loc = loc.clone();
                return self
                    .with_session_timeout(BULK_TIMEOUT, |session| {
                        Box::pin(async move {
                            let uid = select_location(session, &loc, false)
                                .await?
                                .ok_or_else(missing)?
                                .uid;
                            body::attachment(session, uid, &section).await
                        })
                    })
                    .await;
            }
            simplemail_mime::raw_part_index(part_id).ok_or_else(body::invalid_part)?;
            let raw = self.fetch_raw_message(loc).await?;
            let part_id = part_id.to_owned();
            tokio::task::spawn_blocking(move || {
                simplemail_mime::attachment_bytes(&raw, &part_id).ok_or_else(body::invalid_part)
            })
            .await
            .map_err(|_| ProviderError::Other("IMAP attachment task interrupted".into()))?
        })
    }

    fn idle_once(
        &self,
        refresh: Duration,
        mut cancel: watch::Receiver<bool>,
    ) -> ProviderFuture<'_, IdleEvent> {
        Box::pin(async move {
            let _permit = tokio::select! {
                _ = cancel.wait_for(|value| *value) => return Ok(IdleEvent::Cancelled),
                permit = self.account.budget.connections.acquire() => permit.map_err(|_| disconnected())?,
            };
            let session = tokio::select! {
                _ = cancel.wait_for(|value| *value) => return Ok(IdleEvent::Cancelled),
                session = self.account.imap() => session.map_err(connect_error)?,
            };
            idle(session, refresh, cancel).await
        })
    }
}

#[cfg(test)]
mod tests {
    use async_imap::Client;
    use tokio::{
        io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream},
        task::JoinHandle,
    };

    use super::*;

    async fn scripted(
        script: Vec<(std::borrow::Cow<'static, str>, String)>,
    ) -> (Session<DuplexStream>, JoinHandle<()>) {
        let (client, server) = tokio::io::duplex(8192);
        let task = tokio::spawn(async move {
            let mut server = BufReader::new(server);
            for (expected, replies) in
                std::iter::once(("LOGIN \"user\" \"pass\"".into(), String::new())).chain(script)
            {
                let mut line = String::new();
                assert_ne!(
                    server.read_line(&mut line).await.unwrap(),
                    0,
                    "waiting for {expected}"
                );
                let (tag, command) = line.trim_end().split_once(' ').unwrap();
                assert_eq!(command, expected);
                let reply = if let Some(status) = replies.strip_prefix("tagged: ") {
                    format!("{tag} {status}\r\n")
                } else {
                    format!("{replies}{tag} OK complete\r\n")
                };
                server.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        let session = Client::new(client).login("user", "pass").await.unwrap();
        (session, task)
    }

    fn condstore() -> (std::borrow::Cow<'static, str>, String) {
        (
            "CAPABILITY".into(),
            "* CAPABILITY IMAP4rev1 CONDSTORE\r\n".into(),
        )
    }

    #[tokio::test]
    async fn remote_search_reports_rejected_utf8_and_retries_ascii() -> crate::Result<()> {
        let folder = || RemoteFolder {
            remote_name: "INBOX".into(),
            ..Default::default()
        };
        let known = RemoteSearchKnown::default();
        for (response, charset) in [
            ("NO [BADCHARSET (US-ASCII)] unsupported charset", true),
            ("BAD unsupported CHARSET", true),
            ("BAD malformed search", false),
        ] {
            let (mut session, server) = scripted(vec![
                (
                    "EXAMINE \"INBOX\"".into(),
                    "* 1 EXISTS\r\n* OK [UIDVALIDITY 3] epoch\r\n".into(),
                ),
                (
                    "UID SEARCH CHARSET UTF-8 OR SUBJECT {6}".into(),
                    format!("tagged: {response}"),
                ),
            ])
            .await;
            let result =
                search_mailbox(&mut session, folder(), "发票", &known, 50, RICH_FETCH).await;
            assert!(result.is_err());
            assert_eq!(
                matches!(result, Err(ProviderError::UnsupportedSearchCharset)),
                charset
            );
            server.await?;
        }
        let (mut session, server) = scripted(vec![
            (
                "EXAMINE \"INBOX\"".into(),
                "* 1 EXISTS\r\n* OK [UIDVALIDITY 3] epoch\r\n".into(),
            ),
            (
                "UID SEARCH CHARSET UTF-8 OR SUBJECT \"cash\" OR FROM \"cash\" TEXT \"cash\""
                    .into(),
                "tagged: BAD unsupported CHARSET".into(),
            ),
            (
                "UID SEARCH OR SUBJECT \"cash\" OR FROM \"cash\" TEXT \"cash\"".into(),
                "* SEARCH\r\n".into(),
            ),
        ])
        .await;
        let result = search_mailbox(&mut session, folder(), "cash", &known, 50, RICH_FETCH).await?;
        assert_eq!(result.uid_validity, 3);
        assert!(result.messages.is_empty());
        server.await?;
        Ok(())
    }

    #[tokio::test]
    async fn archive_special_use_takes_priority_over_names_and_snoozed_uses_delimiter()
    -> crate::Result<()> {
        for name in [
            "Archive",
            "aRCHIVE",
            "Archives",
            "存档",
            "归档",
            "INBOX/Archive",
        ] {
            assert_eq!(
                folder_info(name, Some("/"), &[]).role,
                Some(FolderRole::Archive)
            );
        }
        for name in ["Clients/Archive", "INBOX/Clients/Archive"] {
            assert_eq!(folder_info(name, Some("/"), &[]).role, None);
        }
        for (names, snoozed, archive) in [
            (["INBOX", "Sent"], "SimpleMail.Snoozed", "Archive"),
            (
                ["INBOX", "INBOX.Sent"],
                "INBOX.SimpleMail.Snoozed",
                "INBOX.Archive",
            ),
        ] {
            let folders = names.map(|name| folder_info(name, Some("."), &[]));
            let personal = simplemail_core::provider::imap_personal_folder_name;
            assert_eq!(personal(&folders, SNOOZED_FOLDER), (snoozed.into(), "."));
            assert_eq!(personal(&folders, "Archive"), (archive.into(), "."));
            assert_eq!(
                folder_info(snoozed, Some("."), &[]).role,
                Some(FolderRole::Snoozed)
            );
        }
        let command = "LIST \"\" \"*\" RETURN (SPECIAL-USE)";
        let responses = "* LIST () \".\" \"Archive\"\r\n\
            * LIST (\\Archive) \".\" \"All Old Mail\"\r\n\
            * LIST () \".\" \"Imported.ARCHIVE\"\r\n\
            * LIST () \".\" \"SimpleMail.Snoozed\"\r\n";
        let (mut client, server) = scripted(vec![(command.into(), responses.into())]).await;
        let folders = list_mailboxes(&mut client, command).await?;
        assert_eq!(
            folders
                .iter()
                .filter(|f| f.role == Some(FolderRole::Archive))
                .map(|f| f.remote_name.as_str())
                .collect::<Vec<_>>(),
            ["All Old Mail"]
        );
        assert_eq!(folders[3].role, Some(FolderRole::Snoozed));
        server.await?;
        Ok(())
    }

    #[tokio::test]
    async fn snoozed_falls_back_after_nested_create_rejection() -> crate::Result<()> {
        let list = |response: &str| ("LIST \"\" \"*\"".into(), response.to_owned());
        let inbox = "* LIST () \"/\" \"INBOX\"\r\n";
        let flat = format!("{inbox}* LIST () \"/\" \"SimpleMail Snoozed\"\r\n");
        let both = format!("{flat}* LIST () \"/\" \"SimpleMail/Snoozed\"\r\n");
        for create_reply in ["", "tagged: NO [ALREADYEXISTS] Mailbox already exists"] {
            let mut script = vec![
                condstore(),
                list(inbox),
                (
                    "CREATE \"SimpleMail/Snoozed\"".into(),
                    concat!(
                        "tagged: NO [CANNOT] Invalid top folder. Only root or the personal ",
                        "folder (\"<personal-folder>\") can contain subfolders"
                    )
                    .into(),
                ),
                condstore(),
                list(inbox),
                ("CREATE \"SimpleMail Snoozed\"".into(), create_reply.into()),
            ];
            if !create_reply.is_empty() {
                script.extend([condstore(), list(&flat)]);
            }
            script.extend([condstore(), list(&flat), condstore(), list(&both)]);
            let (mut session, server) = scripted(script).await;
            for name in ["SimpleMail Snoozed", "SimpleMail Snoozed", SNOOZED_FOLDER] {
                let folder = ensure_snoozed_folder(&mut session).await?;
                assert_eq!(folder.remote_name, name);
                assert_eq!(folder.role, Some(FolderRole::Snoozed));
            }
            server.await?;
        }
        Ok(())
    }

    #[tokio::test]
    async fn fetches_only_selected_mime_sections_and_preflights_size() -> crate::Result<()> {
        let headers = "Subject: Section fixture\r\n\r\n";
        let mime = "Content-Type: text/plain; charset=utf-8\r\n\r\n";
        let attachment_headers = "Content-Transfer-Encoding: base64\r\n\r\n";
        let large_base64 = (99_u32 * 1024 * 1024).div_ceil(3) * 4;
        let wrapped_base64 = large_base64.div_ceil(76) * 78;
        let structure = format!(
            "* 1 FETCH (UID 9 BODYSTRUCTURE ((\"TEXT\" \"PLAIN\" (\"CHARSET\" \"UTF-8\") NIL NIL \"7BIT\" 5 1)(\"APPLICATION\" \"OCTET-STREAM\" NIL NIL NIL \"BASE64\" 4 NIL (\"ATTACHMENT\" (\"FILENAME\" \"fixture.bin\")) NIL NIL)(\"APPLICATION\" \"OCTET-STREAM\" NIL NIL NIL \"7BIT\" 104857601)(\"APPLICATION\" \"OCTET-STREAM\" NIL NIL NIL \"BASE64\" {wrapped_base64})(\"APPLICATION\" \"OCTET-STREAM\" NIL NIL NIL \"BASE64\" 150000000) \"MIXED\") BODY[HEADER] {{{}}}\r\n{headers})\r\n",
            headers.len(),
        );
        let structure_command = "UID FETCH 9 (UID BODYSTRUCTURE BODY.PEEK[HEADER])";
        let (mut client, server) = scripted(vec![
            (structure_command.into(), structure.clone()),
            ("UID FETCH 9 (UID BODY.PEEK[1.MIME] BODY.PEEK[1])".into(),
                format!("* 1 FETCH (UID 9 BODY[1.MIME] {{{}}}\r\n{mime} BODY[1] {{5}}\r\nhello)\r\n", mime.len())),
            (structure_command.into(), structure.clone()),
            ("UID FETCH 9 (UID BODY.PEEK[2.MIME] BODY.PEEK[2])".into(),
                format!("* 1 FETCH (UID 9 BODY[2.MIME] {{{}}}\r\n{attachment_headers} BODY[2] {{4}}\r\n/+A=)\r\n", attachment_headers.len())),
            (structure_command.into(), structure.clone()),
            (structure_command.into(), structure.clone()),
            ("UID FETCH 9 (UID BODY.PEEK[4.MIME] BODY.PEEK[4])".into(),
                format!("* 1 FETCH (UID 9 BODY[4.MIME] {{{}}}\r\n{attachment_headers} BODY[4] {{4}}\r\n/+A=)\r\n", attachment_headers.len())),
            (structure_command.into(), structure),
        ]).await;
        let parsed = simplemail_mime::parse_body(body::fetch(&mut client, 9).await?);
        assert_eq!(parsed.plain_text, "hello");
        assert_eq!(parsed.attachments[0].part_id, "imap:2");
        assert_eq!(parsed.attachments[0].filename, "fixture.bin");
        assert_eq!(parsed.attachments[0].size, 3);
        assert_eq!(parsed.attachments[2].size, 100 * 1024 * 1024);
        assert_eq!(body::attachment(&mut client, 9, &[2]).await?, [255, 224]);
        assert!(matches!(
            body::attachment(&mut client, 9, &[3]).await,
            Err(ProviderError::Permanent(_))
        ));
        // A large declared size exercises preflight without allocating a large fixture.
        assert_eq!(body::attachment(&mut client, 9, &[4]).await?, [255, 224]);
        assert!(matches!(
            body::attachment(&mut client, 9, &[5]).await,
            Err(ProviderError::Permanent(_))
        ));
        assert!(body::section_path("1] BODY[]").is_none());
        server.await?;
        Ok(())
    }

    #[tokio::test]
    async fn missing_bodystructure_uses_raw_only_at_a_safe_size() -> crate::Result<()> {
        let raw = "Subject: Fallback\r\n\r\nhello";
        let structure_command = "UID FETCH 9 (UID BODYSTRUCTURE BODY.PEEK[HEADER])";
        let (mut client, server) = scripted(vec![
            (
                structure_command.into(),
                "* 1 FETCH (UID 9 BODYSTRUCTURE (INVALID))\r\n".into(),
            ),
            (
                "UID FETCH 9 (UID RFC822.SIZE)".into(),
                format!("* 1 FETCH (UID 9 RFC822.SIZE {})\r\n", raw.len()),
            ),
            (
                "UID FETCH 9 (UID BODY.PEEK[])".into(),
                format!("* 1 FETCH (UID 9 BODY[] {{{}}}\r\n{raw})\r\n", raw.len()),
            ),
            (structure_command.into(), String::new()),
            (
                "UID FETCH 9 (UID RFC822.SIZE)".into(),
                "* 1 FETCH (UID 9 RFC822.SIZE 104857601)\r\n".into(),
            ),
        ])
        .await;
        assert!(
            matches!(body::fetch(&mut client, 9).await?, simplemail_mime::BodySource::Raw(bytes) if bytes == raw.as_bytes())
        );
        assert!(matches!(
            body::fetch(&mut client, 9).await,
            Err(ProviderError::Permanent(_))
        ));
        server.await?;
        Ok(())
    }

    #[tokio::test]
    async fn rejected_mime_section_falls_back_to_raw_only_at_a_safe_size() -> crate::Result<()> {
        let raw = "Subject: Fallback\r\n\r\nhello";
        for (status, size) in [("BAD", raw.len()), ("NO", raw.len()), ("NO", 104857601)] {
            let mut script = vec![
                ("UID FETCH 9 (UID BODYSTRUCTURE BODY.PEEK[HEADER])".into(),
                 "* 1 FETCH (UID 9 BODYSTRUCTURE (\"TEXT\" \"PLAIN\" NIL NIL NIL \"7BIT\" 5 1))\r\n".into()),
                ("UID FETCH 9 (UID BODY.PEEK[1.MIME] BODY.PEEK[1])".into(),
                 format!("tagged: {status} MIME section unsupported")),
                ("UID FETCH 9 (UID RFC822.SIZE)".into(), format!("* 1 FETCH (UID 9 RFC822.SIZE {size})\r\n")),
            ];
            if size == raw.len() {
                script.push((
                    "UID FETCH 9 (UID BODY.PEEK[])".into(),
                    format!("* 1 FETCH (UID 9 BODY[] {{{}}}\r\n{raw})\r\n", raw.len()),
                ));
            }
            let (mut client, server) = scripted(script).await;
            let fetched = body::fetch(&mut client, 9).await;
            if size == raw.len() {
                assert!(
                    matches!(fetched?, simplemail_mime::BodySource::Raw(bytes) if bytes == raw.as_bytes())
                );
            } else {
                let error = fetched.err();
                assert!(
                    matches!(error, Some(ProviderError::Permanent(_))),
                    "{error:?}"
                );
            }
            server.await?;
        }
        Ok(())
    }

    #[tokio::test]
    async fn reports_unparseable_responses_only_during_bodystructure_fetch() -> crate::Result<()> {
        let malformed = "* nonsense\r\n";
        let (mut client, server) = scripted(vec![(
            "UID FETCH 9 (UID BODYSTRUCTURE BODY.PEEK[HEADER])".into(),
            malformed.into(),
        )])
        .await;
        let error = body::fetch(&mut client, 9).await.err();
        assert!(
            matches!(&error,
            Some(ProviderError::Other(reason)) if reason == body::UNPARSEABLE_STRUCTURE),
            "{error:?}"
        );
        server.await?;

        let command = "UID FETCH 9 (UID FLAGS)";
        let (mut client, server) = scripted(vec![(command.into(), malformed.into())]).await;
        assert!(matches!(
            checked_fetch(&mut client, command, |_, _| Some(())).await,
            Err(ProviderError::Transient(_))
        ));
        server.await?;
        Ok(())
    }

    fn select_modseq(validity: u32) -> (std::borrow::Cow<'static, str>, String) {
        (
            "SELECT \"INBOX\" (CONDSTORE)".into(),
            format!(
                "* 2 EXISTS\r\n* OK [UIDVALIDITY {validity}] valid\r\n* OK [UIDNEXT 9] next\r\n* OK [HIGHESTMODSEQ 54] modseq\r\n"
            ),
        )
    }

    fn rich(sequence: u32, uid: u32, subject: &str) -> String {
        let header = format!(
            "Message-ID: <{uid}@example.test>\r\nSubject: {subject}\r\nFrom: Tester <t@example.test>\r\n\r\n"
        );
        format!(
            "* {sequence} FETCH (UID {uid} FLAGS () INTERNALDATE \"08-Dec-2026 12:00:00 +0000\" BODY[HEADER.FIELDS (MESSAGE-ID SUBJECT FROM TO CC DATE REFERENCES IN-REPLY-TO)] {{{}}}\r\n{header})\r\n",
            header.len()
        )
    }

    #[tokio::test]
    async fn malformed_bodystructure_allows_sync_with_headers() -> crate::Result<()> {
        let select = || {
            vec![
                ("CAPABILITY".into(), "* CAPABILITY IMAP4rev1\r\n".into()),
                (
                    "EXAMINE \"INBOX\"".into(),
                    "* 2 EXISTS\r\n* OK [UIDVALIDITY 1] valid\r\n* OK [UIDNEXT 9] next\r\n".into(),
                ),
            ]
        };
        let mut script = select();
        script.push((
            format!("FETCH 1:2 {RICH_FETCH}").into(),
            format!(
                "{}* 2 FETCH (UID 8 BODYSTRUCTURE (()))\r\n",
                rich(1, 7, "first")
            ),
        ));
        let (mut client, server) = scripted(script).await;
        let cursor = ImapCursor::default();
        let failed = sync_folder(&mut client, "INBOX", cursor, RICH_FETCH).await;
        assert!(
            matches!(&failed, Err(ProviderError::Other(reason)) if reason == body::UNPARSEABLE_STRUCTURE),
            "{failed:?}"
        );
        server.await?;

        let mut script = select();
        script.push((
            format!("FETCH 1:2 {HEADER_FETCH}").into(),
            format!("{}{}", rich(1, 7, "first"), rich(2, 8, "last")),
        ));
        let (mut client, server) = scripted(script).await;
        let delta = sync_folder(&mut client, "INBOX", cursor, HEADER_FETCH).await?;
        server.await?;
        assert_eq!(delta.recent_uids, Some(vec![7, 8]));
        assert_eq!(delta.messages.len(), 2);
        assert_eq!(delta.messages[1].1.subject, "last");
        assert_eq!(delta.cursor.uid_next, Some(9));
        Ok(())
    }

    #[tokio::test]
    async fn condstore_uses_changed_since_and_incremental_uid_range() -> crate::Result<()> {
        let (mut client, server) = scripted(vec![
            condstore(),
            select_modseq(1),
            (
                format!("UID FETCH 8:8 {RICH_FETCH}").into(),
                rich(2, 8, "new"),
            ),
            (
                "UID FETCH 1:* (UID FLAGS) (CHANGEDSINCE 50)".into(),
                "* 1 FETCH (UID 7 FLAGS (\\Seen \\Flagged) MODSEQ (53))\r\n".into(),
            ),
            (
                "FETCH 1:2 (UID)".into(),
                "* 1 FETCH (UID 7)\r\n* 2 FETCH (UID 8)\r\n".into(),
            ),
        ])
        .await;
        let delta = timeout(
            Duration::from_secs(2),
            sync_folder(
                &mut client,
                "INBOX",
                ImapCursor {
                    uid_validity: Some(1),
                    uid_next: Some(8),
                    highest_modseq: Some(50),
                },
                RICH_FETCH,
            ),
        )
        .await??;
        server.await?;
        assert!(!delta.reset);
        assert_eq!(delta.cursor.highest_modseq, Some(54));
        assert_eq!(delta.messages[0].0, 8);
        assert_eq!(delta.messages[0].1.subject, "new");
        assert_eq!(
            delta.flags,
            [ImapFlags {
                uid: 7,
                is_read: true,
                is_starred: true
            }]
        );
        assert_eq!(delta.recent_uids, Some(vec![7, 8]));
        Ok(())
    }

    #[tokio::test]
    async fn changed_uid_validity_fetches_full_recent_window() -> crate::Result<()> {
        let (mut client, server) = scripted(vec![
            condstore(),
            select_modseq(2),
            (
                format!("FETCH 1:2 {RICH_FETCH}").into(),
                format!("{}{}", rich(1, 7, "first"), rich(2, 8, "last")),
            ),
        ])
        .await;
        let delta = timeout(
            Duration::from_secs(2),
            sync_folder(
                &mut client,
                "INBOX",
                ImapCursor {
                    uid_validity: Some(1),
                    uid_next: Some(400),
                    highest_modseq: Some(50),
                },
                RICH_FETCH,
            ),
        )
        .await??;
        server.await?;
        assert!(delta.reset);
        assert_eq!(delta.cursor.uid_validity, Some(2));
        assert_eq!(delta.messages.len(), 2);
        assert_eq!(delta.recent_uids, Some(vec![7, 8]));
        Ok(())
    }

    #[tokio::test]
    async fn a_large_uid_gap_fetches_a_recent_window_without_arrival_notifications()
    -> crate::Result<()> {
        let (mut client, server) = scripted(vec![
            condstore(),
            (
                "SELECT \"INBOX\" (CONDSTORE)".into(),
                "* 250 EXISTS\r\n* OK [UIDVALIDITY 1] valid\r\n* OK [UIDNEXT 20001] next\r\n"
                    .into(),
            ),
            (
                format!("FETCH 51:250 {RICH_FETCH}").into(),
                rich(250, 20000, "last"),
            ),
        ])
        .await;
        let delta = timeout(
            Duration::from_secs(2),
            sync_folder(
                &mut client,
                "INBOX",
                ImapCursor {
                    uid_validity: Some(1),
                    uid_next: Some(3),
                    highest_modseq: None,
                },
                RICH_FETCH,
            ),
        )
        .await??;
        server.await?;
        assert!(delta.reset);
        assert!(delta.suppress_arrivals);
        assert_eq!(delta.messages[0].0, 20000);
        Ok(())
    }

    #[tokio::test]
    async fn duplicate_message_id_is_not_an_error_during_relocation() -> crate::Result<()> {
        let header = "Message-ID: <same@example.test>\r\n\r\n";
        let response = |uid| {
            format!(
                "* {uid} FETCH (UID {uid} BODY[HEADER.FIELDS (MESSAGE-ID)] {{{}}}\r\n{header})\r\n",
                header.len()
            )
        };
        let (mut client, server) = scripted(vec![
            (
                "UID SEARCH HEADER Message-ID \"same@example.test\"".into(),
                "* SEARCH 5 6\r\n".into(),
            ),
            (
                "UID FETCH 5,6 (UID BODY.PEEK[HEADER.FIELDS (MESSAGE-ID)])".into(),
                format!("{}{}", response(5), response(6)),
            ),
        ])
        .await;
        assert_eq!(
            timeout(
                Duration::from_secs(2),
                search_rfc(&mut client, "same@example.test")
            )
            .await??,
            None
        );
        server.await?;
        assert!(matches!(
            selection_error("Target", ImapError::No("gone".into())),
            ProviderError::MailboxUnavailable(_)
        ));
        assert!(matches!(
            selection_error("INBOX", ImapError::No("Unsafe Login".into())),
            ProviderError::AuthExpired(_)
        ));
        Ok(())
    }

    #[tokio::test]
    async fn imap_without_idle_returns_without_waiting_for_the_refresh_interval()
    -> crate::Result<()> {
        let (client, server) = scripted(vec![
            ("CAPABILITY".into(), "* CAPABILITY IMAP4rev1\r\n".into()),
            ("LOGOUT".into(), "* BYE closing\r\n".into()),
        ])
        .await;
        let (_stop, cancel) = watch::channel(false);
        assert_eq!(
            timeout(
                Duration::from_secs(2),
                idle(client, Duration::from_secs(540), cancel)
            )
            .await??,
            IdleEvent::Unsupported
        );
        server.await?;
        Ok(())
    }

    #[tokio::test]
    async fn empty_snapshot_accepts_zero_exists_and_cross_checks_incomplete_search()
    -> crate::Result<()> {
        for (count, search, fetched, expected) in [
            (0, "", "", Some(vec![])),
            (
                2,
                "7",
                "* 1 FETCH (UID 7)\r\n* 2 FETCH (UID 12)\r\n",
                Some(vec![7, 12]),
            ),
            (
                2,
                "0",
                "* 1 FETCH (UID 7)\r\n* 2 FETCH (UID 12)\r\n",
                Some(vec![7, 12]),
            ),
            (2, "7", "* 1 FETCH (UID 7)\r\n* 2 FETCH (UID 7)\r\n", None),
            (2, "8", "* 1 FETCH (UID 7)\r\n* 2 FETCH (UID 12)\r\n", None),
        ] {
            let mut script = vec![(
                "EXAMINE \"Trash\"".into(),
                format!("* {count} EXISTS\r\n* OK [UIDVALIDITY 3] valid\r\n"),
            )];
            if count > 0 {
                script.push(("UID SEARCH ALL".into(), format!("* SEARCH {search}\r\n")));
                script.push(("UID FETCH 1:* (UID)".into(), fetched.into()));
            }
            let (mut client, server) = scripted(script).await;
            let result = folder_snapshot(&mut client, "Trash", false).await;
            server.await?;
            if let Some(uids) = expected {
                assert_eq!(result?, FolderSnapshot::Imap { validity: 3, uids });
            } else {
                assert!(result.is_err());
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn checked_empty_limits_uids_and_rejects_unconfirmed_or_partial_deletes()
    -> crate::Result<()> {
        let expected = FolderSnapshot::Imap {
            validity: 3,
            uids: vec![7, 12],
        };
        for scenario in [
            "epoch",
            "replacement",
            "incomplete",
            "foreign_deleted",
            "residual",
            "ok",
            "fallback",
        ] {
            let epoch = if scenario == "epoch" { 4 } else { 3 };
            let ids = match scenario {
                "replacement" => "7 11",
                "incomplete" => "7",
                _ => "12 7",
            };
            let mut script = vec![
                (
                    "SELECT \"Trash\"".into(),
                    format!("* 2 EXISTS\r\n* OK [UIDVALIDITY {epoch}] valid\r\n"),
                ),
                ("UID SEARCH ALL".into(), format!("* SEARCH {ids}\r\n")),
            ];
            if scenario == "incomplete" {
                script.push(("UID FETCH 1:* (UID)".into(), "* 1 FETCH (UID 7)\r\n".into()));
            }
            if !matches!(scenario, "epoch" | "replacement" | "incomplete") {
                let fallback = matches!(scenario, "foreign_deleted" | "fallback");
                let caps = if fallback { "" } else { " UIDPLUS" };
                script.push((
                    "CAPABILITY".into(),
                    format!("* CAPABILITY IMAP4rev1{caps}\r\n"),
                ));
                script.push((
                    "UID STORE 1:12 +FLAGS.SILENT (\\Deleted)".into(),
                    String::new(),
                ));
                if fallback {
                    let extra = if scenario == "foreign_deleted" {
                        " 13"
                    } else {
                        ""
                    };
                    script.push((
                        "UID SEARCH DELETED".into(),
                        format!("* SEARCH 7 12{extra}\r\n"),
                    ));
                }
                if scenario != "foreign_deleted" {
                    let command = if fallback {
                        "EXPUNGE"
                    } else {
                        "UID EXPUNGE 1:12"
                    };
                    script.push((command.into(), String::new()));
                    let (count, rest) = if scenario == "residual" {
                        (1, " 7")
                    } else {
                        (0, "")
                    };
                    script.push((
                        "EXAMINE \"Trash\"".into(),
                        format!("* {count} EXISTS\r\n* OK [UIDVALIDITY 3] valid\r\n"),
                    ));
                    if count > 0 {
                        script.push(("UID SEARCH ALL".into(), format!("* SEARCH{rest}\r\n")));
                    }
                }
            }
            let (mut client, server) = scripted(script).await;
            let result = empty_folder(&mut client, "Trash", Some(&expected), false).await;
            server.await?;
            if matches!(scenario, "ok" | "fallback") {
                result?;
            } else {
                assert!(
                    matches!(
                        result,
                        Err(ProviderError::Permanent(_) | ProviderError::Other(_))
                    ),
                    "{scenario}: {result:?}"
                );
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn move_uses_copyuid_or_requests_relocation_when_disabled() -> crate::Result<()> {
        for disabled in [false, true] {
            let (mut client, server) = scripted(vec![
                (
                    "CAPABILITY".into(),
                    "* CAPABILITY IMAP4rev1 MOVE UIDPLUS\r\n".into(),
                ),
                (
                    "SELECT \"INBOX\"".into(),
                    "* 1 EXISTS\r\n* OK [UIDVALIDITY 1] valid\r\n".into(),
                ),
                (
                    "UID FETCH 7 (UID FLAGS)".into(),
                    "* 1 FETCH (UID 7 FLAGS (\\Seen))\r\n".into(),
                ),
                (
                    "UID MOVE 7 \"Target\"".into(),
                    "* OK [COPYUID 5 7 42] moved\r\n* 1 EXPUNGE\r\n".into(),
                ),
            ])
            .await;
            let loc = MessageLocation {
                gmail_id: None,
                rfc_message_id: Some("7@example.test".into()),
                locations: vec![RemoteLocation {
                    folder: "INBOX".into(),
                    uid_validity: Some(1),
                    uid: Some(7),
                }],
            };
            let (outcome, native) = timeout(
                Duration::from_secs(2),
                uid_move(
                    &mut client,
                    &loc,
                    "Target",
                    disabled,
                    false,
                    &Mutex::new(()),
                ),
            )
            .await??;
            server.await?;
            assert!(native);
            assert_eq!(outcome.new_uid, (!disabled).then_some(42));
            assert_eq!(outcome.uid_validity, (!disabled).then_some(5));
            assert_eq!(outcome.needs_relocate, disabled);
        }
        Ok(())
    }

    #[tokio::test]
    async fn queue_snoozes_and_wakes_without_sync_when_move_reports_the_source_epoch()
    -> crate::Result<()> {
        use simplemail_core::{
            queue::QueueProcessor,
            store::{Account, MailStore},
        };

        struct ScriptedProvider(Mutex<Session<DuplexStream>>);

        impl MailProvider for ScriptedProvider {
            fn list_folders(&self) -> ProviderFuture<'_, Vec<RemoteFolder>> {
                unreachable!("the queue can finish before folder sync")
            }

            fn set_starred<'a>(
                &'a self,
                _: &'a MessageLocation,
                _: bool,
            ) -> ProviderFuture<'a, ()> {
                unreachable!("the queue only changes the read flag")
            }

            fn fetch_message_state<'a>(
                &'a self,
                _: &'a MessageLocation,
            ) -> ProviderFuture<'a, Option<RemoteMessageState>> {
                unreachable!("the queue has a verified destination")
            }

            fn ensure_snoozed_folder(&self) -> ProviderFuture<'_, RemoteFolder> {
                Box::pin(async { Ok(folder_info(FLAT_SNOOZED_FOLDER, Some("/"), &[])) })
            }

            fn set_read<'a>(
                &'a self,
                loc: &'a MessageLocation,
                value: bool,
            ) -> ProviderFuture<'a, ()> {
                Box::pin(
                    async move { set_flag(&mut *self.0.lock().await, loc, "\\Seen", value).await },
                )
            }

            fn move_message<'a>(
                &'a self,
                loc: &'a MessageLocation,
                target: &'a str,
            ) -> ProviderFuture<'a, MoveOutcome> {
                Box::pin(async move {
                    let mut session = self.0.lock().await;
                    let (receipt, native) =
                        uid_move(&mut *session, loc, target, false, false, &Mutex::new(())).await?;
                    assert!(native);
                    Ok(confirmed_move_or_relocate(confirm_move_destination(
                        &mut *session,
                        target,
                        receipt.new_uid.unwrap(),
                        receipt.uid_validity,
                        loc.rfc_message_id.as_deref(),
                    ))
                    .await)
                })
            }
        }

        let caps = || {
            (
                "CAPABILITY".into(),
                "* CAPABILITY IMAP4rev1 MOVE UIDPLUS\r\n".into(),
            )
        };
        let mailbox = |epoch| format!("* 1 EXISTS\r\n* OK [UIDVALIDITY {epoch}] valid\r\n");
        let header = |uid| {
            let data = "Message-ID: <move@example.test>\r\n\r\n";
            format!(
                "* 1 FETCH (UID {uid} BODY[HEADER.FIELDS (MESSAGE-ID)] {{{}}}\r\n{data})\r\n",
                data.len()
            )
        };
        let (session, server) = scripted(vec![
            caps(),
            ("SELECT \"INBOX\"".into(), mailbox(1391658972)),
            (
                "UID FETCH 1685 (UID FLAGS)".into(),
                "* 1 FETCH (UID 1685 FLAGS (\\Seen))\r\n".into(),
            ),
            (
                "UID MOVE 1685 \"SimpleMail Snoozed\"".into(),
                "* OK [COPYUID 1391658972 1685 7] moved\r\n".into(),
            ),
            ("EXAMINE \"SimpleMail Snoozed\"".into(), mailbox(1796875611)),
            (
                "UID FETCH 7 (UID BODY.PEEK[HEADER.FIELDS (MESSAGE-ID)])".into(),
                header(7),
            ),
            ("SELECT \"SimpleMail Snoozed\"".into(), mailbox(1796875611)),
            (
                "UID FETCH 7 (UID FLAGS)".into(),
                "* 1 FETCH (UID 7 FLAGS (\\Seen))\r\n".into(),
            ),
            ("UID STORE 7 -FLAGS.SILENT (\\Seen)".into(), String::new()),
            caps(),
            ("SELECT \"SimpleMail Snoozed\"".into(), mailbox(1796875611)),
            (
                "UID FETCH 7 (UID FLAGS)".into(),
                "* 1 FETCH (UID 7 FLAGS ())\r\n".into(),
            ),
            (
                "UID MOVE 7 \"INBOX\"".into(),
                "* OK [COPYUID 1796875611 7 1686] moved\r\n".into(),
            ),
            ("EXAMINE \"INBOX\"".into(), mailbox(1391658972)),
            (
                "UID FETCH 1686 (UID BODY.PEEK[HEADER.FIELDS (MESSAGE-ID)])".into(),
                header(1686),
            ),
        ])
        .await;
        let store = Arc::new(MailStore::open_in_memory()?);
        store.insert_account(&Account {
            id: "qq-test".into(),
            email: "qq@example.test".into(),
            transport: "imap".into(),
            keychain_ref: "test:qq-move".into(),
            ..Default::default()
        })?;
        let inbox = store.upsert_folder("qq-test", &folder_info("INBOX", Some("/"), &[]))?;
        let snoozed =
            store.upsert_folder("qq-test", &folder_info(FLAT_SNOOZED_FOLDER, Some("/"), &[]))?;
        for (id, validity) in [(inbox, 1391658972), (snoozed, 1796875611)] {
            store.update_imap_cursor(
                id,
                ImapCursor {
                    uid_validity: Some(validity),
                    ..Default::default()
                },
            )?;
        }
        let id = store.upsert_imap_message(
            inbox,
            1685,
            &MessageMetadata {
                rfc_message_id: Some("move@example.test".into()),
                is_read: true,
                ..Default::default()
            },
        )?;
        let (events, _) = tokio::sync::broadcast::channel(8);
        let queue = QueueProcessor::new(
            store.clone(),
            Arc::new(ScriptedProvider(Mutex::new(session))),
            Arc::new(events),
            "qq-test".into(),
        )?;
        let expires = std::time::UNIX_EPOCH.elapsed()?.as_secs() as i64 + 60;
        queue.snooze_message(id, expires)?;
        timeout(Duration::from_secs(2), queue.drain()).await??;
        let (_, locations) = store.message_detail(id)?.unwrap();
        assert_eq!(
            locations,
            [RemoteLocation {
                folder: FLAT_SNOOZED_FOLDER.into(),
                uid_validity: Some(1796875611),
                uid: Some(7),
            }]
        );
        assert!(store.pending_ops("qq-test")?.is_empty());

        queue.unsnooze_message(id, true)?;
        timeout(Duration::from_secs(2), queue.drain()).await??;
        let (message, locations) = store.message_detail(id)?.unwrap();
        assert!(!message.is_read);
        assert_eq!(
            locations,
            [RemoteLocation {
                folder: "INBOX".into(),
                uid_validity: Some(1391658972),
                uid: Some(1686),
            }]
        );
        assert!(store.pending_ops("qq-test")?.is_empty());
        server.await?;
        Ok(())
    }

    #[tokio::test]
    async fn acknowledged_move_remains_successful_if_its_destination_cannot_be_verified()
    -> crate::Result<()> {
        let data = "Message-ID: <other-move@example.test>\r\n\r\n";
        for examine in [
            "* OK [UIDVALIDITY 1796875611] valid\r\n",
            "tagged: NO unavailable",
        ] {
            let mut script = vec![("EXAMINE \"Target\"".into(), examine.into())];
            if !examine.starts_with("tagged:") {
                script.push((
                    "UID FETCH 7 (UID BODY.PEEK[HEADER.FIELDS (MESSAGE-ID)])".into(),
                    format!(
                        "* 1 FETCH (UID 7 BODY[HEADER.FIELDS (MESSAGE-ID)] {{{}}}\r\n{data})\r\n",
                        data.len()
                    ),
                ));
            }
            script.push(("NOOP".into(), String::new()));
            let (mut session, server) = scripted(script).await;
            let result = confirmed_move_or_relocate(confirm_move_destination(
                &mut session,
                "Target",
                7,
                Some(1391658972),
                Some("move@example.test"),
            ))
            .await;
            assert_eq!(result, unresolved_move());
            session.run_command_and_check_ok("NOOP").await?;
            server.await?;
        }
        Ok(())
    }

    #[tokio::test]
    async fn unsnooze_verifies_the_stale_uid_when_message_id_search_is_empty() -> crate::Result<()>
    {
        let location = MessageLocation {
            gmail_id: None,
            rfc_message_id: Some("wake@example.test".into()),
            locations: vec![RemoteLocation {
                folder: FLAT_SNOOZED_FOLDER.into(),
                uid_validity: Some(1391658972),
                uid: Some(2),
            }],
        };
        for (found_uid, found_id, already_deleted) in [
            (2, "wake@example.test", false),
            (2, "other-wake@example.test", false),
            (3, "wake@example.test", false),
            (2, "wake@example.test", true),
        ] {
            let matches = found_uid == 2 && found_id == "wake@example.test";
            let locate = |flags| {
                let header = format!("Message-ID: <{found_id}>\r\n\r\n");
                [
                    (
                        "SELECT \"SimpleMail Snoozed\"".into(),
                        "* 2 EXISTS\r\n* OK [UIDVALIDITY 1796875611] valid\r\n".into(),
                    ),
                    (
                        "UID SEARCH HEADER Message-ID \"wake@example.test\"".into(),
                        "* SEARCH\r\n".into(),
                    ),
                    (
                        "UID FETCH 2 (UID FLAGS BODY.PEEK[HEADER.FIELDS (MESSAGE-ID)])".into(),
                        format!(
                            "* 2 FETCH (UID {found_uid} FLAGS ({flags}) BODY[HEADER.FIELDS (MESSAGE-ID)] {{{}}}\r\n{header})\r\n",
                            header.len()
                        ),
                    ),
                ]
            };
            let mut script = Vec::from(locate("\\Seen"));
            if matches {
                script.push(("UID STORE 2 -FLAGS.SILENT (\\Seen)".into(), String::new()));
            }
            script.push((
                "CAPABILITY".into(),
                "* CAPABILITY IMAP4rev1 UIDPLUS\r\n".into(),
            ));
            script.extend(locate(if already_deleted { "\\Deleted" } else { "" }));
            if already_deleted {
                script.extend([
                    (
                        "EXAMINE \"INBOX\"".into(),
                        "* OK [UIDVALIDITY 1391658972] valid\r\n".into(),
                    ),
                    (
                        "UID SEARCH HEADER Message-ID \"wake@example.test\"".into(),
                        "* SEARCH\r\n".into(),
                    ),
                ]);
            } else if matches {
                script.extend([
                    (
                        "UID COPY 2 \"INBOX\"".into(),
                        "tagged: OK [COPYUID 1391658972 2 42] copied".into(),
                    ),
                    (
                        "UID STORE 2 +FLAGS.SILENT (\\Deleted)".into(),
                        String::new(),
                    ),
                    ("UID EXPUNGE 2".into(), String::new()),
                ]);
            }
            script.push(("NOOP".into(), String::new()));
            let (mut session, server) = scripted(script).await;
            let read = set_flag(&mut session, &location, "\\Seen", false).await;
            let moved = uid_move(
                &mut session,
                &location,
                "INBOX",
                false,
                false,
                &Mutex::new(()),
            )
            .await;
            if matches {
                read?;
            } else {
                assert!(matches!(read, Err(ProviderError::Transient(_))));
            }
            if matches && !already_deleted {
                assert_eq!(
                    moved?.0,
                    MoveOutcome {
                        new_uid: Some(42),
                        uid_validity: Some(1391658972),
                        needs_relocate: false,
                    }
                );
            } else {
                assert!(matches!(moved, Err(ProviderError::Transient(_))));
            }
            session.run_command_and_check_ok("NOOP").await?;
            server.await?;
        }
        Ok(())
    }

    #[tokio::test]
    async fn idle_sends_done_on_refresh_change_and_cancellation() -> crate::Result<()> {
        for mode in [IdleEvent::Timeout, IdleEvent::Changed, IdleEvent::Cancelled] {
            let (client, server) = tokio::io::duplex(4096);
            let (stop, cancel) = watch::channel(false);
            let (entered, ready) = tokio::sync::oneshot::channel();
            let server = tokio::spawn(async move {
                let mut server = BufReader::new(server);
                for (expected, replies) in [
                    ("LOGIN \"user\" \"pass\"", ""),
                    ("CAPABILITY", "* CAPABILITY IMAP4rev1 IDLE\r\n"),
                    ("EXAMINE \"INBOX\"", "* 0 EXISTS\r\n"),
                ] {
                    let mut line = String::new();
                    server.read_line(&mut line).await.unwrap();
                    let (tag, command) = line.trim_end().split_once(' ').unwrap();
                    assert_eq!(command, expected);
                    server
                        .write_all(format!("{replies}{tag} OK complete\r\n").as_bytes())
                        .await
                        .unwrap();
                }
                let mut line = String::new();
                server.read_line(&mut line).await.unwrap();
                let (tag, command) = line.trim_end().split_once(' ').unwrap();
                assert_eq!(command, "IDLE");
                server.write_all(b"+ idling\r\n").await.unwrap();
                if mode == IdleEvent::Changed {
                    server.write_all(b"* 1 EXISTS\r\n").await.unwrap();
                }
                entered.send(()).unwrap();
                let mut done = String::new();
                server.read_line(&mut done).await.unwrap();
                assert_eq!(done, "DONE\r\n");
                server
                    .write_all(format!("{tag} OK complete\r\n").as_bytes())
                    .await
                    .unwrap();
                let mut logout = String::new();
                server.read_line(&mut logout).await.unwrap();
                let (tag, command) = logout.trim_end().split_once(' ').unwrap();
                assert_eq!(command, "LOGOUT");
                server
                    .write_all(format!("* BYE closing\r\n{tag} OK complete\r\n").as_bytes())
                    .await
                    .unwrap();
            });
            let session = Client::new(client).login("user", "pass").await.unwrap();
            let keep_alive = async {
                ready.await.unwrap();
                if mode == IdleEvent::Cancelled {
                    stop.send(true).unwrap();
                }
                server.await
            };
            let refresh = if mode == IdleEvent::Timeout {
                Duration::from_millis(20)
            } else {
                Duration::from_secs(3)
            };
            let (result, server) = timeout(Duration::from_secs(2), async {
                tokio::join!(idle(session, refresh, cancel), keep_alive)
            })
            .await?;
            server?;
            assert_eq!(result?, mode);
        }
        Ok(())
    }
}
