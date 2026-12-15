use super::{tests::*, *};
use rusqlite::StatementStatus;
use std::{fs, path::PathBuf, sync::mpsc, thread, time::Instant};

pub(super) struct TestDb(PathBuf);

impl TestDb {
    pub(super) fn new() -> StoreResult<Self> {
        let dir = std::env::temp_dir().join(format!("simplemail-m25-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir)?;
        Ok(Self(dir))
    }

    pub(super) fn path(&self) -> PathBuf {
        self.0.join("mail.db")
    }
}

impl Drop for TestDb {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn v1_through_v4_migrate_indexes_and_preserve_cached_mail() -> StoreResult<()> {
    for version in [1, 2, 3, 4] {
        let file = TestDb::new()?;
        {
            let db = Connection::open(file.path())?;
            db.execute_batch(include_str!("schema.sql"))?;
            if version >= 2 {
                db.execute_batch(include_str!("schema_m23.sql"))?;
            }
            if version >= 3 {
                db.execute_batch(include_str!("schema_m25.sql"))?;
            }
            if version == 4 {
                db.execute_batch(include_str!("schema_m31.sql"))?;
            }
            db.pragma_update(None, "user_version", version)?;
            db.execute_batch(
                "INSERT INTO accounts(id,email,transport,provider_id,keychain_ref,updated_at)
                 VALUES ('legacy','old@example.test','imap','custom','test',0);
                 INSERT INTO folders(id,account_id,remote_name,display_name,role,unread_count,total_count)
                 VALUES (1,'legacy','INBOX','Inbox','inbox',7,8);
                 INSERT INTO messages(id,account_id,thread_key,subject,received_at)
                 VALUES (1,'legacy','thread','Saved message',100);
                 INSERT INTO message_folders VALUES (1,1,1);
                 INSERT INTO drafts(id,account_id,subject,body_html,updated_at)
                 VALUES (1,'legacy','Old draft','<p>Saved draft</p>',0);",
            )?;
            if version >= 2 {
                db.execute("UPDATE drafts SET edit_version=7 WHERE id=1", [])?;
            }
            if version >= 3 {
                db.execute(
                    "UPDATE folders SET unread_count=1,total_count=1 WHERE id=1",
                    [],
                )?;
            }
            if version == 3 {
                db.execute_batch(
                    r#"UPDATE messages SET from_addr='History@example.test',is_focused=0,
                         to_json='[{"email":"inbox-only@example.test"}]' WHERE id=1;
                     INSERT INTO messages(id,account_id,thread_key,received_at,from_addr)
                       VALUES (2,'legacy','snoozed',100,'Cc@example.test');
                     INSERT INTO snoozes VALUES (2,100,1);
                     INSERT INTO folders(id,account_id,remote_name,display_name,role,total_count)
                       VALUES (2,'legacy','Sent','Sent','sent',2);
                     INSERT INTO messages(id,account_id,thread_key,received_at,is_read,to_json,cc_json)
                       VALUES (3,'legacy','sent',120,1,'[{"email":"History@Example.test"}]',
                               '[{"email":"CC@example.test"}, "malformed address"]'),
                              (4,'legacy','old',90,1,'invalid JSON','[]');
                     INSERT INTO message_folders VALUES (3,2,1),(4,2,2);
                     INSERT INTO contacts(email,focus_override,last_seen_at) VALUES ('cc@example.test',0,110);"#,
                )?;
            }
        }
        let store = MailStore::open(file.path())?;
        let db = store.read_db()?;
        assert_eq!(
            db.pragma_query_value(None, "user_version", |r| r.get::<_, u32>(0))?,
            5
        );
        for name in [
            "idx_messages_thread",
            "idx_mf_folder_msg",
            "idx_messages_received_id",
            "idx_messages_unread_received_id",
            "idx_messages_starred_received_id",
            "idx_messages_att_received_id",
            "idx_folders_role",
        ] {
            assert!(
                one(
                    &db,
                    "SELECT 1 FROM sqlite_schema WHERE type='index' AND name=?1",
                    [name],
                    |r| r.get::<_, i64>(0)
                )?
                .is_some(),
                "{name} missing after v{version} upgrade"
            );
        }
        let edit_version: i64 =
            db.query_row("SELECT edit_version FROM drafts", [], |r| r.get(0))?;
        assert_eq!(edit_version, if version >= 2 { 7 } else { 0 });
        drop(db);
        assert_eq!(store.message(1)?.unwrap().subject, "Saved message");
        assert!(
            store
                .search_messages("saved message", None, false, false, 10, None)?
                .items
                .is_empty()
        );
        assert_eq!(store.draft(1)?.unwrap().body_html, "<p>Saved draft</p>");
        assert_eq!(store.folder(1)?.unwrap().total_count, 1);
        assert_eq!(store.unified_unread_counts()?.inbox, 1);
        if version == 3 {
            let contact = store.contact("history@example.test")?.unwrap();
            assert_eq!(contact.email, "history@example.test");
            assert_eq!(contact.last_seen_at, 120);
            assert!(contact.has_replied);
            assert!(store.contact("cc@example.test")?.unwrap().has_replied);
            assert!(store.contact("inbox-only@example.test")?.is_none());
            assert!(store.message(1)?.unwrap().is_focused);
            assert!(!store.message(2)?.unwrap().is_focused);
            assert_eq!(
                store.unified_counts(FolderRole::Snoozed)?,
                FolderCounts {
                    unread: 1,
                    total: 1
                }
            );
            store.set_flags(2, true, false)?;
            assert_eq!(
                store.unified_counts(FolderRole::Snoozed)?,
                FolderCounts {
                    unread: 0,
                    total: 1
                }
            );
            store.set_flags(2, false, false)?;
            store.delete_account("legacy")?;
            assert_eq!(
                store.unified_counts(FolderRole::Snoozed)?,
                FolderCounts::default()
            );
        }
    }
    Ok(())
}

#[test]
fn seventy_thousand_message_keyset_plans_and_latency() -> StoreResult<()> {
    let file = TestDb::new()?;
    let store = MailStore::open(file.path())?;
    store.insert_account(&account("gmail", "gmail_api"))?;
    store.insert_account(&account("imap", "imap"))?;
    let gmail = store.upsert_folder("gmail", &remote("INBOX", Some(FolderRole::Inbox)))?;
    let imap = store.upsert_folder("imap", &remote("INBOX", Some(FolderRole::Inbox)))?;
    let trash = store.upsert_folder("imap", &remote("Trash", Some(FolderRole::Trash)))?;
    let junk = store.upsert_folder("imap", &remote("Junk", Some(FolderRole::Junk)))?;
    let older = store.upsert_folder("imap", &remote("Old folder", None))?;
    store.write(|db| {
        db.execute_batch(
            "WITH RECURSIVE ids(n) AS (VALUES (1) UNION ALL SELECT n+1 FROM ids WHERE n < 70000)
             INSERT INTO messages(id,account_id,gmail_id,thread_key,received_at,is_read,is_focused)
             SELECT n, CASE WHEN n%7 < 5 THEN 'gmail' ELSE 'imap' END,
                    CASE WHEN n%7 < 5 THEN CAST(n AS TEXT) END, printf('thread-%d',(n-1)/3),
                    CASE WHEN n=70000 THEN 9223372036854775807 ELSE (n-1)/8 END, n%5 != 0, n%2
             FROM ids;",
        )?;
        db.execute(
            "INSERT INTO message_folders
             SELECT id, CASE WHEN gmail_id IS NOT NULL THEN ?1 WHEN id%14000=5 THEN ?3 ELSE ?2 END,
                    CASE WHEN gmail_id IS NULL THEN id END
             FROM messages",
            params![gmail, imap, trash],
        )?;
        db.execute(
            "INSERT INTO message_folders SELECT id,?1,NULL FROM messages WHERE id IN (12,19)",
            [junk],
        )?;
        db.execute(
            "INSERT INTO message_folders SELECT id,?1,NULL FROM messages
             WHERE account_id='imap' AND id<=5250",
            [older],
        )?;
        recount_account(db, "gmail")?;
        recount_account(db, "imap")?;
        Ok(())
    })?;

    let mut deep_cursor = None;
    for (label, folder, role, total) in [
        ("Gmail inbox", Some(gmail), None, 50_000),
        ("IMAP inbox", Some(imap), None, 19_995),
        ("Unified inbox", None, Some(FolderRole::Inbox), 69_995),
    ] {
        let expected_ids = {
            let db = store.read_db()?;
            rows(
                &db,
                "SELECT m.id FROM message_folders mf JOIN messages m ON m.id=mf.message_id
                 JOIN folders f ON f.id=mf.folder_id WHERE f.id=?1 OR f.role=?2
                 ORDER BY m.received_at DESC,m.id DESC",
                params![folder, role.map(FolderRole::as_str)],
                |row| row.get::<_, i64>(0),
            )?
        };
        assert_eq!(expected_ids.len(), total);
        let mut cursor = None;
        let mut read = 0;
        for page_no in 1.. {
            let page = if [1, 500].contains(&page_no) {
                measure_page(&store, label, folder, role, 0, cursor, page_no)?
            } else {
                store.list_messages_page(folder, role, 0, cursor, PAGE_SIZE)?
            };
            if label == "Unified inbox" && page_no == 500 {
                deep_cursor = cursor;
            }
            for message in &page.items {
                assert_eq!(message.id, expected_ids[read], "{label}, row {read}");
                read += 1;
            }
            assert_eq!(page.has_more, read < total, "{label}, page {page_no}");
            assert_eq!(page.next_cursor.is_some(), page.has_more);
            if !page.has_more {
                break;
            }
            cursor = page.next_cursor;
        }
        assert_eq!(read, total);
    }

    for (page_no, cursor) in [(1, None), (500, deep_cursor)] {
        let page = measure_page(
            &store,
            "Grouped unified inbox",
            None,
            Some(FolderRole::Inbox),
            MessageListFilters {
                grouped_threads: true,
                ..Default::default()
            },
            cursor,
            page_no,
        )?;
        assert_eq!(page.items.len(), PAGE_SIZE as usize);
        assert!(page.items.iter().any(|m| m.thread_count > 1));
    }

    // Use the unified inbox cursor to check the five-row scopes' deep ranges.
    for (label, folder, role) in [
        ("Small trash", Some(trash), None),
        ("Unified Trash", None, Some(FolderRole::Trash)),
    ] {
        for (page_no, cursor, expected) in [(1, None, 5), (500, deep_cursor, 4)] {
            let page = measure_page(&store, label, folder, role, 0, cursor, page_no)?;
            assert_eq!(page.items.len(), expected);
            assert!(!page.has_more);
        }
    }
    assert_eq!(
        measure_page(
            &store,
            "Unified Junk",
            None,
            Some(FolderRole::Junk),
            0,
            None,
            1
        )?
        .items
        .len(),
        2
    );
    assert!(
        measure_page(
            &store,
            "1,500 older messages",
            Some(older),
            None,
            0,
            None,
            1
        )?
        .has_more
    );
    measure_counts(
        &store,
        "ordinary",
        UnifiedUnreadCounts {
            inbox: 13_995,
            trash: 5,
            ..Default::default()
        },
    )?;

    store.write(|db| {
        db.execute_batch("UPDATE messages SET is_read=id NOT IN (7,69993), is_starred=id=7")?;
        recount_account(db, "gmail")?;
        recount_account(db, "imap")
    })?;
    for (label, scope, role, filter, expected) in [
        ("Gmail Unread", Some(gmail), None, 1, vec![69993, 7]),
        ("Gmail Starred", Some(gmail), None, 2, vec![7]),
        ("Gmail WithAttachments", Some(gmail), None, 3, vec![]),
        (
            "Unified WithAttachments",
            None,
            Some(FolderRole::Inbox),
            3,
            vec![],
        ),
    ] {
        let page = measure_page(&store, label, scope, role, filter, None, 1)?;
        assert_eq!(
            page.items.iter().map(|m| m.id).collect::<Vec<_>>(),
            expected
        );
        assert!(page.next_cursor.is_none());
    }

    let grouped_focus = |label| {
        measure_page(
            &store,
            label,
            None,
            Some(FolderRole::Inbox),
            MessageListFilters {
                focused: Some(true),
                grouped_threads: true,
                ..Default::default()
            },
            None,
            1,
        )
    };
    assert_eq!(grouped_focus("Grouped focused inbox")?.items[0].id, 69999);

    let archive = store.upsert_folder("imap", &remote("Archive", Some(FolderRole::Archive)))?;
    let nested_archive = store.upsert_folder(
        "imap",
        &remote("Projects/Archive", Some(FolderRole::Archive)),
    )?;
    let gmail_archive =
        store.upsert_folder("gmail", &remote("Archive", Some(FolderRole::Archive)))?;
    store.write(|db| {
        db.execute_batch("UPDATE messages SET is_read=id>55000, is_starred=0")?;
        db.execute(
            "INSERT INTO message_folders
             SELECT id,?1,NULL FROM messages WHERE id IN (5,6)
             UNION ALL SELECT id,?2,NULL FROM messages WHERE id IN (5,12)
             UNION ALL SELECT id,?3,NULL FROM messages WHERE gmail_id IS NOT NULL",
            params![archive, nested_archive, gmail_archive],
        )?;
        recount_account(db, "gmail")?;
        recount_account(db, "imap")
    })?;
    let counts = UnifiedUnreadCounts {
        inbox: 54_996,
        archive: 39_289,
        trash: 4,
        junk: 2,
        ..Default::default()
    };
    assert_eq!(
        store.unified_counts(FolderRole::Archive)?.unread,
        counts.archive
    );
    measure_counts(&store, "55k unread with duplicate IMAP Archive", counts)?;
    store.execute("UPDATE messages SET snooze_woke_at=20000 WHERE id=1", [])?;
    for (page_no, cursor) in [(1, None), (500, deep_cursor)] {
        let page = measure_page(
            &store,
            "Inbox with woken mail",
            None,
            Some(FolderRole::Inbox),
            0,
            cursor,
            page_no,
        )?;
        if page_no == 1 {
            assert_eq!(page.items[1].id, 1);
            assert_eq!(page.items[1].received_at, 0);
        }
    }
    store.execute(
        "UPDATE messages SET snooze_woke_at=20001-id WHERE id IN (1,2)",
        [],
    )?;
    let grouped = grouped_focus("Grouped focused inbox with woken mail")?;
    assert_eq!(grouped.items[0].id, 1);
    for (label, focused, woken_id) in [
        ("Focused inbox with woken mail", true, 1),
        ("Other inbox with woken mail", false, 2),
    ] {
        let filter = MessageListFilters {
            focused: Some(focused),
            ..Default::default()
        };
        for (page_no, cursor) in [(1, None), (500, deep_cursor)] {
            let page = measure_page(
                &store,
                label,
                None,
                Some(FolderRole::Inbox),
                filter,
                cursor,
                page_no,
            )?;
            assert!(
                page.items
                    .iter()
                    .all(|message| message.is_focused == focused)
            );
            if page_no == 1 {
                assert!(page.items.iter().any(|message| message.id == woken_id));
            }
        }
    }
    Ok(())
}

const PAGE_SIZE: u32 = 32;

fn median<T>(mut run: impl FnMut() -> StoreResult<T>) -> StoreResult<(Duration, T)> {
    let mut times = Vec::new();
    let mut result = run()?;
    for _ in 0..7 {
        let start = Instant::now();
        result = run()?;
        times.push(start.elapsed());
    }
    times.sort_unstable();
    Ok((times[times.len() / 2], result))
}

fn measure_page<'a>(
    store: &MailStore,
    label: &str,
    folder: Option<i64>,
    role: Option<FolderRole>,
    filter: impl Into<MessageListFilters<'a>> + Copy,
    cursor: Option<MessagePageCursor>,
    page_no: usize,
) -> StoreResult<MessagePageResult> {
    let (latency, page) =
        median(|| store.list_messages_page(folder, role, filter, cursor, PAGE_SIZE))?;
    let db = store.read_db()?;
    let (sql, args) = message_list_query(
        &db,
        folder,
        role,
        filter,
        cursor,
        i64::from(PAGE_SIZE) + 1,
        0,
    )?
    .unwrap();
    let plan = rows(
        &db,
        &format!("EXPLAIN QUERY PLAN {sql}"),
        params_from_iter(&args),
        |r| r.get::<_, String>(3),
    )?;
    let mut stmt = db.prepare(&sql)?;
    let mut result = stmt.query(params_from_iter(args))?;
    while result.next()?.is_some() {}
    drop(result);
    let steps = stmt.get_status(StatementStatus::VmStep);
    eprintln!(
        "70k {label} page {page_no}: {:.3} ms, {steps} VM steps | {}",
        latency.as_secs_f64() * 1000.0,
        plan.join(" | ")
    );
    let (index, step_budget) = match label {
        "Gmail inbox" | "IMAP inbox" | "Unified inbox" => ("idx_messages_received_id", 4_000),
        "Inbox with woken mail" => ("idx_messages_received_id", 4_000),
        "Grouped unified inbox" => ("idx_messages_received_id", 18_000),
        "Grouped focused inbox" | "Grouped focused inbox with woken mail" => {
            ("idx_messages_focus_received_id", 18_000)
        }
        "Focused inbox with woken mail" | "Other inbox with woken mail" => {
            ("idx_messages_focus_received_id", 4_000)
        }
        "Small trash" | "Unified Trash" | "Unified Junk" => ("idx_mf_folder_msg", 1_000),
        "1,500 older messages" => ("idx_mf_folder_msg", 65_000),
        "Gmail Unread" => ("idx_messages_unread_received_id", 1_000),
        "Gmail Starred" => ("idx_messages_starred_received_id", 1_000),
        "Gmail WithAttachments" | "Unified WithAttachments" => {
            ("idx_messages_att_received_id", 1_000)
        }
        _ => panic!("no query work budget for {label}"),
    };
    assert!(latency < Duration::from_millis(5), "{label} page {page_no}");
    assert!(
        steps <= step_budget,
        "{label} page {page_no}: {steps} VM steps"
    );
    assert!(plan.iter().any(|step| step.contains(index)), "{plan:?}");
    if matches!(
        index,
        "idx_messages_received_id" | "idx_messages_focus_received_id"
    ) {
        assert!(
            !plan.iter().any(|step| step.contains("TEMP B-TREE")),
            "{plan:?}"
        );
        if cursor.is_some() {
            assert!(
                plan.iter()
                    .any(|step| step.starts_with("SEARCH m") && step.contains("received_at<")),
                "{plan:?}"
            );
        }
    }
    if label.ends_with("with woken mail") {
        assert!(
            plan.iter()
                .any(|step| step.contains("idx_messages_inbox_sort")),
            "{plan:?}"
        );
    }
    Ok(page)
}

fn measure_counts(
    store: &MailStore,
    label: &str,
    expected: UnifiedUnreadCounts,
) -> StoreResult<()> {
    let (latency, counts) = median(|| read_counts(store))?;
    eprintln!(
        "70k unified_counts ({label}): {:.3} ms",
        latency.as_secs_f64() * 1000.0
    );
    assert!(latency < Duration::from_millis(3), "{label}");
    assert_eq!(counts, (expected, 0, 0));
    Ok(())
}

fn read_counts(store: &MailStore) -> StoreResult<(UnifiedUnreadCounts, i64, i64)> {
    Ok((
        store.unified_unread_counts()?,
        store.editable_draft_count()?,
        store.active_outbox_count()?,
    ))
}

#[test]
fn clean_close_checkpoints_a_large_wal() -> StoreResult<()> {
    let file = TestDb::new()?;
    let store = MailStore::open(file.path())?;
    store.insert_account(&account("imap", "imap"))?;
    assert_eq!(store.accounts()?.len(), 1);
    assert_eq!(store.accounts()?.len(), 1);
    store.write(|db| {
        db.execute_batch(
            "WITH RECURSIVE ids(n) AS (VALUES (1) UNION ALL SELECT n+1 FROM ids WHERE n<2000)
             INSERT INTO messages(id,account_id,thread_key,received_at,snippet)
             SELECT n,'imap','thread',n,hex(zeroblob(4096)) FROM ids;",
        )?;
        Ok(())
    })?;
    let wal = file.0.join("mail.db-wal");
    let before = fs::metadata(&wal)?.len();
    assert!(before > 8 * 1024 * 1024);
    drop(store);
    let after = match fs::metadata(&wal) {
        Ok(metadata) => Some(metadata.len()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    eprintln!(
        "WAL clean drop after heavy writes: {before} bytes before, {after:?} after (None means removed)"
    );
    assert_eq!(after.unwrap_or_default(), 0);
    let reopened = MailStore::open(file.path())?;
    assert_eq!(reopened.message(2000)?.unwrap().snippet.len(), 8192);
    Ok(())
}

#[test]
fn busy_reader_does_not_delay_a_read_when_the_other_is_idle() -> StoreResult<()> {
    let file = TestDb::new()?;
    let store = MailStore::open(file.path())?;
    let ReadConnections::Pool { conns, next } = &*store.readers else {
        panic!("file store needs a read pool");
    };
    next.store(0, Ordering::Relaxed);
    thread::scope(|scope| {
        let busy_reader = lock_db(&conns[0])?;
        let (done, response) = mpsc::channel();
        let store = &store;
        scope.spawn(move || {
            let _ = done.send(store.accounts());
        });
        let result = response.recv_timeout(Duration::from_secs(1));
        drop(busy_reader);
        assert!(result??.is_empty());
        Ok(())
    })
}

#[test]
fn wal_readers_stay_responsive_during_two_thousand_writes() -> StoreResult<()> {
    let file = TestDb::new()?;
    let store = MailStore::open(file.path())?;
    store.insert_account(&account("imap", "imap"))?;
    let inbox = store.upsert_folder("imap", &remote("INBOX", Some(FolderRole::Inbox)))?;
    let seed = store.upsert_imap_message(inbox, 1, &MessageMetadata::default())?;

    let ReadConnections::Pool { conns, .. } = &*store.readers else {
        panic!("file store needs a read pool")
    };
    assert_eq!(conns.len(), 2);
    for reader in conns {
        let reader = lock_db(reader)?;
        for (name, value) in [
            ("query_only", 1),
            ("cache_size", -2000),
            ("temp_store", 2),
            ("mmap_size", 0),
            ("busy_timeout", 5000),
        ] {
            assert_eq!(
                reader.pragma_query_value(None, name, |r| r.get::<_, i64>(0))?,
                value
            );
        }
        let error = reader.execute("DELETE FROM messages", []).unwrap_err();
        assert!(
            matches!(error, rusqlite::Error::SqliteFailure(e, _) if e.code == rusqlite::ErrorCode::ReadOnly)
        );
    }
    {
        let writer = store.write_db()?;
        for (name, value) in [
            ("synchronous", 1),
            ("cache_size", -4000),
            ("temp_store", 2),
            ("mmap_size", 0),
            ("wal_autocheckpoint", 1000),
            ("journal_size_limit", 8_388_608),
        ] {
            assert_eq!(
                writer.pragma_query_value(None, name, |r| r.get::<_, i64>(0))?,
                value
            );
        }
    }

    let mut latencies = thread::scope(|scope| -> StoreResult<Vec<Duration>> {
        let mut readers = Vec::new();
        for _ in 0..2 {
            let store = store.clone();
            let (request, batches) = mpsc::channel::<i64>();
            let (done, response) = mpsc::channel();
            scope.spawn(move || {
                for committed in batches {
                    let result = (0..5)
                        .map(|_| {
                            let start = Instant::now();
                            let page = store.list_messages_page(Some(inbox), None, 0, None, 32)?;
                            let counts = read_counts(&store)?;
                            let message = store.message(seed)?;
                            let latency = start.elapsed();
                            assert_eq!(page.items.len() as i64, committed.min(32));
                            assert_eq!(counts.0.inbox, committed);
                            assert_eq!(message.unwrap().id, seed);
                            Ok(latency)
                        })
                        .collect::<StoreResult<Vec<_>>>();
                    if done.send(result).is_err() {
                        break;
                    }
                }
            });
            readers.push((request, response));
        }

        let mut latencies = Vec::new();
        for batch in 0..20 {
            store.write(|db| {
                let committed = 1 + batch * 100;
                let last = committed + 100;
                db.execute(
                    "WITH RECURSIVE ids(n) AS (VALUES (?1+1) UNION ALL SELECT n+1 FROM ids WHERE n < ?2)
                     INSERT INTO messages(id,account_id,thread_key,received_at)
                     SELECT n,'imap','thread',n FROM ids", params![committed, last],
                )?;
                db.execute(
                    "INSERT INTO message_folders SELECT id,?1,id FROM messages WHERE id>?2",
                    params![inbox, committed],
                )?;
                recount_folder(db, inbox)?;
                for (request, _) in &readers {
                    request.send(committed)?;
                }
                for (_, response) in &readers {
                    latencies.extend(response.recv_timeout(Duration::from_secs(1))??);
                }
                Ok(())
            })?;
        }
        Ok(latencies)
    })?;

    assert_eq!(latencies.len(), 200);
    latencies.sort_unstable();
    let percentile = |percentage| latencies[(latencies.len() * percentage / 100_usize) - 1_usize];
    eprintln!(
        "WAL 2,000 writes / 200 reads, zero SQLITE_BUSY: P50 {:.3} ms, P95 {:.3} ms, P99 {:.3} ms",
        percentile(50).as_secs_f64() * 1000.0,
        percentile(95).as_secs_f64() * 1000.0,
        percentile(99).as_secs_f64() * 1000.0,
    );
    assert!(percentile(99) < Duration::from_millis(10));
    assert_eq!(store.unified_unread_counts()?.inbox, 2001);
    store.shrink_memory()?;
    MailStore::open_in_memory()?.shrink_memory()?;
    Ok(())
}

#[test]
fn unread_counts_follow_gmail_memberships_and_deduplicate_duplicate_roles() -> StoreResult<()> {
    let store = MailStore::open_in_memory()?;
    store.insert_account(&account("gmail", "gmail_api"))?;
    let inbox = store.upsert_folder("gmail", &remote("INBOX", Some(FolderRole::Inbox)))?;
    store.upsert_folder("gmail", &remote("Label", Some(FolderRole::Archive)))?;
    let duplicate = store.upsert_folder("gmail", &remote("Other", None))?;
    let mut message = GmailMessage {
        id: "shared".into(),
        labels: ["INBOX", "Label", "Other", "UNREAD"]
            .map(str::to_owned)
            .into(),
        metadata: MessageMetadata::default(),
    };
    let id = store.upsert_gmail_message("gmail", &message)?;
    let check_counts = || -> StoreResult<()> {
        assert_eq!(
            store.unified_unread_counts()?.inbox,
            store.unified_counts(FolderRole::Inbox)?.unread
        );
        assert_eq!(
            store.unified_unread_counts()?.archive,
            store.unified_counts(FolderRole::Archive)?.unread
        );
        assert_eq!(store.unified_unread_counts()?.inbox, 1);
        assert_eq!(store.unread_message_ids_in_folder(inbox)?, [id]);
        assert_eq!(store.folder(duplicate)?.unwrap().unread_count, 1);
        Ok(())
    };
    check_counts()?;
    store.upsert_folder("gmail", &remote("Other", Some(FolderRole::Inbox)))?;
    check_counts()?;
    let page = store.list_messages_page(None, Some(FolderRole::Inbox), 0, None, 1)?;
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].id, id);
    assert!(!page.has_more);
    store.set_flags(id, true, false)?;
    assert_eq!(
        store.unified_unread_counts()?,
        UnifiedUnreadCounts::default()
    );
    message.labels.retain(|label| label != "INBOX");
    store.upsert_gmail_message("gmail", &message)?;
    assert_eq!(store.folder(inbox)?.unwrap().unread_count, 0);
    store.delete_folder(duplicate)?;
    assert_eq!(store.unified_unread_counts()?.inbox, 0);
    assert_eq!(store.unified_unread_counts()?.archive, 1);
    store.delete_message(id)?;
    assert_eq!(
        store.unified_unread_counts()?,
        UnifiedUnreadCounts::default()
    );
    Ok(())
}
