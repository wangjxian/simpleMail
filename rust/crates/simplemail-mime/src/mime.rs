use std::{borrow::Cow, collections::HashSet};

use encoding_rs::{BIG5, Encoding, GB18030, GBK, UTF_8};
use mail_parser::{
    GetHeader, HeaderName, Message, MessageParser, MessagePart, MimeHeaders, PartType,
    decoders::{
        base64::base64_decode, html::html_to_text, quoted_printable::quoted_printable_decode,
    },
    parsers::MessageStream,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    html::{PrivacyReport, escape, prepare, raster_image},
    translation::{TranslationBlock, segment},
};

#[derive(Debug, PartialEq, Eq)]
pub struct InlineResource {
    pub content_id: String,
    pub mime_type: String,
    pub bytes: Vec<u8>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct ParsedAttachment {
    pub part_id: String,
    pub content_id: Option<String>,
    pub filename: String,
    pub mime_type: String,
    pub size: usize,
}

pub enum BodySource {
    Raw(Vec<u8>),
    Parts {
        headers: Vec<u8>,
        content: BodyPart,
        attachments: Vec<ParsedAttachment>,
    },
}

pub enum BodyPart {
    Empty,
    Multipart {
        alternative: bool,
        children: Vec<BodyPart>,
    },
    Content {
        mime_type: String,
        headers: Vec<u8>,
        content_id: Option<String>,
        bytes: Vec<u8>,
    },
}

#[derive(Default)]
struct RenderedBody {
    html: String,
    plain: String,
    rich: bool,
    hint: Option<&'static Encoding>,
}

impl BodyPart {
    fn render(self, resources: &mut Vec<InlineResource>) -> RenderedBody {
        match self {
            Self::Empty => RenderedBody::default(),
            Self::Multipart {
                alternative,
                children,
            } => {
                let mut body = RenderedBody::default();
                for child in children.into_iter().map(|p| p.render(resources)) {
                    body.hint = body.hint.or(child.hint);
                    if alternative {
                        if !child.html.is_empty() && (child.rich || !body.rich) {
                            body.html = child.html;
                            body.rich = child.rich;
                        }
                        if !child.plain.is_empty() {
                            body.plain = child.plain;
                        }
                    } else {
                        body.rich |= child.rich;
                        body.html.push_str(&child.html);
                        if !body.plain.is_empty() && !child.plain.is_empty() {
                            body.plain.push_str("\n\n");
                        }
                        body.plain.push_str(&child.plain);
                    }
                }
                body
            }
            Self::Content {
                mime_type,
                headers,
                content_id,
                bytes,
            } => {
                if mime_type == "text/plain" || mime_type == "text/html" {
                    let message = MessageParser::default().parse_headers(&headers);
                    let label = message
                        .as_ref()
                        .and_then(|m| m.content_type())
                        .and_then(|ct| ct.attribute("charset"));
                    let (text, encoding) = decode_text(&bytes, label, None);
                    let hint = (encoding == GB18030 || encoding == BIG5).then_some(encoding);
                    return if mime_type == "text/html" {
                        RenderedBody {
                            html: text,
                            rich: true,
                            hint,
                            ..RenderedBody::default()
                        }
                    } else {
                        RenderedBody {
                            html: paragraphs(&text),
                            plain: text,
                            hint,
                            ..RenderedBody::default()
                        }
                    };
                }
                if let Some(content_id) = content_id.and_then(|id| normalize_cid(&id))
                    && raster_image(&mime_type, &bytes)
                {
                    resources.push(InlineResource {
                        content_id,
                        mime_type,
                        bytes,
                    });
                }
                RenderedBody::default()
            }
        }
    }
}

pub fn parse_body(source: BodySource) -> ParsedMessage {
    match source {
        BodySource::Raw(raw) => parse_and_sanitize(&raw),
        BodySource::Parts {
            headers,
            content,
            attachments,
        } => {
            let mut inline_resources = Vec::new();
            let body = content.render(&mut inline_resources);
            let envelope = MessageParser::default().parse_headers(&headers);
            let (subject, from_name, from_addr) = envelope
                .as_ref()
                .map(|message| envelope_fields(&headers, message.root_part(), body.hint))
                .unwrap_or_default();
            finish(ParsedMessage {
                subject,
                from_name,
                from_addr,
                reply_headers: envelope
                    .as_ref()
                    .map(ReplyHeaders::from_message)
                    .unwrap_or_default(),
                html: body.html,
                plain_text: body.plain,
                inline_resources,
                attachments,
                ..ParsedMessage::default()
            })
        }
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct ParsedMessage {
    pub subject: String,
    pub from_name: String,
    pub from_addr: String,
    pub reply_headers: ReplyHeaders,
    pub plain_text: String,
    pub snippet: String,
    pub html: String,
    pub prefers_light_paper: bool,
    pub blocks: Vec<TranslationBlock>,
    pub privacy: PrivacyReport,
    pub content_hash: String,
    pub inline_resources: Vec<InlineResource>,
    pub attachments: Vec<ParsedAttachment>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
pub struct ReplyHeaders {
    pub reply_to: Vec<(String, String)>,
    pub references: Vec<String>,
}

impl ReplyHeaders {
    fn from_message(message: &Message<'_>) -> Self {
        let reply_to = message
            .reply_to()
            .into_iter()
            .flat_map(|addresses| addresses.iter())
            .filter_map(|address| {
                Some((
                    address.address()?.into(),
                    address.name().unwrap_or_default().into(),
                ))
            })
            .collect();
        let references = if let Some(ids) = message.references().as_text_list() {
            ids.iter().map(ToString::to_string).collect()
        } else {
            message
                .references()
                .as_text()
                .or_else(|| message.in_reply_to().as_text())
                .map(str::to_owned)
                .into_iter()
                .collect()
        };
        Self {
            reply_to,
            references,
        }
    }
}

pub fn parse_and_sanitize(raw: &[u8]) -> ParsedMessage {
    let message = MessageParser::default().parse(raw);
    let mut subject = String::new();
    let mut from_name = String::new();
    let mut from_addr = String::new();
    let mut html = String::new();
    let plain_text;
    let mut inline_resources = Vec::new();
    let mut attachments = Vec::new();
    let mut cids = HashSet::new();

    if let Some(message) = message.as_ref() {
        let (html_parts, text_parts) = body_parts(message);
        let body_ids: HashSet<_> = html_parts.iter().chain(&text_parts).copied().collect();
        let hint = html_parts
            .iter()
            .chain(&text_parts)
            .filter_map(|&id| message.part(id))
            .map(|part| text_part(raw, part).1)
            .find(|&encoding| encoding == GB18030 || encoding == BIG5);
        (subject, from_name, from_addr) = envelope_fields(raw, message.root_part(), hint);
        for id in html_parts {
            let Some(part) = message.part(id) else {
                continue;
            };
            let (text, _) = text_part(raw, part);
            if is_html(part) {
                html.push_str(&text);
            } else {
                html.push_str(&paragraphs(&text));
            }
        }
        plain_text = text_parts
            .into_iter()
            .filter_map(|id| message.part(id))
            .filter(|part| !is_html(part))
            .map(|part| text_part(raw, part).0)
            .collect::<Vec<_>>()
            .join("\n\n");
        if html.is_empty() {
            html = paragraphs(&plain_text);
        }

        for (index, part) in message.parts.iter().enumerate() {
            let id = index as u32;
            if body_ids.contains(&id) || part.is_multipart() {
                continue;
            }
            let mime_type = mime_type(part);
            let content_id = part.content_id().and_then(normalize_cid);
            let explicit = part
                .content_disposition()
                .is_some_and(|d| d.is_attachment());
            if let Some(cid) = content_id
                .as_ref()
                .filter(|_| crate::html::raster_type(&mime_type))
            {
                let bytes = part_bytes(raw, part);
                if raster_image(&mime_type, &bytes) && cids.insert(cid.clone()) {
                    inline_resources.push(InlineResource {
                        content_id: cid.clone(),
                        mime_type: mime_type.clone(),
                        bytes: bytes.into_owned(),
                    });
                    if !explicit {
                        continue;
                    }
                }
            }
            attachments.push(ParsedAttachment {
                part_id: format!("part:{index}"),
                content_id,
                filename: filename(raw, part, hint),
                mime_type,
                size: decoded_size(raw, part),
            });
        }
    } else {
        plain_text = decode_text(raw, None, None).0;
        html = paragraphs(&plain_text);
    }

    finish(ParsedMessage {
        subject,
        from_name,
        from_addr,
        reply_headers: message
            .as_ref()
            .map(ReplyHeaders::from_message)
            .unwrap_or_default(),
        plain_text,
        html,
        inline_resources,
        attachments,
        ..ParsedMessage::default()
    })
}

fn envelope_fields(
    raw: &[u8],
    root: &MessagePart<'_>,
    hint: Option<&'static Encoding>,
) -> (String, String, String) {
    let subject = header(raw, root, HeaderName::Subject, hint)
        .as_text()
        .unwrap_or_default()
        .trim()
        .to_owned();
    let from = header(raw, root, HeaderName::From, hint);
    let address = from.as_address().and_then(|addresses| addresses.first());
    let name = address
        .and_then(|a| a.name.as_deref())
        .unwrap_or_default()
        .into();
    let addr = address
        .and_then(|a| a.address.as_deref())
        .unwrap_or_default()
        .into();
    (subject, name, addr)
}

fn finish(mut parsed: ParsedMessage) -> ParsedMessage {
    let (html, privacy, prefers_light_paper) = prepare(
        &parsed.html,
        parsed
            .inline_resources
            .iter()
            .map(|resource| resource.content_id.clone()),
    );
    if parsed.plain_text.trim().is_empty() {
        parsed.plain_text = html_to_text(&html);
    }
    let mut length = 0;
    for word in parsed.plain_text.split_whitespace() {
        if length > 0 {
            parsed.snippet.push(' ');
            length += 1;
        }
        for ch in word.chars().take(200 - length) {
            parsed.snippet.push(ch);
            length += 1;
        }
        if length >= 200 {
            break;
        }
    }
    let (html, blocks) = segment(&html);
    let mut digest = Sha256::new();
    digest.update(parsed.subject.as_bytes());
    digest.update([0]);
    digest.update(html.as_bytes());
    parsed.html = html;
    parsed.prefers_light_paper = prefers_light_paper;
    parsed.blocks = blocks;
    parsed.privacy = privacy;
    parsed.content_hash = format!("{:x}", digest.finalize());
    parsed
}

/// Raw MIME IDs are zero-based positions in mail-parser's top-level part list.
pub fn raw_part_index(part_id: &str) -> Option<u32> {
    let id = part_id.strip_prefix("part:")?;
    (!id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
        .then(|| id.parse().ok())
        .flatten()
}

pub fn attachment_bytes(raw: &[u8], part_id: &str) -> Option<Vec<u8>> {
    let index = raw_part_index(part_id)?;
    let message: Message<'_> = MessageParser::default().parse(raw)?;
    let part = message.part(index)?;
    let (html_parts, text_parts) = body_parts(&message);
    if part.is_multipart() || text_parts.contains(&index) || html_parts.contains(&index) {
        return None;
    }
    Some(part_bytes(raw, part).into_owned())
}

fn body_parts(message: &Message<'_>) -> (Vec<u32>, Vec<u32>) {
    let displayable = |id: &u32| {
        message.part(*id).is_some_and(|part| {
            part.is_text()
                && matches!(mime_type(part).as_str(), "text/plain" | "text/html")
                && part.attachment_name().is_none()
                && !part
                    .content_disposition()
                    .is_some_and(|d| d.is_attachment())
        })
    };
    let mut html: Vec<_> = message
        .html_body
        .iter()
        .copied()
        .filter(displayable)
        .collect();
    let mut plain: Vec<_> = message
        .text_body
        .iter()
        .copied()
        .filter(displayable)
        .collect();
    // Truncated multiparts can leave available text parts unclassified.
    if html.is_empty() && plain.is_empty() {
        for (index, part) in message.parts.iter().enumerate() {
            if part.is_multipart()
                || part.content_id().is_some()
                || part.attachment_name().is_some()
                || part
                    .content_disposition()
                    .is_some_and(|d| d.is_attachment())
            {
                continue;
            }
            match mime_type(part).as_str() {
                "text/html" if html.is_empty() => html.push(index as u32),
                "text/plain" if plain.is_empty() => plain.push(index as u32),
                _ => {}
            }
        }
    }
    (html, plain)
}

fn is_html(part: &MessagePart<'_>) -> bool {
    matches!(part.body, PartType::Html(_))
        || part
            .content_type()
            .is_some_and(|ct| ct.ctype() == "text" && ct.subtype() == Some("html"))
}

fn part_bytes<'a>(raw: &'a [u8], part: &'a MessagePart<'_>) -> Cow<'a, [u8]> {
    if (part.is_binary() || part.is_message()) && !part.is_encoding_problem {
        return Cow::Borrowed(part.contents());
    }
    let Some(bytes) = raw.get(part.offset_body as usize..part.offset_end as usize) else {
        return Cow::Borrowed(part.contents());
    };
    decode_transfer(bytes, part.content_transfer_encoding().unwrap_or_default())
}

pub fn decode_transfer<'a>(bytes: &'a [u8], encoding: &str) -> Cow<'a, [u8]> {
    let encoding = encoding.trim();
    let decoded = if encoding.eq_ignore_ascii_case("base64") {
        base64_decode(bytes)
    } else if encoding.eq_ignore_ascii_case("quoted-printable") {
        quoted_printable_decode(bytes)
    } else {
        return Cow::Borrowed(bytes);
    };
    decoded.map_or(Cow::Borrowed(bytes), Cow::Owned)
}

fn decoded_size(raw: &[u8], part: &MessagePart<'_>) -> usize {
    if (part.is_binary() || part.is_message()) && !part.is_encoding_problem {
        return part.len();
    }
    let Some(bytes) = raw.get(part.offset_body as usize..part.offset_end as usize) else {
        return part.len();
    };
    match part
        .content_transfer_encoding()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "base64" => {
            bytes
                .iter()
                .filter(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/'))
                .count()
                * 6
                / 8
        }
        "quoted-printable" => {
            let mut rest = bytes;
            let mut size = 0;
            while let Some((byte, tail)) = rest.split_first() {
                rest = tail;
                if *byte == b'=' {
                    if let Some(tail) = rest
                        .strip_prefix(b"\r\n")
                        .or_else(|| rest.strip_prefix(b"\n"))
                    {
                        rest = tail;
                        continue;
                    }
                    if rest
                        .first_chunk::<2>()
                        .is_some_and(|hex| hex.iter().all(u8::is_ascii_hexdigit))
                    {
                        rest = &rest[2..];
                    }
                }
                size += 1;
            }
            size
        }
        _ => bytes.len(),
    }
}

fn text_part(raw: &[u8], part: &MessagePart<'_>) -> (String, &'static Encoding) {
    decode_text(
        &part_bytes(raw, part),
        part.content_type()
            .and_then(|mime| mime.attribute("charset")),
        None,
    )
}

fn decode_text(
    bytes: &[u8],
    label: Option<&str>,
    hint: Option<&'static Encoding>,
) -> (String, &'static Encoding) {
    let label = label.unwrap_or_default().trim().to_ascii_lowercase();
    let declared = Encoding::for_label(label.as_bytes());
    let declared = declared.map(|encoding| if encoding == GBK { GB18030 } else { encoding });
    let unreliable = matches!(
        label.as_str(),
        "" | "iso-8859-1" | "latin1" | "us-ascii" | "ascii"
    );
    if let Some(encoding) = declared.filter(|_| !unreliable) {
        let (text, _, errors) = encoding.decode(bytes);
        if !errors {
            return (text.into_owned(), encoding);
        }
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        return (text.trim_start_matches('\u{feff}').into(), UTF_8);
    }
    let mut detector = chardetng::EncodingDetector::new();
    detector.feed(bytes, true);
    let guess = detector.guess(None, true);
    let detected = if guess == GBK { GB18030 } else { guess };
    let gb_four_byte = bytes.windows(4).any(|w| {
        (0x81..=0xfe).contains(&w[0])
            && w[1].is_ascii_digit()
            && (0x81..=0xfe).contains(&w[2])
            && w[3].is_ascii_digit()
    });
    for encoding in hint
        .into_iter()
        .chain(gb_four_byte.then_some(GB18030))
        .chain([detected])
    {
        let (text, _, errors) = encoding.decode(bytes);
        if !errors {
            return (text.into_owned(), encoding);
        }
    }
    let fallback = declared.unwrap_or(detected);
    (fallback.decode(bytes).0.into_owned(), fallback)
}

fn header<'a>(
    raw: &[u8],
    part: &'a MessagePart<'a>,
    name: HeaderName<'a>,
    hint: Option<&'static Encoding>,
) -> mail_parser::HeaderValue<'a> {
    let Some(field) = part.headers.header(name) else {
        return mail_parser::HeaderValue::Empty;
    };
    let bytes = raw.get(field.offset_start as usize..field.offset_end as usize);
    if let Some(bytes) = bytes.filter(|bytes| std::str::from_utf8(bytes).is_err()) {
        let decoded = decode_text(bytes, None, hint).0;
        let mut stream = MessageStream::new(decoded.as_bytes());
        return match field.name {
            HeaderName::From => stream.parse_address(),
            HeaderName::ContentType | HeaderName::ContentDisposition => stream.parse_content_type(),
            _ => stream.parse_unstructured(),
        }
        .into_owned();
    }
    field.value.clone()
}

fn filename(raw: &[u8], part: &MessagePart<'_>, hint: Option<&'static Encoding>) -> String {
    for (header_name, attribute) in [
        (HeaderName::ContentDisposition, "filename"),
        (HeaderName::ContentType, "name"),
    ] {
        let value = header(raw, part, header_name, hint);
        if let Some(name) = value
            .as_content_type()
            .and_then(|ct| ct.attribute(attribute))
        {
            return name.to_owned();
        }
    }
    "attachment".into()
}

fn mime_type(part: &MessagePart<'_>) -> String {
    match part
        .content_type()
        .and_then(|ct| Some((ct.ctype(), ct.subtype()?)))
    {
        Some((kind, subtype))
            if [kind, subtype].iter().all(|s| {
                !s.is_empty()
                    && s.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"!#$&^_.+-".contains(&b))
            }) =>
        {
            format!("{kind}/{subtype}").to_ascii_lowercase()
        }
        _ if part.is_text() => "text/plain".into(),
        _ => "application/octet-stream".into(),
    }
}

pub(crate) fn paragraphs(text: &str) -> String {
    let mut html = String::new();
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    for paragraph in text.split("\n\n").filter(|p| !p.trim().is_empty()) {
        html.push_str("<p>");
        html.push_str(&escape(paragraph).replace('\n', "<br>"));
        html.push_str("</p>");
    }
    html
}

pub fn normalize_cid(cid: &str) -> Option<String> {
    let cid = cid.trim();
    let cid = cid
        .strip_prefix('<')
        .and_then(|cid| cid.strip_suffix('>'))
        .unwrap_or(cid);
    let mut sides = cid.split('@');
    let dot_atom = |side: &str| {
        side.split('.').all(|atom| {
            !atom.is_empty()
                && atom
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*/=?^_`{|}~+-".contains(&b))
        })
    };
    (cid.len() <= 255
        && sides.next().is_some_and(dot_atom)
        && sides.next().is_none_or(dot_atom)
        && sides.next().is_none())
    .then(|| cid.to_owned())
}

/// Encode a CID as a URL host and a safe cache key.
pub fn cid_key(cid: &str) -> Option<String> {
    normalize_cid(cid).map(|cid| hash(cid.as_bytes()))
}

pub(crate) fn cid_url_id(cid: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(cid.len().min(765));
    if cid.len() > 765 {
        return None;
    }
    let mut remaining = cid.as_bytes().iter().copied();
    while let Some(byte) = remaining.next() {
        if byte == b'%' {
            let high = (remaining.next()? as char).to_digit(16)?;
            let low = (remaining.next()? as char).to_digit(16)?;
            bytes.push((high * 16 + low) as u8);
        } else {
            bytes.push(byte);
        }
    }
    normalize_cid(std::str::from_utf8(&bytes).ok()?)
}

fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// Limit to 240 UTF-8 bytes, reserving room for the extension.
pub fn sanitize_filename(filename: &str) -> String {
    let mut safe: String = filename
        .chars()
        .filter(|c| !c.is_control() && !is_format_character(*c) && !matches!(c, '/' | '\\' | ':'))
        .collect();
    while safe.contains("..") {
        safe = safe.replace("..", ".");
    }
    let safe = safe
        .trim_start_matches(|c: char| c.is_whitespace() || c == '.')
        .trim_end();
    let (stem, extension) = safe.rsplit_once('.').unwrap_or((safe, ""));
    let extension = &extension[..extension.floor_char_boundary(64)];
    let stem_limit = 240 - extension.len() - usize::from(!extension.is_empty());
    let stem = &stem[..stem.floor_char_boundary(stem_limit)];
    let stem = if stem.is_empty() { "attachment" } else { stem };
    if extension.is_empty() {
        stem.into()
    } else {
        format!("{stem}.{extension}")
    }
}

fn is_format_character(c: char) -> bool {
    matches!(c, '\u{ad}' | '\u{600}'..='\u{605}' | '\u{61c}' | '\u{6dd}' | '\u{70f}'
        | '\u{890}'..='\u{891}' | '\u{8e2}' | '\u{180e}' | '\u{200b}'..='\u{200f}'
        | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2064}' | '\u{2066}'..='\u{206f}'
        | '\u{feff}' | '\u{fff9}'..='\u{fffb}' | '\u{110bd}' | '\u{110cd}'
        | '\u{13430}'..='\u{1343f}' | '\u{1bca0}'..='\u{1bca3}'
        | '\u{1d173}'..='\u{1d17a}' | '\u{e0001}' | '\u{e0020}'..='\u{e007f}')
}
