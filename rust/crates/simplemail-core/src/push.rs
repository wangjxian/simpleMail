use crate::store::{Account, MailStore, StoreResult};
use sha2::{Digest, Sha256};

pub fn valid_key(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

// Length-prefixed fields plus a private, random 256-bit pairing namespace.
// Identifiers are not credentials. The provider authenticates clients separately.
fn opaque(namespace: &str, fields: &[&str]) -> String {
    let mut hash = Sha256::new();
    for field in fields {
        hash.update((field.len() as u64).to_be_bytes());
        hash.update(field.as_bytes());
    }
    hash.update(namespace);
    format!("{:x}", hash.finalize())
}

impl Account {
    pub fn push_key(&self, namespace: &str) -> Option<String> {
        if !valid_key(namespace)
            || self.sync_paused
            || self.email.trim().is_empty()
            || self.provider_id.is_empty()
            || !matches!(self.transport.as_str(), "gmail_api" | "imap_smtp")
        {
            return None;
        }
        Some(opaque(
            namespace,
            &[
                "account-v1",
                &self.email.trim().to_ascii_lowercase(),
                &self.transport,
                &self.provider_id,
                &self
                    .imap_host
                    .as_deref()
                    .unwrap_or_default()
                    .to_ascii_lowercase(),
                &self.imap_port.unwrap_or_default().to_string(),
                self.imap_tls.as_deref().unwrap_or_default(),
            ],
        ))
    }
}

impl MailStore {
    pub fn push_unread(&self, account: &str) -> StoreResult<i64> {
        Ok(self.read_db()?.query_row(
            "SELECT COUNT(DISTINCT m.id) FROM messages m
             JOIN message_folders mf ON m.id=mf.message_id JOIN folders f ON mf.folder_id=f.id
             WHERE m.account_id=?1 AND f.account_id=?1 AND f.role='inbox' AND m.is_read=0",
            [account],
            |row| row.get(0),
        )?)
    }

    // Resolve only provider identities in the current Inbox. Never fall back to a local
    // row number, a sender-controlled Message-ID alone, or another mailbox.
    pub fn push_message(
        &self,
        account: &Account,
        namespace: &str,
        id: Option<i64>,
        key: Option<&str>,
    ) -> StoreResult<Option<(i64, String)>> {
        let Some(owner) = account.push_key(namespace) else {
            return Ok(None);
        };
        if (id.is_none() && key.is_none()) || key.is_some_and(|k| !valid_key(k)) {
            return Ok(None);
        }
        let db = self.read_db()?;
        let sql = "SELECT m.id,m.gmail_id,f.remote_name,f.uid_validity,mf.uid,m.rfc_message_id
                   FROM messages m JOIN message_folders mf ON mf.message_id=m.id
                   JOIN folders f ON f.id=mf.folder_id
                   WHERE m.account_id=?1 AND f.account_id=?1 AND f.role='inbox' AND m.needs_relocate=0";
        let mut stmt = db.prepare_cached(&if id.is_some() {
            format!("{sql} AND m.id=?2")
        } else {
            sql.into()
        })?;
        let mut rows = if let Some(id) = id {
            stmt.query(rusqlite::params![account.id, id])?
        } else {
            stmt.query([&account.id])?
        };
        let mut found = None;
        while let Some(row) = rows.next()? {
            let local = row.get::<_, i64>(0)?;
            let remote = if account.transport == "gmail_api" {
                let Some(gmail) = row
                    .get::<_, Option<String>>(1)?
                    .filter(|v| !v.trim().is_empty())
                else {
                    continue;
                };
                opaque(namespace, &["gmail-v1", &owner, &gmail])
            } else {
                let Some((epoch, uid)) = row
                    .get::<_, Option<u32>>(3)?
                    .zip(row.get::<_, Option<u32>>(4)?)
                else {
                    continue;
                };
                if epoch == 0 || uid == 0 {
                    continue;
                }
                let folder = row.get::<_, String>(2)?;
                if !folder.eq_ignore_ascii_case("INBOX") {
                    continue;
                }
                let rfc = row.get::<_, Option<String>>(5)?.unwrap_or_default();
                opaque(
                    namespace,
                    &[
                        "imap-v1",
                        &owner,
                        &epoch.to_string(),
                        &uid.to_string(),
                        &rfc,
                    ],
                )
            };
            if key.is_some_and(|k| k != remote) {
                continue;
            }
            if found.is_some() {
                return Ok(None);
            }
            found = Some((local, remote));
        }
        Ok(found)
    }
}
