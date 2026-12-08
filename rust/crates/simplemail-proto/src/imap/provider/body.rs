use std::fmt::Debug;

use async_imap::{
    Session,
    imap_proto::{
        AttributeValue, BodyStructure, MessageSection, SectionPath,
        rfc3501::body_structure::ContentEncoding,
    },
};
use mail_parser::{MessageParser, MimeHeaders};
use simplemail_core::{
    cache::MAX_ATTACHMENT_BYTES,
    provider::{ProviderError, ProviderFuture, ProviderResult},
};
use simplemail_mime::{BodyPart, BodySource, ParsedAttachment, decode_transfer, normalize_cid};
use tokio::io::{AsyncRead, AsyncWrite};

use super::{COMMAND_REJECTED, checked_fetch, checked_fetch_with_parse_error, header, missing};

type Transfer = (Vec<u8>, Vec<u8>);
pub(super) const UNPARSEABLE_STRUCTURE: &str = "unparseable IMAP body structure";
const BASE64_OCTETS: u64 = MAX_ATTACHMENT_BYTES.div_ceil(3) * 4;
// RFC 2045 base64 may add CRLF after every 76 characters.
const MAX_BASE64_TRANSFER_BYTES: u64 = BASE64_OCTETS.div_ceil(76) * 78;

pub(super) fn invalid_part() -> ProviderError {
    ProviderError::Permanent("invalid or missing IMAP attachment part".into())
}

pub(super) fn section_path(section: &str) -> Option<Vec<u32>> {
    if section.len() > 128 {
        return None;
    }
    section
        .split('.')
        .map(|piece| {
            if piece.is_empty() || !piece.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            piece.parse::<u32>().ok().filter(|&n| n != 0)
        })
        .collect()
}

fn section_string(section: &[u32]) -> String {
    section
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(".")
}

fn check_size(size: u64) -> ProviderResult<()> {
    if size > MAX_ATTACHMENT_BYTES {
        return Err(ProviderError::Permanent(
            "IMAP download exceeds the 100 MiB limit".into(),
        ));
    }
    Ok(())
}

fn check_transfer_size(size: u64, encoding: &str) -> ProviderResult<()> {
    if encoding == "base64" && size <= MAX_BASE64_TRANSFER_BYTES {
        return Ok(());
    }
    check_size(size)
}

fn estimated_decoded_size(octets: u32, encoding: &str) -> usize {
    let octets = u64::from(octets);
    if encoding != "base64" {
        return octets as usize;
    }
    let estimate = octets * 3 / 4;
    // Line breaks can inflate the estimate above the cache's preflight limit.
    if octets <= MAX_BASE64_TRANSFER_BYTES {
        estimate.min(MAX_ATTACHMENT_BYTES) as usize
    } else {
        estimate as usize
    }
}

async fn message_size<T: AsyncRead + AsyncWrite + Unpin + Debug + Send>(
    session: &mut Session<T>,
    uid: u32,
) -> ProviderResult<u32> {
    checked_fetch(
        session,
        &format!("UID FETCH {uid} (UID RFC822.SIZE)"),
        |found, attrs| {
            (found == uid)
                .then(|| {
                    attrs.iter().find_map(|attr| match attr {
                        AttributeValue::Rfc822Size(size) => Some(*size),
                        _ => None,
                    })
                })
                .flatten()
        },
    )
    .await?
    .pop()
    .ok_or_else(missing)
}

pub(super) async fn raw<T: AsyncRead + AsyncWrite + Unpin + Debug + Send>(
    session: &mut Session<T>,
    uid: u32,
) -> ProviderResult<Vec<u8>> {
    let size = message_size(session, uid).await?;
    raw_with_size(session, uid, size).await
}

async fn raw_with_size<T: AsyncRead + AsyncWrite + Unpin + Debug + Send>(
    session: &mut Session<T>,
    uid: u32,
    size: u32,
) -> ProviderResult<Vec<u8>> {
    check_size(size.into())?;
    let bytes = checked_fetch(
        session,
        &format!("UID FETCH {uid} (UID BODY.PEEK[])"),
        |found, attrs| {
            (found == uid)
                .then(|| {
                    attrs.iter().find_map(|attr| match attr {
                        AttributeValue::BodySection {
                            section: None,
                            data: Some(data),
                            ..
                        }
                        | AttributeValue::Rfc822(Some(data)) => Some(data.to_vec()),
                        _ => None,
                    })
                })
                .flatten()
        },
    )
    .await?
    .pop()
    .ok_or_else(missing)?;
    check_size(bytes.len() as u64)?;
    Ok(bytes)
}

async fn structure<T: AsyncRead + AsyncWrite + Unpin + Debug + Send>(
    session: &mut Session<T>,
    uid: u32,
) -> ProviderResult<(Vec<u8>, Option<Part>)> {
    let result = checked_fetch_with_parse_error(
        session,
        &format!("UID FETCH {uid} (UID BODYSTRUCTURE BODY.PEEK[HEADER])"),
        Some(UNPARSEABLE_STRUCTURE),
        |found, attrs| {
            if found != uid {
                return None;
            }
            let tree = attrs.iter().find_map(|attr| match attr {
                AttributeValue::BodyStructure(tree) => {
                    Some(Part::from_structure(tree, &mut Vec::new()))
                }
                _ => None,
            });
            Some((header(attrs).unwrap_or_default().to_vec(), tree))
        },
    )
    .await;
    match result {
        Ok(observations) => {
            let mut headers = Vec::new();
            let mut tree = None;
            for (found_headers, found_tree) in observations {
                if !found_headers.is_empty() {
                    headers = found_headers;
                }
                if found_tree.is_some() {
                    tree = found_tree;
                }
            }
            Ok((headers, tree))
        }
        Err(ProviderError::Permanent(_)) => Ok((Vec::new(), None)),
        Err(err) => Err(err),
    }
}

#[derive(Debug)]
enum Part {
    Multipart {
        alternative: bool,
        children: Vec<Part>,
    },
    Leaf {
        section: Vec<u32>,
        mime_type: String,
        filename: Option<String>,
        content_id: Option<String>,
        encoding: &'static str,
        size: u32,
        explicit: bool,
    },
}

impl Part {
    fn from_structure(tree: &BodyStructure<'_>, section: &mut Vec<u32>) -> Self {
        let (common, other) = match tree {
            BodyStructure::Multipart { common, bodies, .. } => {
                let alternative = common.ty.subtype.eq_ignore_ascii_case("alternative");
                let mut children = Vec::new();
                for (index, child) in bodies.iter().enumerate() {
                    section.push(index as u32 + 1);
                    children.push(Self::from_structure(child, section));
                    section.pop();
                }
                return Self::Multipart {
                    alternative,
                    children,
                };
            }
            BodyStructure::Basic { common, other, .. }
            | BodyStructure::Text { common, other, .. }
            | BodyStructure::Message { common, other, .. } => (common, other),
        };
        let mime_type = format!("{}/{}", common.ty.ty, common.ty.subtype).to_ascii_lowercase();
        let explicit = common
            .disposition
            .as_ref()
            .is_some_and(|d| d.ty.eq_ignore_ascii_case("attachment"));
        let mut headers = String::new();
        use std::fmt::Write;
        write!(headers, "Content-Type: {mime_type}").unwrap();
        write_params(
            &mut headers,
            common
                .ty
                .params
                .iter()
                .flatten()
                .map(|(n, v)| (n.as_ref(), v.as_ref())),
        );
        headers.push_str("\r\n");
        if let Some(disposition) = &common.disposition {
            write!(headers, "Content-Disposition: {}", clean(&disposition.ty)).unwrap();
            write_params(
                &mut headers,
                disposition
                    .params
                    .iter()
                    .flatten()
                    .map(|(n, v)| (n.as_ref(), v.as_ref())),
            );
            headers.push_str("\r\n");
        }
        headers.push_str("\r\n");
        let fields = MessageParser::default().parse_headers(headers.as_bytes());
        let filename = fields
            .as_ref()
            .and_then(MimeHeaders::attachment_name)
            .map(str::to_owned);
        Self::Leaf {
            section: if section.is_empty() {
                vec![1]
            } else {
                section.clone()
            },
            mime_type,
            filename,
            content_id: other.id.as_deref().and_then(normalize_cid),
            size: other.octets,
            encoding: match other.transfer_encoding {
                ContentEncoding::Base64 => "base64",
                ContentEncoding::QuotedPrintable => "quoted-printable",
                _ => "",
            },
            explicit,
        }
    }

    fn find(&self, section: &[u32]) -> Option<&Self> {
        match self {
            Self::Multipart { children, .. } => children.iter().find_map(|part| part.find(section)),
            Self::Leaf {
                section: candidate, ..
            } => (candidate == section).then_some(self),
        }
    }
}

fn clean(value: &str) -> String {
    value.replace(['\r', '\n', '\0'], "")
}

fn write_params<'a>(out: &mut String, params: impl Iterator<Item = (&'a str, &'a str)>) {
    use std::fmt::Write;
    for (name, value) in params {
        if name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"*-_".contains(&b))
        {
            write!(
                out,
                "; {name}=\"{}\"",
                clean(value).replace('\\', "\\\\").replace('"', "\\\"")
            )
            .unwrap();
        }
    }
}

async fn section<T: AsyncRead + AsyncWrite + Unpin + Debug + Send>(
    session: &mut Session<T>,
    uid: u32,
    section: &[u32],
    size: u32,
    encoding: &str,
) -> ProviderResult<Transfer> {
    check_transfer_size(size.into(), encoding)?;
    let name = section_string(section);
    let fetched = checked_fetch(
        session,
        &format!("UID FETCH {uid} (UID BODY.PEEK[{name}.MIME] BODY.PEEK[{name}])"),
        |found, attrs| {
            if found != uid {
                return None;
            }
            Some(
                attrs
                    .iter()
                    .filter_map(|attr| match attr {
                        AttributeValue::BodySection {
                            section: Some(SectionPath::Part(part, kind)),
                            data: Some(data),
                            ..
                        } if part == section
                            && matches!(kind, None | Some(MessageSection::Mime)) =>
                        {
                            Some((kind.is_none(), data.to_vec()))
                        }
                        _ => None,
                    })
                    .collect::<Vec<_>>(),
            )
        },
    )
    .await?;
    let mut headers = Vec::new();
    let mut bytes = None;
    for (is_body, data) in fetched.into_iter().flatten() {
        if is_body {
            bytes = Some(data);
        } else {
            headers = data;
        }
    }
    let bytes = bytes.ok_or_else(invalid_part)?;
    check_transfer_size(bytes.len() as u64, encoding)?;
    Ok((headers, bytes))
}

async fn transfer(
    headers: Vec<u8>,
    bytes: Vec<u8>,
    encoding: &'static str,
) -> ProviderResult<Transfer> {
    let (headers, bytes) = tokio::task::spawn_blocking(move || {
        let metadata = MessageParser::default().parse_headers(&headers);
        let encoding = metadata
            .as_ref()
            .and_then(MimeHeaders::content_transfer_encoding)
            .unwrap_or(encoding);
        let bytes = match decode_transfer(&bytes, encoding) {
            std::borrow::Cow::Owned(data) => data,
            std::borrow::Cow::Borrowed(_) => bytes,
        };
        (headers, bytes)
    })
    .await
    .map_err(|_| ProviderError::Other("IMAP decoding task interrupted".into()))?;
    check_size(bytes.len() as u64)?;
    Ok((headers, bytes))
}

fn fetch_part<'a, T: AsyncRead + AsyncWrite + Unpin + Debug + Send>(
    session: &'a mut Session<T>,
    uid: u32,
    part: Part,
    attachments: &'a mut Vec<ParsedAttachment>,
) -> ProviderFuture<'a, BodyPart> {
    Box::pin(async move {
        let (section_id, mime_type, filename, content_id, encoding, size, explicit) = match part {
            Part::Multipart {
                alternative,
                children,
            } => {
                let mut fetched = Vec::new();
                for child in children {
                    fetched.push(fetch_part(session, uid, child, attachments).await?);
                }
                return Ok(BodyPart::Multipart {
                    alternative,
                    children: fetched,
                });
            }
            Part::Leaf {
                section,
                mime_type,
                filename,
                content_id,
                encoding,
                size,
                explicit,
            } => (
                section, mime_type, filename, content_id, encoding, size, explicit,
            ),
        };
        let text = !explicit
            && filename.is_none()
            && matches!(mime_type.as_str(), "text/plain" | "text/html");
        let inline = content_id.is_some()
            && matches!(
                mime_type.as_str(),
                "image/png" | "image/jpeg" | "image/gif" | "image/webp"
            );
        if explicit || !text && !inline {
            attachments.push(ParsedAttachment {
                part_id: format!("imap:{}", section_string(&section_id)),
                content_id: content_id.clone(),
                mime_type: mime_type.clone(),
                filename: filename.unwrap_or_else(|| "attachment".into()),
                size: estimated_decoded_size(size, encoding),
            });
        }
        if !(text || inline) {
            return Ok(BodyPart::Empty);
        }
        let (headers, bytes) = section(session, uid, &section_id, size, encoding).await?;
        let (headers, bytes) = transfer(headers, bytes, encoding).await?;
        Ok(BodyPart::Content {
            mime_type,
            headers,
            content_id,
            bytes,
        })
    })
}

pub(super) async fn fetch<T: AsyncRead + AsyncWrite + Unpin + Debug + Send>(
    session: &mut Session<T>,
    uid: u32,
) -> ProviderResult<BodySource> {
    let size = message_size(session, uid).await?;
    let (headers, tree) = structure(session, uid).await?;
    let Some(tree) = tree else {
        return raw_with_size(session, uid, size).await.map(BodySource::Raw);
    };
    let mut attachments = Vec::new();
    let content = match fetch_part(session, uid, tree, &mut attachments).await {
        Err(ProviderError::Permanent(reason)) if reason == COMMAND_REJECTED => {
            return raw_with_size(session, uid, size).await.map(BodySource::Raw);
        }
        result => result?,
    };
    Ok(BodySource::Parts {
        headers,
        content,
        attachments,
    })
}

pub(super) async fn attachment<T: AsyncRead + AsyncWrite + Unpin + Debug + Send>(
    session: &mut Session<T>,
    uid: u32,
    id: &[u32],
) -> ProviderResult<Vec<u8>> {
    let (_, tree) = structure(session, uid).await?;
    let tree = tree.ok_or_else(invalid_part)?;
    let Some(Part::Leaf { size, encoding, .. }) = tree.find(id) else {
        return Err(invalid_part());
    };
    let (headers, bytes) = section(session, uid, id, *size, encoding).await?;
    Ok(transfer(headers, bytes, encoding).await?.1)
}
