use std::{collections::BTreeSet, sync::Arc, time::Duration};

use rusqlite::{Connection, params};
use tokio::sync::watch;

use crate::{
    provider::{EventSink, FolderRole, MailEvent, cancelled},
    queue::{Operation, enqueue_operation, inbox_target},
    store::{
        CachedMessage, MailStore, StoreResult, message_by_id, now, one, recount_account, rows,
    },
};

impl MailStore {
    pub fn snooze_message(&self, id: i64, wake_at: i64) -> StoreResult<()> {
        self.snooze_messages(&[id], wake_at).map(|_| ())
    }

    pub fn snooze_messages(&self, ids: &[i64], wake_at: i64) -> StoreResult<BTreeSet<String>> {
        if !(now() + 1..=253_402_300_799).contains(&wake_at) {
            return Err("wake time must be a future Unix timestamp in seconds".into());
        }
        let accounts = self.write(|db| {
            let mut accounts = BTreeSet::new();
            for &id in ids {
                let message = message_by_id(db, id)?.ok_or("unknown message")?;
                if db.execute(
                    "UPDATE snoozes SET wake_at=?2 WHERE message_id=?1",
                    params![id, wake_at],
                )? == 0
                {
                    let inbox = inbox_target(db, &message.account_id, None)?
                        .ok_or("Inbox is unavailable")?;
                    db.execute(
                        "INSERT INTO snoozes VALUES (?1,?2,?3)",
                        params![id, wake_at, inbox.id],
                    )?;
                    enqueue_operation(
                        db,
                        &message,
                        Operation::Snooze {
                            wake_at,
                            return_folder_id: inbox.id,
                        },
                        false,
                    )?;
                }
                accounts.insert(message.account_id);
            }
            for account in &accounts {
                recount_account(db, account)?;
            }
            Ok(accounts)
        })?;
        for account in &accounts {
            self.snooze_changed(account);
        }
        Ok(accounts)
    }

    pub fn unsnooze_message(&self, id: i64, mark_unread: bool) -> StoreResult<()> {
        self.unsnooze_messages(&[id], mark_unread).map(|_| ())
    }

    pub fn unsnooze_messages(
        &self,
        ids: &[i64],
        mark_unread: bool,
    ) -> StoreResult<BTreeSet<String>> {
        let accounts = self.write(|db| {
            let mut accounts = BTreeSet::new();
            for &id in ids {
                if let Some(message) = message_by_id(db, id)? {
                    wake_snooze(db, id, mark_unread, None)?;
                    accounts.insert(message.account_id);
                }
            }
            for account in &accounts {
                recount_account(db, account)?;
            }
            Ok(accounts)
        })?;
        for account in &accounts {
            self.snooze_changed(account);
        }
        Ok(accounts)
    }

    fn snooze_changed(&self, account: &str) {
        self.snooze_wakeup.notify_one();
        self.runtime(account).queue_wakeup.notify_one();
    }

    pub fn list_snoozed_messages(
        &self,
        limit: u32,
        offset: u32,
    ) -> StoreResult<Vec<CachedMessage>> {
        self.unified_messages(FolderRole::Snoozed, limit, offset)
    }
}

fn wake_snooze(
    db: &Connection,
    id: i64,
    mark_unread: bool,
    due: Option<i64>,
) -> StoreResult<Option<String>> {
    let snooze = one(
        db,
        "SELECT return_folder_id FROM snoozes WHERE message_id=?1 AND (?2 IS NULL OR wake_at<=?2)",
        params![id, due],
        |r| r.get::<_, Option<i64>>(0),
    )?;
    let Some(return_folder) = snooze else {
        return Ok(None);
    };
    let message = message_by_id(db, id)?.ok_or("unknown snoozed message")?;
    // Before remote folder creation the pending snooze detaches Inbox without adding a membership.
    let projected_snooze: bool = db.query_row(
        "SELECT NOT EXISTS (
             SELECT 1 FROM message_folders mf JOIN folders f ON f.id=mf.folder_id
             WHERE mf.message_id=?1 AND f.role IN ('trash','junk')
         ) AND (EXISTS (
             SELECT 1 FROM message_folders mf JOIN folders f ON f.id=mf.folder_id
             WHERE mf.message_id=?1 AND f.role='snoozed'
         ) OR (NOT EXISTS (
             SELECT 1 FROM message_folders mf JOIN folders f ON f.id=mf.folder_id
             WHERE mf.message_id=?1 AND (f.role='inbox' OR ?2 IS NULL)
         ) AND EXISTS (
             SELECT 1 FROM pending_ops p
             WHERE p.message_id=?1 AND p.op_type='snooze'
               AND json_extract(p.payload_json,'$.completion.refresh.warning') IS NULL
               AND NOT EXISTS (
                   SELECT 1 FROM pending_ops newer WHERE newer.message_id=?1 AND newer.id>p.id
                   AND newer.op_type IN ('move','trash','archive','unsnooze')
               )
         )))",
        params![id, message.gmail_id],
        |r| r.get(0),
    )?;
    if !projected_snooze {
        db.execute("DELETE FROM snoozes WHERE message_id=?1", [id])?;
        return Ok(None);
    }
    let Some(inbox) = inbox_target(db, &message.account_id, return_folder)? else {
        return if due.is_some() {
            Ok(None)
        } else {
            Err("Inbox is unavailable".into())
        };
    };
    db.execute("DELETE FROM snoozes WHERE message_id=?1", [id])?;
    enqueue_operation(
        db,
        &message,
        Operation::Unsnooze {
            return_folder_id: inbox.id,
        },
        mark_unread,
    )?;
    if let Some(woke_at) = due {
        db.execute(
            "UPDATE messages SET snooze_woke_at=?2,notified_at=NULL WHERE id=?1",
            params![id, woke_at],
        )?;
    }
    Ok(Some(message.account_id))
}

#[derive(Clone)]
pub struct SnoozeScheduler {
    store: Arc<MailStore>,
    events: Arc<dyn EventSink>,
}

impl SnoozeScheduler {
    pub fn new(store: Arc<MailStore>, events: Arc<dyn EventSink>) -> Self {
        Self { store, events }
    }

    pub fn process_due_once(&self) -> StoreResult<usize> {
        self.process_due_at(now())
    }

    fn process_due_at(&self, time: i64) -> StoreResult<usize> {
        let accounts: Vec<String> = {
            let db = self.store.read_db()?;
            rows(
                &db,
                "SELECT DISTINCT m.account_id FROM snoozes s JOIN messages m ON m.id=s.message_id WHERE s.wake_at<=?1",
                [time],
                |r| r.get(0),
            )?
        };
        let mut woken = 0;
        let mut first_error = None;
        for account_id in accounts {
            let wake = self.store.write(|db| {
                let due = rows(
                    db,
                    "SELECT s.message_id FROM snoozes s JOIN messages m ON m.id=s.message_id
                     WHERE s.wake_at<=?1 AND m.account_id=?2 ORDER BY s.wake_at,s.message_id",
                    params![time, account_id],
                    |r| r.get(0),
                )?;
                let mut ids = Vec::new();
                let mut changed = false;
                for id in due {
                    if wake_snooze(db, id, true, Some(time))?.is_some() {
                        ids.push(id);
                        changed = true;
                    } else {
                        changed |=
                            one(db, "SELECT 1 FROM snoozes WHERE message_id=?1", [id], |r| {
                                r.get::<_, i64>(0)
                            })?
                            .is_none();
                    }
                }
                if !ids.is_empty() {
                    recount_account(db, &account_id)?;
                }
                Ok((ids, changed))
            });
            let message_ids = match wake {
                Ok((_, false)) => continue,
                Ok((ids, true)) => ids,
                Err(error) => {
                    first_error.get_or_insert(error);
                    continue;
                }
            };
            if !message_ids.is_empty() {
                woken += message_ids.len();
                self.store.runtime(&account_id).queue_wakeup.notify_one();
                self.events.emit(MailEvent::NewMessages {
                    account_id: account_id.clone(),
                    message_ids,
                });
            }
            match self.store.folders(&account_id) {
                Ok(folders) => self.events.emit(MailEvent::MessagesUpdated {
                    account_id,
                    folder_ids: folders.into_iter().map(|f| f.id).collect(),
                }),
                Err(error) => {
                    first_error.get_or_insert(error);
                }
            }
        }
        first_error.map_or(Ok(woken), Err)
    }

    pub async fn run_until(&self, mut cancel: watch::Receiver<bool>) {
        while !*cancel.borrow() {
            let scheduler = self.clone();
            let pass = tokio::task::spawn_blocking(move || {
                let cutoff = now();
                if let Err(error) = scheduler.process_due_at(cutoff) {
                    eprintln!("Could not wake snoozed mail: {error}");
                }
                scheduler.next_poll(cutoff)
            });
            let seconds = pass.await.ok().and_then(Result::ok).unwrap_or(5);
            tokio::select! {
                _ = cancelled(&mut cancel) => break,
                _ = self.store.snooze_wakeup.notified() => {},
                _ = tokio::time::sleep(Duration::from_secs(seconds as u64)) => {},
            }
        }
    }

    fn next_poll(&self, cutoff: i64) -> StoreResult<u64> {
        let (stuck, next): (bool, Option<i64>) = self.store.read_db()?.query_row(
            "SELECT EXISTS(SELECT 1 FROM snoozes WHERE wake_at<=?1),
                    (SELECT MIN(wake_at) FROM snoozes WHERE wake_at>?1)",
            [cutoff],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let ceiling = if stuck { 30 } else { 5 };
        Ok(next.map_or(ceiling, |at| (at - now()).clamp(1, ceiling)) as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        provider::MessageMetadata,
        store::tests::{account, remote},
    };

    #[test]
    fn gmail_trash_and_junk_win_over_a_remaining_snoozed_label() -> StoreResult<()> {
        use crate::provider::{GmailMessage, SNOOZED_FOLDER};

        let store = Arc::new(MailStore::open_in_memory()?);
        store.insert_account(&account("gmail", "gmail_api"))?;
        store.upsert_folder("gmail", &remote("INBOX", Some(FolderRole::Inbox)))?;
        store.upsert_folder("gmail", &remote(SNOOZED_FOLDER, Some(FolderRole::Snoozed)))?;
        let (events, mut receiver) = tokio::sync::broadcast::channel(8);
        let scheduler = SnoozeScheduler::new(store.clone(), Arc::new(events));
        for (label, role) in [("TRASH", FolderRole::Trash), ("SPAM", FolderRole::Junk)] {
            store.upsert_folder("gmail", &remote(label, Some(role)))?;
            let id = store.upsert_gmail_message(
                "gmail",
                &GmailMessage {
                    id: label.to_owned(),
                    labels: vec![SNOOZED_FOLDER.to_owned(), label.to_owned()],
                    metadata: MessageMetadata::default(),
                },
            )?;
            store
                .write_db()?
                .execute("INSERT INTO snoozes VALUES (?1,1,NULL)", [id])?;
            assert_eq!(scheduler.process_due_at(1)?, 0);
            assert!(matches!(
                receiver.try_recv()?,
                MailEvent::MessagesUpdated { .. }
            ));
            assert!(store.list_snoozed_messages(10, 0)?.is_empty());
            assert!(store.pending_ops("gmail")?.is_empty());
            assert!(store.unified_messages(FolderRole::Inbox, 10, 0)?.is_empty());
            assert_eq!(store.unified_messages(role, 10, 0)?[0].id, id);
        }
        Ok(())
    }

    #[tokio::test]
    async fn newly_scheduled_wake_interrupts_the_idle_wait() -> StoreResult<()> {
        let store = Arc::new(MailStore::open_in_memory()?);
        store.insert_account(&account("imap", "imap"))?;
        let inbox = store.upsert_folder("imap", &remote("INBOX", Some(FolderRole::Inbox)))?;
        let id = store.upsert_imap_message(
            inbox,
            1,
            &MessageMetadata {
                is_read: true,
                ..Default::default()
            },
        )?;
        let (events, mut rx) = tokio::sync::broadcast::channel(8);
        let (cancel, stop) = watch::channel(false);
        let scheduler = SnoozeScheduler::new(store.clone(), Arc::new(events));
        let run = tokio::spawn(async move { scheduler.run_until(stop).await });
        tokio::task::yield_now().await;
        store.snooze_message(id, now() + 2)?;
        let event = tokio::time::timeout(Duration::from_secs(4), rx.recv()).await??;
        assert_eq!(
            event,
            MailEvent::NewMessages {
                account_id: "imap".into(),
                message_ids: vec![id]
            }
        );
        assert_eq!(store.unified_counts(FolderRole::Inbox)?.unread, 1);
        cancel.send(true)?;
        run.await?;
        Ok(())
    }

    #[test]
    fn missing_inbox_backs_off_without_delaying_other_due_mail() -> StoreResult<()> {
        let store = Arc::new(MailStore::open_in_memory()?);
        let time = now();
        let mut messages = Vec::new();
        for account_id in ["missing", "ready"] {
            store.insert_account(&account(account_id, "imap"))?;
            let inbox =
                store.upsert_folder(account_id, &remote("INBOX", Some(FolderRole::Inbox)))?;
            let id = store.upsert_imap_message(inbox, 1, &MessageMetadata::default())?;
            store.snooze_message(id, time + 60)?;
            messages.push(id);
            if account_id == "missing" {
                store.delete_folder(inbox)?;
            }
        }
        store
            .write_db()?
            .execute("UPDATE snoozes SET wake_at=?1", [time])?;
        let (events, mut rx) = tokio::sync::broadcast::channel(8);
        let scheduler = SnoozeScheduler::new(store.clone(), Arc::new(events));
        assert_eq!(scheduler.process_due_at(time)?, 1);
        assert_eq!(
            rx.try_recv()?,
            MailEvent::NewMessages {
                account_id: "ready".into(),
                message_ids: vec![messages[1]]
            }
        );
        assert_eq!(store.list_snoozed_messages(10, 0)?[0].id, messages[0]);
        assert_eq!(scheduler.next_poll(time)?, 30);
        store
            .write_db()?
            .execute("UPDATE snoozes SET wake_at=?1", [time + 2])?;
        assert!(scheduler.next_poll(time)? <= 2);
        Ok(())
    }
}
