use std::{collections::HashSet, fmt::Write, sync::LazyLock};

use jieba_rs::Jieba;
use rusqlite::{Connection, params};

use crate::store::{
    CachedMessage, MailStore, MessagePageCursor, MessagePageResult, MessageSummary,
    SEARCH_HIDDEN_ROLES, StoreResult, visible_message,
};

static JIEBA: LazyLock<Jieba> = LazyLock::new(Jieba::new);
const MAX_BODY_BYTES: usize = 64 * 1024;

fn is_han(c: char) -> bool {
    matches!(c, '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}' | '\u{f900}'..='\u{faff}'
        | '\u{20000}'..='\u{2fa1f}' | '\u{30000}'..='\u{323af}')
}

fn tokens(text: &str, indexing: bool) -> Vec<String> {
    let mut words = Vec::new();
    for run in text.split(|c| !is_han(c)).filter(|s| !s.is_empty()) {
        if indexing {
            words.extend(
                JIEBA
                    .cut_for_search(run, true)
                    .into_iter()
                    .map(str::to_owned),
            );
        }
        if indexing || run.chars().count() >= 3 {
            // Pairs match across Jieba word boundaries.
            let boundaries: Vec<_> = run
                .char_indices()
                .map(|(i, _)| i)
                .chain([run.len()])
                .collect();
            words.extend(boundaries.windows(3).map(|w| run[w[0]..w[2]].to_owned()));
        } else {
            words.push(run.to_owned());
        }
    }
    for run in text.split(|c: char| is_han(c) || !(c.is_alphanumeric() || ".+-_@".contains(c))) {
        let address = run.trim_matches('.');
        if address.is_ascii()
            && let Some((local, domain)) = address.split_once('@')
            && !local.is_empty()
            && !domain.is_empty()
            && !domain.contains('@')
            && (indexing || domain.contains('.'))
        {
            // unicode61 treats email punctuation as separators. Keep an exact address token too.
            let mut key = String::from("smemail");
            for byte in address.bytes() {
                write!(key, "{:02x}", byte.to_ascii_lowercase()).expect("writing to String");
            }
            words.push(key);
            if !indexing {
                continue;
            }
        }
        words.extend(
            run.split(|c: char| !c.is_alphanumeric())
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
        );
    }
    words
}

fn match_query(input: &str) -> String {
    let mut seen = HashSet::new();
    let terms = tokens(input, false);
    let prefix = terms
        .last()
        .filter(|term| {
            term.is_ascii() && !term.starts_with("smemail") && input.ends_with(term.as_str())
        })
        .map(|_| terms.len() - 1);
    terms
        .into_iter()
        .enumerate()
        .filter(|(i, term)| seen.insert((term.clone(), Some(*i) == prefix)))
        .map(|(i, term)| {
            format!(
                "\"{}\"{}",
                term.replace('"', "\"\""),
                if Some(i) == prefix { "*" } else { "" }
            )
        })
        .collect::<Vec<_>>()
        .join(" AND ")
}

pub(crate) fn body_tokens(plain_text: &str) -> String {
    let end = plain_text.floor_char_boundary(MAX_BODY_BYTES.min(plain_text.len()));
    tokens(&plain_text[..end], true).join(" ")
}

pub(crate) struct SearchText {
    subject: String,
    sender: String,
    snippet: String,
}

impl SearchText {
    pub(crate) fn new(subject: &str, from_name: &str, from_addr: &str, snippet: &str) -> Self {
        Self {
            subject: tokens(subject, true).join(" "),
            sender: tokens(&format!("{from_name} {from_addr}"), true).join(" "),
            snippet: tokens(snippet, true).join(" "),
        }
    }

    pub(crate) fn from_message(m: &CachedMessage) -> Self {
        Self::new(&m.subject, &m.from_name, &m.from_addr, &m.snippet)
    }

    pub(crate) fn write(
        &self,
        db: &Connection,
        id: i64,
        body_tokens: Option<&str>,
    ) -> StoreResult<()> {
        if let Some(body_tokens) = body_tokens {
            db.prepare_cached(
                "INSERT INTO message_search_bodies VALUES (?1,?2)
            ON CONFLICT(message_id) DO UPDATE SET tokens=excluded.tokens",
            )?
            .execute(params![id, body_tokens])?;
        }
        db.prepare_cached("DELETE FROM messages_fts WHERE rowid=?1")?
            .execute([id])?;
        db.prepare_cached("INSERT INTO messages_fts(rowid,subject,sender,body)
        VALUES (?1,?2,?3,COALESCE((SELECT NULLIF(tokens,'') FROM message_search_bodies WHERE message_id=?1),?4))")?
        .execute(params![id, self.subject, self.sender, self.snippet])?;
        Ok(())
    }
}

pub(crate) fn same_search_text(a: &CachedMessage, b: &CachedMessage) -> bool {
    a.subject == b.subject
        && a.from_name == b.from_name
        && a.from_addr == b.from_addr
        && a.snippet == b.snippet
}

impl MailStore {
    pub fn search_messages(
        &self,
        query: &str,
        account_id: Option<&str>,
        unread_only: bool,
        has_attachments: bool,
        limit: u32,
        cursor: Option<MessagePageCursor>,
    ) -> StoreResult<MessagePageResult> {
        let query = match_query(query);
        if limit == 0 || query.is_empty() {
            return Ok(MessagePageResult::default());
        }
        let db = self.read_db()?;
        let visible = visible_message("m", SEARCH_HIDDEN_ROLES);
        let mut statement = db.prepare_cached(&format!(
            "SELECT m.*,s.wake_at FROM messages_fts
             CROSS JOIN messages m ON m.id=messages_fts.rowid
             LEFT JOIN snoozes s ON s.message_id=m.id
             WHERE messages_fts MATCH ?1 AND (?2 IS NULL OR m.account_id=?2)
             AND (NOT ?3 OR NOT m.is_read) AND (NOT ?4 OR m.has_attachments)
             AND (?5 IS NULL OR (m.received_at,m.id)<(?5,?6))
             AND {visible}
             ORDER BY m.received_at DESC,m.id DESC LIMIT ?7",
        ))?;
        let items = statement
            .query_map(
                params![
                    query,
                    account_id,
                    unread_only,
                    has_attachments,
                    cursor.map(|c| c.received_at),
                    cursor.map(|c| c.id),
                    i64::from(limit) + 1
                ],
                |r| {
                    let message = CachedMessage::row(r)?;
                    let sort_at = message.received_at;
                    Ok((
                        MessageSummary::with_wake_at(message, None, r.get("wake_at")?),
                        sort_at,
                    ))
                },
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(MessagePageResult::from_rows(items, limit))
    }
}
