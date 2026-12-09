use mail_parser::{Address, MessageParser};
use simplemail_core::provider::{MailAddress, MessageMetadata};

fn addresses(value: Option<&Address<'_>>) -> Vec<MailAddress> {
    value
        .into_iter()
        .flat_map(Address::iter)
        .map(|address| MailAddress {
            email: address.address().unwrap_or_default().into(),
            name: address.name().unwrap_or_default().into(),
        })
        .collect()
}

pub(crate) fn header_metadata(header: &[u8]) -> MessageMetadata {
    let Some(message) = MessageParser::default().parse_headers(header) else {
        return MessageMetadata::default();
    };
    let from = message.from().and_then(Address::first);
    let subject = message.subject().unwrap_or_default();
    let mut normalized = subject.trim();
    while let Some((prefix, tail)) = normalized.split_once(':') {
        if !matches!(prefix.to_ascii_lowercase().as_str(), "re" | "fw" | "fwd") {
            break;
        }
        normalized = tail.trim_start();
    }
    let references = message.references();
    let thread_key = references
        .as_text_list()
        .and_then(|list| list.first().map(|s| s.as_ref()))
        .or(references.as_text())
        .or(message.in_reply_to().as_text())
        .or(message.message_id());
    MessageMetadata {
        rfc_message_id: message.message_id().map(str::to_owned),
        thread_key: thread_key.map_or_else(|| normalized.to_lowercase(), str::to_owned),
        subject: subject.into(),
        from_addr: from.and_then(|a| a.address()).unwrap_or_default().into(),
        from_name: from.and_then(|a| a.name()).unwrap_or_default().into(),
        to: addresses(message.to()),
        cc: addresses(message.cc()),
        received_at: message.date().map_or(0, |date| date.to_timestamp()),
        is_bulk: message.headers().iter().any(|field| {
            if field.name().eq_ignore_ascii_case("List-Unsubscribe") {
                // The parser treats this as an address list. Triage only needs the raw field's presence.
                return header
                    .get(field.offset_start() as usize..field.offset_end() as usize)
                    .is_some_and(|value| value.iter().any(|b| !b.is_ascii_whitespace()));
            }
            let value = field.value().as_text().unwrap_or_default().trim();
            field.name().eq_ignore_ascii_case("Precedence")
                && (value.eq_ignore_ascii_case("bulk") || value.eq_ignore_ascii_case("list"))
        }),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_bulk_headers_without_treating_empty_unsubscribe_as_bulk() {
        for (header, expected) in [
            ("", false),
            ("List-Unsubscribe:   \r\n", false),
            ("List-Unsubscribe: <mailto:remove@example.test>\r\n", true),
            (
                "List-Unsubscribe: \r\nList-Unsubscribe: <https://example.test>\r\n",
                true,
            ),
            ("pReCeDeNcE: BuLk \r\n", true),
            ("Precedence: list\r\n", true),
            ("Precedence: normal\r\n", false),
        ] {
            let raw = format!("From: sender@example.test\r\n{header}\r\n");
            assert_eq!(
                header_metadata(raw.as_bytes()).is_bulk,
                expected,
                "{header:?}"
            );
        }
    }
}
