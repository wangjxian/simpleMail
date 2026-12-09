use super::*;
use crate::store::tests::{account, remote};

#[test]
fn focus_priority_updates_cached_mail_and_composes_keyset_filters() -> StoreResult<()> {
    let store = MailStore::open_in_memory()?;
    store.insert_account(&account("imap", "imap"))?;
    let inbox = store.upsert_folder("imap", &remote("INBOX", Some(FolderRole::Inbox)))?;
    let add = |uid, sender: &str, bulk| {
        store.upsert_imap_message(
            inbox,
            uid,
            &MessageMetadata {
                from_addr: sender.into(),
                is_bulk: bulk,
                is_starred: true,
                has_attachments: uid != 4,
                received_at: 10,
                ..Default::default()
            },
        )
    };
    let bulk = add(1, "Sales@Example.test", true)?;
    let subdomain = add(2, "sales@sub.example.test", true)?;
    let plain = add(3, "other@example.test", false)?;
    let focused = |id| store.message(id).unwrap().unwrap().is_focused;
    assert!(!focused(bulk));
    assert!(focused(plain));
    store.upsert_contact(&Contact {
        email: "Other@Example.TEST".into(),
        display_name: "Other sender".into(),
        ..Default::default()
    })?;
    assert_eq!(
        store.contact("other@example.test")?.unwrap().email,
        "other@example.test"
    );

    store.write(|db| record_sent_contact(db, "sales@example.test"))?;
    assert!(focused(bulk));
    store.set_domain_focus_override("@Example.TEST", Some(false))?;
    assert!(!focused(bulk));
    assert!(!focused(plain));
    store.set_sender_focus_override("sales@example.test", Some(true))?;
    assert!(focused(bulk));
    assert!(!focused(subdomain));
    let without_attachment = add(4, "sales@example.test", true)?;
    let newest = add(5, "sales@example.test", true)?;
    assert!(focused(without_attachment));
    assert!(focused(newest));
    let filter = MessageListFilters {
        focused: Some(true),
        unread_only: true,
        starred_only: true,
        has_attachments: true,
        sender_addr: Some("SALES@example.test"),
        grouped_threads: false,
    };
    let page = store.list_messages_page(None, Some(FolderRole::Inbox), filter, None, 1)?;
    assert_eq!(page.items[0].id, newest);
    let second = store.list_messages_page(Some(inbox), None, filter, page.next_cursor, 1)?;
    assert_eq!(second.items[0].id, bulk);
    assert!(!second.has_more);
    assert_eq!(
        store
            .list_messages_page(None, None, filter, None, 10)?
            .items
            .len(),
        2
    );

    store.set_sender_focus_override("sales@example.test", None)?;
    assert!(!focused(bulk));
    store.set_domain_focus_override("example.test", None)?;
    assert!(focused(bulk));
    assert!(focused(plain));
    store.set_sender_trusted("SALES@example.test", true)?;
    let contact = store.contact("sales@example.test")?.unwrap();
    assert!(contact.has_replied && contact.trust_remote_images);
    let other = store.list_messages_page(
        None,
        Some(FolderRole::Inbox),
        MessageListFilters {
            focused: Some(false),
            ..Default::default()
        },
        None,
        10,
    )?;
    assert_eq!(
        other.items.iter().map(|m| m.id).collect::<Vec<_>>(),
        [subdomain]
    );

    store.set_initial_sync_done_at("imap", Some(1))?;
    store.set_sender_blocked("sales@EXAMPLE.test", true)?;
    assert!(store.is_blocked("SALES@example.test")?);
    assert!(!store.claim_notification("imap", bulk, false)?);
    store.set_sender_blocked("Sales@example.test", false)?;
    assert!(store.claim_notification("imap", bulk, true)?);
    Ok(())
}
