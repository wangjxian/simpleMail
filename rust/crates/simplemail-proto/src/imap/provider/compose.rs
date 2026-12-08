use futures_util::TryStreamExt;
use lettre::{Address, address::Envelope};
use tokio::io::AsyncWriteExt;

use super::{
    FolderRole, ImapSession, NameAttribute, ProviderError, ProviderResult, Response, ResponseCode,
    Status, disconnected, folder_info, has, protocol_error, quoted, read_command, read_tagged,
    search_rfc, search_uids, single_uid,
};

pub(super) async fn upsert_draft(
    session: &mut ImapSession,
    raw: Vec<u8>,
    rfc: String,
    disable_uidplus: bool,
) -> ProviderResult<String> {
    let caps = session.capabilities().await.map_err(protocol_error)?;
    let uidplus = !disable_uidplus && has(&caps, "UIDPLUS");
    let mut folder = None;
    if has(&caps, "SPECIAL-USE") {
        match drafts_folder(session, "LIST \"\" \"*\" RETURN (SPECIAL-USE)").await {
            Ok(found) => folder = found,
            Err(ProviderError::Permanent(_)) => {}
            Err(error) => return Err(error),
        }
    }
    if folder.is_none() {
        folder = drafts_folder(session, "LIST \"\" \"*\"").await?;
    }
    let folder = folder.ok_or_else(|| {
        ProviderError::MailboxUnavailable(
            "No Drafts mailbox found; create or enable it on the server".into(),
        )
    })?;
    let appended = append_draft(session, &folder, &raw).await?;
    let (validity, uid) = if let Some(location) = appended.filter(|_| uidplus) {
        location
    } else {
        let mailbox = session.examine(&folder).await.map_err(protocol_error)?;
        let validity = mailbox
            .uid_validity
            .ok_or_else(|| ProviderError::Other("Drafts has no UIDVALIDITY".into()))?;
        let uid = search_rfc(session, &rfc).await?.ok_or_else(|| {
            ProviderError::AmbiguousMessage(
                "The uploaded draft could not be uniquely located".into(),
            )
        })?;
        (validity, uid)
    };
    Ok(format!("{folder}\0{validity}:{uid}"))
}

async fn drafts_folder(session: &mut ImapSession, command: &str) -> ProviderResult<Option<String>> {
    use async_imap::imap_proto::MailboxDatum;
    let mut special = None;
    let mut fallback = None;
    read_command(session, command, None, |response| {
        if let Response::MailboxData(MailboxDatum::List(data)) = response
            && !data.name_attributes.contains(&NameAttribute::NoSelect)
        {
            if data.name_attributes.contains(&NameAttribute::Drafts) {
                special.get_or_insert_with(|| data.name.to_string());
            } else if folder_info(&data.name, data.delimiter.as_deref(), &data.name_attributes).role
                == Some(FolderRole::Drafts)
            {
                fallback.get_or_insert_with(|| data.name.to_string());
            }
        }
    })
    .await?;
    Ok(special.or(fallback))
}

// async-imap's append() discards APPENDUID. Read the tagged response on the same session.
async fn append_draft(
    session: &mut ImapSession,
    folder: &str,
    raw: &[u8],
) -> ProviderResult<Option<(u32, u32)>> {
    let command = format!(
        "APPEND {} (\\Draft \\Seen) {{{}}}",
        quoted(folder)?,
        raw.len()
    );
    let tag = session
        .run_command(&command)
        .await
        .map_err(protocol_error)?;
    loop {
        let response = session
            .read_response()
            .await
            .map_err(|_| disconnected())?
            .ok_or_else(disconnected)?;
        match response.parsed() {
            Response::Continue(_) => break,
            Response::Done { tag: returned, .. } if *returned == tag => {
                return Err(ProviderError::Permanent(
                    "IMAP rejected the draft upload".into(),
                ));
            }
            Response::Data {
                status: Status::Bye,
                ..
            } => return Err(disconnected()),
            _ => {}
        }
    }
    let stream = session.get_mut();
    stream.write_all(raw).await.map_err(|_| disconnected())?;
    stream
        .write_all(b"\r\n")
        .await
        .map_err(|_| disconnected())?;
    stream.flush().await.map_err(|_| disconnected())?;
    let mut location = None;
    let response_tag = tag.clone();
    read_tagged(session, tag, None, |response| {
        if let Response::Done {
            tag,
            status: Status::Ok,
            outcome,
        } = response
            && *tag == response_tag
            && let Some(ResponseCode::AppendUid(validity, ids)) = &outcome.code
        {
            location = single_uid(ids).map(|uid| (*validity, uid));
        }
    })
    .await?;
    Ok(location)
}

pub(super) async fn delete_draft(
    session: &mut ImapSession,
    reference: &str,
    allow_uidplus: bool,
) -> ProviderResult<Option<String>> {
    let caps = session.capabilities().await.map_err(protocol_error)?;
    delete_selected_draft(session, reference, allow_uidplus && has(&caps, "UIDPLUS")).await
}

async fn delete_selected_draft(
    session: &mut ImapSession,
    reference: &str,
    uidplus: bool,
) -> ProviderResult<Option<String>> {
    let Some((folder, (validity, uid))) = reference.split_once('\0').and_then(|(folder, id)| {
        let (validity, uid) = id.split_once(':')?;
        let validity = validity.parse::<std::num::NonZeroU32>().ok()?.get();
        let uid = uid.parse::<std::num::NonZeroU32>().ok()?.get();
        Some((folder, (validity, uid)))
    }) else {
        return Err(ProviderError::Permanent(
            "Invalid IMAP draft reference".into(),
        ));
    };
    let mut names = session
        .list(None, Some(folder))
        .await
        .map_err(protocol_error)?;
    let mut exists = false;
    while let Some(name) = names.try_next().await.map_err(protocol_error)? {
        exists |= name.name() == folder && !name.attributes().contains(&NameAttribute::NoSelect);
    }
    drop(names);
    if !exists {
        return Ok(None);
    }
    let mailbox = session.select(folder).await.map_err(protocol_error)?;
    if mailbox.uid_validity != Some(validity)
        || search_uids(session, &format!("UID {uid}"))
            .await?
            .is_empty()
    {
        return Ok(None);
    }
    session
        .run_command_and_check_ok(format!("UID STORE {uid} +FLAGS.SILENT (\\Deleted)"))
        .await
        .map_err(protocol_error)?;
    if !uidplus
        && search_uids(session, "DELETED")
            .await?
            .iter()
            .any(|other| *other != uid)
    {
        return Ok(Some(
            "The previous draft was marked deleted. Expunge was skipped to preserve other messages.".into(),
        ));
    }
    let command = if uidplus {
        format!("UID EXPUNGE {uid}")
    } else {
        "EXPUNGE".into()
    };
    session
        .run_command_and_check_ok(command)
        .await
        .map_err(protocol_error)?;
    Ok(None)
}

pub(super) fn smtp_envelope(from: &str, to: &[String], raw: &[u8]) -> ProviderResult<Envelope> {
    let invalid = || ProviderError::Permanent("Invalid SMTP envelope".into());
    for line in raw
        .split(|byte| *byte == b'\n')
        .take_while(|line| !line.is_empty() && *line != b"\r")
    {
        if line
            .get(..4)
            .is_some_and(|header| header.eq_ignore_ascii_case(b"Bcc:"))
        {
            return Err(ProviderError::Permanent(
                "SMTP message contains a Bcc header".into(),
            ));
        }
    }
    let from = from.parse::<Address>().map_err(|_| invalid())?;
    let to = to
        .iter()
        .map(|address| address.parse::<Address>())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| invalid())?;
    Envelope::new(Some(from), to).map_err(|_| invalid())
}
