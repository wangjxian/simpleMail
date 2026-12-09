use std::time::Instant;

use super::{m25_tests::TestDb, tests::*, *};

#[test]
fn chinese_substrings_and_incomplete_ascii_recall_the_expected_messages() -> StoreResult<()> {
    let store = MailStore::open_in_memory()?;
    store.insert_account(&account("work", "imap"))?;
    let inbox = store.upsert_folder("work", &remote("INBOX", Some(FolderRole::Inbox)))?;
    let invoice = store.upsert_imap_message(
        inbox,
        1,
        &MessageMetadata {
            subject: "电子发票报销单据请查收".into(),
            from_addr: "alice.smith@example.test".into(),
            ..Default::default()
        },
    )?;
    let annual = store.upsert_imap_message(
        inbox,
        2,
        &MessageMetadata {
            subject: "今年发票已经开具".into(),
            ..Default::default()
        },
    )?;
    let notice = store.upsert_imap_message(
        inbox,
        3,
        &MessageMetadata {
            subject: "中华人民共和国国务院 Contract renewal".into(),
            ..Default::default()
        },
    )?;
    for (query, expected) in [
        ("子发票", invoice),
        ("票报销", invoice),
        ("报销单", invoice),
        ("年发票", annual),
        ("人民共和国", notice),
        ("contrac", notice),
        ("alice.smith@example", invoice),
    ] {
        let matches = store.search_messages(query, None, false, false, 10, None)?;
        assert_eq!(
            matches.items.iter().map(|m| m.id).collect::<Vec<_>>(),
            [expected],
            "{query}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn opening_legacy_store_defers_search_and_backfill_resumes_after_reopen() -> StoreResult<()> {
    let file = TestDb::new()?;
    let path = file.path();
    {
        let db = Connection::open(&path)?;
        for schema in [
            include_str!("schema.sql"),
            include_str!("schema_m23.sql"),
            include_str!("schema_m25.sql"),
            include_str!("schema_m31.sql"),
        ] {
            db.execute_batch(schema)?;
        }
        db.pragma_update(None, "user_version", 4)?;
        db.execute_batch(
            "INSERT INTO accounts(id,email,transport,provider_id,keychain_ref,updated_at)
              VALUES ('legacy','old@example.test','imap','custom','test',0);
            WITH RECURSIVE keys(id) AS (VALUES(1) UNION ALL SELECT id+1 FROM keys WHERE id<205)
            INSERT INTO messages(id,account_id,thread_key,subject,received_at)
              SELECT id,'legacy',id,'旧版发票报销单',id FROM keys;",
        )?;
    }
    let cache = crate::cache::LocalCache::new(path.with_file_name("cache")).await?;
    let count = |store: &MailStore| {
        Ok::<_, Box<dyn std::error::Error + Send + Sync>>(
            store
                .search_messages("发票报销", None, false, false, 500, None)?
                .items
                .len(),
        )
    };
    {
        let store = MailStore::open(&path)?;
        assert_eq!(count(&store)?, 0);
        assert!(
            store
                .setting::<(i64, bool)>("search_backfill_progress")?
                .is_none()
        );
        assert!(store.message(205)?.is_some());
        assert!(!cache.backfill_search_batch(&store, || false)?);
        assert_eq!(count(&store)?, 100);
        assert_eq!(
            store.setting::<(i64, bool)>("search_backfill_progress")?,
            Some((100, false))
        );
        assert!(!cache.backfill_search_batch(&store, || true)?);
    }
    let store = MailStore::open(&path)?;
    assert_eq!(count(&store)?, 100);
    assert!(!cache.backfill_search_batch(&store, || false)?);
    assert_eq!(count(&store)?, 200);
    assert!(cache.backfill_search_batch(&store, || false)?);
    assert!(cache.backfill_search_batch(&store, || false)?);
    assert_eq!(count(&store)?, 205);
    assert_eq!(
        store.setting::<(i64, bool)>("search_backfill_progress")?,
        Some((205, true))
    );
    Ok(())
}

#[test]
fn searches_two_character_chinese_keywords_in_ten_thousand_messages() -> StoreResult<()> {
    let file = TestDb::new()?;
    let store = MailStore::open(file.path())?;
    store.insert_account(&account("work", "imap"))?;
    let inbox = store.upsert_folder("work", &remote("INBOX", Some(FolderRole::Inbox)))?;
    let departments = ["财务组", "产品团队", "华东运营", "供应链", "客户支持"];
    let topics = [
        "发布日程 release schedule",
        "合同审批 contract review",
        "项目进度 sprint update",
        "季度预算 budget forecast",
    ];
    let mut invoices = Vec::new();
    let mut meetings = Vec::new();
    store.write(|db| {
        for n in 1..=10_000 {
            let department = departments[n % departments.len()];
            let topic = topics[n % topics.len()];
            let mut subject = format!("{department} · {topic} #{n}");
            if n % 17 == 0 {
                subject = format!("{department}电子发票报销 · Expense request #{n}");
            }
            let snippet = if n % 23 == 0 {
                format!("请参加下周项目会议并确认 RSVP。Agenda for project #{n} is ready.")
            } else {
                format!("{department}已提交本周材料。Please review the updated checklist for request #{n}.")
            };
            let id = save_metadata(db, None, "work", None, &MessageMetadata {
                thread_key: format!("{n}@example.test"), subject,
                from_name: format!("{department} Ops"), from_addr: format!("desk{}@example.test", n % 19),
                snippet, received_at: n as i64, is_read: n % 3 == 0, has_attachments: n % 17 == 0,
                ..Default::default()
            })?;
            db.prepare_cached("INSERT INTO message_folders VALUES (?1,?2,?1)")?.execute(params![id,inbox])?;
            if n % 17 == 0 { invoices.push(id); }
            if n % 23 == 0 { meetings.push(id); }
        }
        Ok(())
    })?;
    for (keyword, expected) in [("发票", invoices), ("会议", meetings)] {
        let mut timings = Vec::new();
        for _ in 0..7 {
            let start = Instant::now();
            let page = store.search_messages(keyword, None, false, false, 10_000, None)?;
            timings.push(start.elapsed());
            assert!(
                page.items
                    .iter()
                    .map(|m| m.id)
                    .eq(expected.iter().rev().copied())
            );
            assert!(!page.has_more);
        }
        timings.sort_unstable();
        let median = timings[timings.len() / 2];
        eprintln!(
            "10,000 messages, {keyword}: {:.3} ms median, {:.3} ms max, {} matches",
            median.as_secs_f64() * 1000.0,
            timings.last().unwrap().as_secs_f64() * 1000.0,
            expected.len()
        );
        assert!(median < Duration::from_millis(30), "{keyword}: {median:?}");
    }
    Ok(())
}

#[test]
fn local_search_quotes_syntax_filters_and_cleans_up_cascades() -> StoreResult<()> {
    let store = MailStore::open_in_memory()?;
    for name in ["a", "b"] {
        store.insert_account(&account(name, "imap"))?;
    }
    let inbox_a = store.upsert_folder("a", &remote("INBOX", Some(FolderRole::Inbox)))?;
    let inbox_b = store.upsert_folder("b", &remote("INBOX", Some(FolderRole::Inbox)))?;
    let trash = store.upsert_folder("a", &remote("Trash", Some(FolderRole::Trash)))?;
    let metadata = MessageMetadata {
        subject: "电子发票报销 Review OR AND NOT NEAR".into(),
        from_addr: "a.b+finance@example.test".into(),
        received_at: 123,
        has_attachments: true,
        ..Default::default()
    };
    let older = store.upsert_imap_message(inbox_a, 1, &metadata)?;
    let newer = store.upsert_imap_message(inbox_a, 2, &metadata)?;
    let other = store.upsert_imap_message(inbox_b, 1, &metadata)?;
    let trashed = store.upsert_imap_message(trash, 1, &metadata)?;
    let input = r#""(发票review)*:-OR AND NOT NEAR" A.B+Finance@Example.Test"#;
    let first = store.search_messages(input, Some("a"), true, true, 1, None)?;
    assert_eq!(first.items[0].id, newer);
    assert!(first.has_more);
    let next = store.search_messages(input, Some("a"), true, true, 1, first.next_cursor)?;
    assert_eq!(next.items[0].id, older);
    assert!(!next.has_more);
    assert!(
        store
            .search_messages(r#""*:-().@"#, None, false, false, 10, None)?
            .items
            .is_empty()
    );
    assert!(
        store
            .search_messages("finance@example.test", None, false, false, 10, None)?
            .items
            .is_empty()
    );
    store.set_flags(older, true, false)?;
    assert_eq!(
        store
            .search_messages("发票", None, true, true, 10, None)?
            .items
            .iter()
            .map(|m| m.id)
            .collect::<Vec<_>>(),
        [other, newer]
    );
    store.delete_account("a")?;
    store.delete_message(other)?;
    let db = store.read_db()?;
    assert_eq!(
        db.query_row(
            "SELECT COUNT(*) FROM messages_fts WHERE rowid IN (?1,?2,?3,?4)",
            params![older, newer, other, trashed],
            |r| r.get::<_, usize>(0)
        )?,
        0
    );
    Ok(())
}

#[test]
fn thread_pages_represent_latest_scoped_messages_and_preserve_chronology() -> StoreResult<()> {
    let store = MailStore::open_in_memory()?;
    for name in ["a", "b"] {
        store.insert_account(&account(name, "imap"))?;
    }
    let inbox_a = store.upsert_folder("a", &remote("INBOX", Some(FolderRole::Inbox)))?;
    let inbox_b = store.upsert_folder("b", &remote("INBOX", Some(FolderRole::Inbox)))?;
    let sent = store.upsert_folder("a", &remote("Sent", Some(FolderRole::Sent)))?;
    let trash = store.upsert_folder("a", &remote("Trash", Some(FolderRole::Trash)))?;
    let junk = store.upsert_folder("a", &remote("Junk", Some(FolderRole::Junk)))?;
    let drafts = store.upsert_folder("a", &remote("Drafts", Some(FolderRole::Drafts)))?;
    let add = |folder, uid, received_at, is_read, rfc: &str| {
        store.upsert_imap_message(
            folder,
            uid,
            &MessageMetadata {
                thread_key: "root@example.test".into(),
                rfc_message_id: Some(rfc.into()),
                from_addr: "sender@example.test".into(),
                received_at,
                is_read,
                has_attachments: !is_read,
                is_starred: !is_read,
                ..Default::default()
            },
        )
    };
    let older = add(inbox_a, 1, 10, false, "root@example.test")?;
    let duplicate = add(sent, 1, 19, true, "latest@example.test")?;
    let latest = add(inbox_a, 2, 20, true, "latest@example.test")?;
    let sent = add(sent, 2, 25, true, "sent@example.test")?;
    let deleted = add(trash, 1, 30, false, "trash@example.test")?;
    let spam = add(junk, 1, 35, false, "junk@example.test")?;
    let other_account = add(inbox_b, 1, 15, true, "root@example.test")?;
    let _draft = add(drafts, 1, 40, true, "draft@example.test")?;
    let filter = MessageListFilters {
        grouped_threads: true,
        ..Default::default()
    };
    let page = store.list_messages_page(None, Some(FolderRole::Inbox), filter, None, 1)?;
    let head = &page.items[0];
    assert_eq!(head.id, latest);
    assert_eq!(
        head.thread_count as usize,
        store.thread_for_message(head.id)?.len()
    );
    assert!(head.thread_unread && head.thread_starred && head.thread_has_attachments);
    let page =
        store.list_messages_page(None, Some(FolderRole::Inbox), filter, page.next_cursor, 1)?;
    assert_eq!(page.items[0].id, other_account);
    assert!(!page.has_more);
    let unread = store.list_messages_page(
        Some(inbox_a),
        None,
        MessageListFilters {
            unread_only: true,
            ..filter
        },
        None,
        10,
    )?;
    assert_eq!(unread.items[0].id, older);
    assert_eq!(unread.items[0].thread_count, 4);
    let ids = |items: Vec<MessageSummary>| items.into_iter().map(|m| m.id).collect::<Vec<_>>();
    assert_eq!(
        ids(store.list_thread_messages("a", "root@example.test")?),
        [older, duplicate, sent, _draft]
    );
    assert_eq!(
        ids(store.thread_for_message(latest)?),
        [older, latest, sent, _draft]
    );
    assert_eq!(
        ids(store.thread_for_message(deleted)?),
        [older, duplicate, sent, deleted, spam, _draft]
    );
    let trash_page = store.list_messages_page(Some(trash), None, filter, None, 10)?;
    assert_eq!(
        trash_page.items[0].thread_count as usize,
        store.thread_for_message(deleted)?.len()
    );
    let all = store.list_messages_page(
        None,
        None,
        MessageListFilters {
            sender_addr: Some("sender@example.test"),
            ..Default::default()
        },
        None,
        10,
    )?;
    assert_eq!(
        ids(all.items),
        [sent, latest, duplicate, other_account, older]
    );
    Ok(())
}

#[test]
fn imap_replies_inherit_the_local_parent_thread() -> StoreResult<()> {
    let store = MailStore::open_in_memory()?;
    store.insert_account(&account("work", "imap"))?;
    let inbox = store.upsert_folder("work", &remote("INBOX", Some(FolderRole::Inbox)))?;
    let parent = store.upsert_imap_message(
        inbox,
        1,
        &MessageMetadata {
            rfc_message_id: Some("parent@example.test".into()),
            thread_key: "root@example.test".into(),
            ..Default::default()
        },
    )?;
    let child = store.upsert_imap_message(
        inbox,
        2,
        &MessageMetadata {
            rfc_message_id: Some("child@example.test".into()),
            thread_key: "parent@example.test".into(),
            thread_parent: Some("parent@example.test".into()),
            ..Default::default()
        },
    )?;
    assert_eq!(
        store.message(child)?.unwrap().thread_key,
        "root@example.test"
    );
    assert_eq!(
        store
            .thread_for_message(child)?
            .iter()
            .map(|m| m.id)
            .collect::<Vec<_>>(),
        [parent, child]
    );
    Ok(())
}

#[test]
fn recent_imap_window_keeps_older_search_hits_in_the_same_uid_epoch() -> StoreResult<()> {
    let store = MailStore::open_in_memory()?;
    store.insert_account(&account("work", "imap"))?;
    let inbox = store.upsert_folder("work", &remote("INBOX", Some(FolderRole::Inbox)))?;
    let cursor = ImapCursor {
        uid_validity: Some(4),
        ..Default::default()
    };
    store.update_imap_cursor(inbox, cursor)?;
    let older = store.upsert_imap_message(inbox, 5, &MessageMetadata::default())?;
    let missing = store.upsert_imap_message(inbox, 901, &MessageMetadata::default())?;
    store.apply_imap_delta(
        &store.folder(inbox)?.unwrap(),
        &ImapDelta {
            cursor,
            reset: true,
            recent_uids: Some(vec![900, 902]),
            ..Default::default()
        },
    )?;
    assert!(store.message(older)?.is_some());
    assert!(store.message(missing)?.is_none());
    Ok(())
}
