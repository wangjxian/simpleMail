// Installed only in the benchmark's temporary 8f1f4b7 source tree.
use super::*;
use std::{fs, sync::mpsc, thread, time::Instant};

fn fixture(run: impl FnOnce(MailStore, &Path) -> StoreResult<()>) -> StoreResult<()> {
    let dir =
        std::env::temp_dir().join(format!("simplemail-m25-baseline-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&dir)?;
    let path = dir.join("mail.db");
    let run = MailStore::open(&path).and_then(|store| run(store, &path));
    let cleanup = fs::remove_dir_all(dir);
    run?;
    Ok(cleanup?)
}

fn median<T>(mut call: impl FnMut() -> StoreResult<T>) -> StoreResult<(f64, T)> {
    call()?;
    let mut times = [Duration::ZERO; 7];
    let mut value = None;
    for time in &mut times {
        let start = Instant::now();
        value = Some(call()?);
        *time = start.elapsed();
    }
    times.sort_unstable();
    Ok((times[3].as_secs_f64() * 1_000.0, value.unwrap()))
}

fn report_counts(store: &MailStore, label: &str, inbox: i64, archive: i64) -> StoreResult<()> {
    let (ms, counts) = median(|| {
        let inbox = store.unified_counts(FolderRole::Inbox)?.unread;
        let drafts = store.editable_drafts(None)?.len();
        let outbox = store.visible_outbox(None)?.len();
        let archive = store.unified_counts(FolderRole::Archive)?.unread;
        let sent = store.unified_counts(FolderRole::Sent)?.unread;
        let trash = store.unified_counts(FolderRole::Trash)?.unread;
        let junk = store.unified_counts(FolderRole::Junk)?.unread;
        Ok((inbox, archive, drafts, outbox, sent, trash, junk))
    })?;
    assert_eq!((counts.0, counts.1), (inbox, archive));
    println!("Baseline 70k unified_counts ({label}): {ms:.3} ms");
    Ok(())
}

#[test]
fn baseline_seventy_thousand() -> StoreResult<()> {
    fixture(|store, _| {
        store.write(|db| {
            db.execute_batch(
                "INSERT INTO accounts(id,email,transport,provider_id,keychain_ref,updated_at) VALUES
                 ('gmail','gmail@example.test','gmail_api','test','unused',0),
                 ('imap','imap@example.test','imap','test','unused',0);
                 INSERT INTO folders(id,account_id,remote_name,display_name,role) VALUES
                 (1,'gmail','INBOX','INBOX','inbox'),(2,'imap','INBOX','INBOX','inbox'),
                 (3,'imap','Trash','Trash','trash'),(4,'imap','Junk','Junk','junk'),
                 (5,'imap','Old folder','Old folder',NULL);
                 WITH RECURSIVE ids(n) AS (VALUES (1) UNION ALL SELECT n+1 FROM ids WHERE n < 70000)
                 INSERT INTO messages(id,account_id,gmail_id,thread_key,received_at,is_read)
                 SELECT n,CASE WHEN n%7 < 5 THEN 'gmail' ELSE 'imap' END,
                        CASE WHEN n%7 < 5 THEN CAST(n AS TEXT) END, 'thread',
                        CASE WHEN n=70000 THEN 9223372036854775807 ELSE (n-1)/8 END, n%5 != 0 FROM ids;
                 INSERT INTO message_folders SELECT id,
                     CASE WHEN gmail_id IS NOT NULL THEN 1 WHEN id%14000=5 THEN 3 ELSE 2 END,
                     CASE WHEN gmail_id IS NULL THEN id END FROM messages;
                 INSERT INTO message_folders SELECT id,4,NULL FROM messages WHERE id IN (12,19);
                 INSERT INTO message_folders SELECT id,5,NULL FROM messages WHERE account_id='imap' AND id<=5250;",
            )?;
            Ok(())
        })?;
        let page =
            |label, folder, role, filter, page_number, offset, expected| -> StoreResult<()> {
                let (ms, items) =
                    median(|| store.filtered_messages(folder, role, filter, 32, offset))?;
                assert_eq!(items.len(), expected, "{label} {page_number}");
                println!("Baseline 70k {label} page {page_number}: {ms:.3} ms");
                Ok(())
            };
        for (label, folder, role) in [
            ("Gmail inbox", Some(1), None),
            ("IMAP inbox", Some(2), None),
            ("Unified inbox", None, Some(FolderRole::Inbox)),
        ] {
            page(label, folder, role, 0, 1, 0, 32)?;
            page(label, folder, role, 0, 500, 499 * 32, 32)?;
        }
        for (label, folder, role) in [
            ("Small trash", Some(3), None),
            ("Unified Trash", None, Some(FolderRole::Trash)),
        ] {
            page(label, folder, role, 0, 1, 0, 5)?;
            // One Trash row is newer than the Unified inbox page-500 cursor.
            page(label, folder, role, 0, 500, 1, 4)?;
        }
        page("Unified Junk", None, Some(FolderRole::Junk), 0, 1, 0, 2)?;
        page("1,500 older messages", Some(5), None, 0, 1, 0, 32)?;
        report_counts(&store, "ordinary", 13_995, 0)?;

        store.write(|db| {
            db.execute_batch("UPDATE messages SET is_read=id NOT IN (7,69993), is_starred=id=7")?;
            Ok(())
        })?;
        page("Gmail Unread", Some(1), None, 1, 1, 0, 2)?;
        page("Gmail Starred", Some(1), None, 2, 1, 0, 1)?;
        page("Gmail WithAttachments", Some(1), None, 3, 1, 0, 0)?;
        page(
            "Unified WithAttachments",
            None,
            Some(FolderRole::Inbox),
            3,
            1,
            0,
            0,
        )?;

        store.write(|db| {
            db.execute_batch(
                "UPDATE messages SET is_read=id>55000,is_starred=0;
                 INSERT INTO folders(id,account_id,remote_name,display_name,role) VALUES
                 (6,'imap','Archive','Archive','archive'),(7,'imap','Projects/Archive','Projects/Archive','archive'),
                 (8,'gmail','Archive','Archive','archive');
                 INSERT INTO message_folders SELECT id,6,NULL FROM messages WHERE id IN (5,6)
                     UNION ALL SELECT id,7,NULL FROM messages WHERE id IN (5,12)
                     UNION ALL SELECT id,8,NULL FROM messages WHERE gmail_id IS NOT NULL;",
            )?;
            Ok(())
        })?;
        report_counts(
            &store,
            "55k unread with duplicate IMAP Archive",
            54_996,
            39_289,
        )
    })
}

#[test]
fn baseline_read_waits_for_writer() -> StoreResult<()> {
    fixture(|store, _| {
        let store = &store;
        let latency = thread::scope(|scope| -> StoreResult<_> {
            let (ready, started) = mpsc::channel();
            let (done, response) = mpsc::channel();
            store
                .write(|_| {
                    let task = scope.spawn(move || -> StoreResult<()> {
                        let start = Instant::now();
                        ready.send(())?;
                        store.accounts()?;
                        done.send(start.elapsed())?;
                        Ok(())
                    });
                    started.recv_timeout(Duration::from_secs(1))?;
                    assert_eq!(
                        response.recv_timeout(Duration::from_millis(10)),
                        Err(mpsc::RecvTimeoutError::Timeout)
                    );
                    Ok(task)
                })?
                .join()
                .unwrap()?;
            Ok(response.recv_timeout(Duration::from_secs(1))?)
        })?;
        println!(
            "Baseline writer-held read blocked through 10 ms cutoff; elapsed {:.3} ms including writer release",
            latency.as_secs_f64() * 1000.0
        );
        Ok(())
    })
}

#[test]
fn baseline_clean_close() -> StoreResult<()> {
    fixture(|store, path| {
        store.write(|db| {
            db.execute_batch(
                "INSERT INTO accounts(id,email,transport,provider_id,keychain_ref,updated_at)
                 VALUES ('imap','imap@example.test','imap','test','unused',0);
                 WITH RECURSIVE ids(n) AS (VALUES (1) UNION ALL SELECT n+1 FROM ids WHERE n<2000)
                 INSERT INTO messages(id,account_id,thread_key,received_at,snippet)
                 SELECT n,'imap','thread',n,hex(zeroblob(4096)) FROM ids;",
            )?;
            Ok(())
        })?;
        let wal = path.with_file_name("mail.db-wal");
        let before = fs::metadata(&wal)?.len();
        assert!(before > 8 * 1024 * 1024);
        drop(store);
        let after = match fs::metadata(&wal) {
            Ok(metadata) => Some(metadata.len()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.into()),
        };
        assert_eq!(after.unwrap_or_default(), 0);
        println!("Baseline WAL clean close: {before} bytes before, {after:?} after");
        Ok(())
    })
}
