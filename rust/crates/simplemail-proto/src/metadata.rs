use mail_parser::{Address, HeaderValue, MessageParser};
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

fn first_id<'a>(header: &'a HeaderValue<'_>) -> Option<&'a str> {
    header
        .as_text_list()
        .and_then(|list| list.first().map(|id| id.as_ref()))
        .or(header.as_text())
}

pub(crate) fn header_metadata(header: &[u8]) -> MessageMetadata {
    let Some(message) = MessageParser::default().parse_headers(header) else {
        return MessageMetadata::default();
    };
    let from = message.from().and_then(Address::first);
    let subject = message.subject().unwrap_or_default();
    let mut normalized = subject.trim();
    while let Some((prefix, tail)) = normalized.split_once([':', '：']) {
        let prefix = prefix.trim().to_ascii_lowercase();
        let numbered_reply = prefix
            .strip_prefix("re[")
            .and_then(|n| n.strip_suffix(']'))
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()));
        if !numbered_reply
            && !matches!(
                prefix.as_str(),
                "re" | "fw"
                    | "fwd"
                    | "aw"
                    | "sv"
                    | "wg"
                    | "回复"
                    | "答复"
                    | "转发"
                    | "回覆"
                    | "轉寄"
                    | "答覆"
            )
        {
            break;
        }
        normalized = tail.trim_start();
    }
    let thread_key = first_id(message.references())
        .or_else(|| first_id(message.in_reply_to()))
        .or(message.message_id());
    MessageMetadata {
        rfc_message_id: message.message_id().map(str::to_owned),
        thread_parent: first_id(message.in_reply_to())
            .or_else(|| {
                message
                    .references()
                    .as_text_list()
                    .and_then(|ids| ids.last().map(|id| id.as_ref()))
            })
            .map(str::to_owned),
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
    fn thread_identity_prefers_the_reference_root_then_reply_and_localized_subject() {
        let key =
            |headers: &str| header_metadata(format!("{headers}\r\n\r\n").as_bytes()).thread_key;
        assert_eq!(
            key("Message-ID: <root@example.test>\r\nSubject: Project plan"),
            "root@example.test"
        );
        assert_eq!(
            key(
                "References: <root@example.test> <parent@example.test>\r\nIn-Reply-To: <parent@example.test>\r\nMessage-ID: <reply@example.test>"
            ),
            "root@example.test"
        );
        assert_eq!(
            key(
                "In-Reply-To: <root@example.test> <other@example.test>\r\nMessage-ID: <reply@example.test>"
            ),
            "root@example.test"
        );
        assert_eq!(
            key(
                "Subject: 回覆: 轉寄: 答覆：Sv：WG：Re[12]：回复: Aw: 转发：Fwd：Re：Fw：答复: 回复：Project Plan"
            ),
            "project plan"
        );
    }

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
