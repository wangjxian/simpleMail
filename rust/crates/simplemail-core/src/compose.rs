use std::{
    collections::HashSet,
    fs::{self, File},
    io::Read,
    path::PathBuf,
};

use lettre::{
    Address, Message,
    address::Envelope,
    message::{
        Attachment, Mailbox, MultiPart, SinglePart,
        header::{ContentType, HeaderName, HeaderValue},
    },
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{provider::MailAddress, store::StoreResult};

const MAX_COMPOSE_ATTACHMENTS: u64 = 20 * 1024 * 1024;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComposePayload {
    pub from_email: String,
    pub from_name: String,
    pub to: Vec<MailAddress>,
    pub cc: Vec<MailAddress>,
    pub bcc: Vec<MailAddress>,
    pub subject: String,
    pub body_html: String,
    pub importance: Importance,
    pub in_reply_to: Option<String>,
    pub references_hdr: Option<String>,
    pub attachments: Vec<ComposeAttachment>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Importance {
    #[default]
    Normal,
    High,
    Low,
}

impl Importance {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::High => "high",
            Self::Low => "low",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComposeAttachment {
    pub path: PathBuf,
    pub filename: String,
    pub mime_type: String,
}

#[derive(Debug)]
pub struct ComposedMessage {
    pub rfc_message_id: String,
    pub envelope_from: String,
    pub envelope_recipients: Vec<String>,
    pub raw_mime: Vec<u8>,
}

fn prepare_composed_body(
    html: &str,
    message_uuid: &str,
) -> StoreResult<(simplemail_mime::ComposedBody, u64)> {
    let composed = simplemail_mime::sanitize_composed_body(
        html,
        message_uuid,
        MAX_COMPOSE_ATTACHMENTS as usize,
    )?;
    let used: u64 = composed
        .inline_images
        .iter()
        .map(|image| image.bytes.len() as u64)
        .sum();
    Ok((composed, MAX_COMPOSE_ATTACHMENTS - used))
}

pub fn compose_attachment_budget(html: &str) -> StoreResult<u64> {
    prepare_composed_body(html, &Uuid::new_v4().to_string()).map(|(_, budget)| budget)
}

pub fn compose_message(
    payload: &ComposePayload,
    include_bcc_header: bool,
) -> StoreResult<ComposedMessage> {
    compose(payload, include_bcc_header, None)
}

pub(crate) fn compose(
    payload: &ComposePayload,
    include_bcc_header: bool,
    draft_id: Option<i64>,
) -> StoreResult<ComposedMessage> {
    validate_header(&payload.subject)?;
    let from = mailbox(&payload.from_email, &payload.from_name)?;
    let message_uuid = Uuid::new_v4().to_string();
    let rfc_message_id = format!("<{message_uuid}@{}>", from.email.domain());
    let mut builder = Message::builder()
        .from(from.clone())
        .subject(&payload.subject)
        .message_id(Some(rfc_message_id.clone()));
    if let Some(id) = draft_id {
        builder = builder.raw_header(HeaderValue::new(
            HeaderName::new_from_ascii_str("X-SimpleMail-Draft-Id"),
            id.to_string(),
        ));
    }
    let mut recipients = Vec::new();
    let mut seen = HashSet::new();
    for (addresses, kind) in [(&payload.to, 0), (&payload.cc, 1), (&payload.bcc, 2)] {
        for addr in addresses {
            let recipient = match mailbox(&addr.email, &addr.name) {
                Ok(recipient) => recipient,
                Err(_) if draft_id.is_some() => continue,
                Err(error) => return Err(error),
            };
            if seen.insert(recipient.email.clone()) {
                recipients.push(recipient.email.clone());
            }
            builder = match kind {
                0 => builder.to(recipient),
                1 => builder.cc(recipient),
                _ => builder.bcc(recipient),
            };
        }
    }
    if include_bcc_header {
        builder = builder.keep_bcc();
    }
    if let Some(value) = &payload.in_reply_to {
        builder = builder.in_reply_to(format_reply_message_ids(value)?);
    }
    if let Some(value) = &payload.references_hdr {
        builder = builder.references(format_reply_message_ids(value)?);
    }
    if payload.importance != Importance::Normal {
        let priority = if payload.importance == Importance::High {
            "1 (Highest)"
        } else {
            "5 (Lowest)"
        };
        builder = builder
            .raw_header(HeaderValue::new(
                HeaderName::new_from_ascii_str("Importance"),
                payload.importance.as_str().into(),
            ))
            .raw_header(HeaderValue::new(
                HeaderName::new_from_ascii_str("X-Priority"),
                priority.into(),
            ));
    }

    let (composed, mut remaining) = prepare_composed_body(&payload.body_html, &message_uuid)?;
    let alternative = MultiPart::alternative().singlepart(SinglePart::plain(composed.plain));
    let alternative = if composed.inline_images.is_empty() {
        alternative.singlepart(SinglePart::html(composed.html))
    } else {
        let mut related = MultiPart::related().singlepart(SinglePart::html(composed.html));
        for image in composed.inline_images {
            related = related.singlepart(
                Attachment::new_inline(image.content_id)
                    .body(image.bytes, ContentType::parse(&image.mime_type)?),
            );
        }
        alternative.multipart(related)
    };
    let body = if payload.attachments.is_empty() {
        alternative
    } else {
        let mut mixed = MultiPart::mixed().multipart(alternative);
        for attachment in &payload.attachments {
            validate_header(&attachment.filename)?;
            validate_header(&attachment.mime_type)?;
            let mut data = Vec::new();
            let file = match open_attachment(&attachment.path) {
                Ok(file) => file,
                Err(error)
                    if draft_id.is_some() && error.kind() == std::io::ErrorKind::NotFound =>
                {
                    continue;
                }
                Err(error) => return Err(error.into()),
            };
            let metadata = file.metadata()?;
            if !metadata.is_file() || metadata.len() > remaining {
                return Err("attachments must be regular files totaling at most 20 MiB".into());
            }
            file.take(remaining + 1).read_to_end(&mut data)?;
            remaining = remaining
                .checked_sub(data.len() as u64)
                .ok_or("attachments exceed the 20 MiB size limit")?;
            mixed = mixed.singlepart(
                Attachment::new(simplemail_mime::sanitize_filename(&attachment.filename))
                    .body(data, ContentType::parse(&attachment.mime_type)?),
            );
        }
        mixed
    };

    // Lettre requires a nonempty envelope even for an unsent draft without recipients.
    let envelope = if draft_id.is_some() && recipients.is_empty() {
        vec![from.email.clone()]
    } else {
        recipients.clone()
    };
    let message = builder
        .envelope(Envelope::new(Some(from.email.clone()), envelope)?)
        .multipart(body)?;
    Ok(ComposedMessage {
        rfc_message_id,
        envelope_from: from.email.to_string(),
        envelope_recipients: recipients
            .into_iter()
            .map(|address| address.to_string())
            .collect(),
        raw_mime: message.formatted(),
    })
}

fn open_attachment(path: &std::path::Path) -> std::io::Result<File> {
    if !fs::metadata(path)?.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "attachments must be regular files",
        ));
    }
    File::open(path)
}

fn mailbox(email: &str, name: &str) -> StoreResult<Mailbox> {
    validate_header(email)?;
    validate_header(name)?;
    let address: Address = email.parse()?;
    Ok(Mailbox::new(
        (!name.is_empty()).then(|| name.to_owned()),
        address,
    ))
}

fn validate_header(value: &str) -> StoreResult<()> {
    if value.chars().any(char::is_control) {
        return Err("invalid control character in mail header".into());
    }
    Ok(())
}

pub fn format_reply_message_ids(value: &str) -> StoreResult<String> {
    validate_header(value)?;
    let mut formatted = Vec::new();
    for id in value.split_ascii_whitespace() {
        let inner = id
            .strip_prefix('<')
            .and_then(|id| id.strip_suffix('>'))
            .unwrap_or(id);
        if inner.contains(['<', '>'])
            || !inner
                .split_once('@')
                .is_some_and(|(left, right)| !left.is_empty() && !right.is_empty())
        {
            return Err("invalid reply Message-ID header".into());
        }
        formatted.push(format!("<{inner}>"));
    }
    if formatted.is_empty() {
        return Err("invalid reply Message-ID header".into());
    }
    Ok(formatted.join(" "))
}
