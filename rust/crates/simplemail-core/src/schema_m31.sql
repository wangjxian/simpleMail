ALTER TABLE messages ADD COLUMN is_bulk INTEGER NOT NULL DEFAULT 0;
ALTER TABLE messages ADD COLUMN snooze_woke_at INTEGER;
ALTER TABLE messages ADD COLUMN inbox_sort_at INTEGER GENERATED ALWAYS AS
    (max(received_at, coalesce(snooze_woke_at, received_at))) VIRTUAL;
CREATE INDEX idx_messages_sender ON messages(from_addr COLLATE NOCASE, received_at DESC, id DESC);
CREATE INDEX idx_messages_focus_received_id ON messages(is_focused, received_at DESC, id DESC);
CREATE INDEX idx_contacts_email_nocase ON contacts(email COLLATE NOCASE);
CREATE INDEX idx_messages_snooze_wake ON messages(snooze_woke_at) WHERE snooze_woke_at IS NOT NULL;
CREATE INDEX idx_messages_inbox_sort ON messages(inbox_sort_at DESC, id DESC)
    WHERE snooze_woke_at IS NOT NULL;

CREATE TABLE focus_domains (
    domain TEXT PRIMARY KEY COLLATE NOCASE,
    is_focused INTEGER NOT NULL
);

CREATE TABLE snooze_counts (
    id INTEGER PRIMARY KEY CHECK (id=1),
    unread INTEGER NOT NULL,
    total INTEGER NOT NULL
);
INSERT INTO snooze_counts
    SELECT 1, COUNT(*) FILTER (WHERE m.is_read=0), COUNT(*)
    FROM snoozes s JOIN messages m ON m.id=s.message_id;

CREATE TRIGGER snooze_count_insert AFTER INSERT ON snoozes BEGIN
    UPDATE snooze_counts SET total=total+1,
        unread=unread+(SELECT NOT is_read FROM messages WHERE id=new.message_id);
END;
CREATE TRIGGER snooze_count_delete AFTER DELETE ON snoozes BEGIN
    UPDATE snooze_counts SET total=total-1,
        unread=unread-(SELECT NOT is_read FROM messages WHERE id=old.message_id);
END;
CREATE TRIGGER snooze_count_read AFTER UPDATE OF is_read ON messages
    WHEN old.is_read<>new.is_read AND EXISTS (SELECT 1 FROM snoozes WHERE message_id=new.id)
BEGIN
    UPDATE snooze_counts SET unread=unread+old.is_read-new.is_read;
END;
-- Keep the parent visible to snooze_count_delete during a cascade.
CREATE TRIGGER snooze_count_message_delete BEFORE DELETE ON messages BEGIN
    DELETE FROM snoozes WHERE message_id=old.id;
END;

WITH sent AS (
    SELECT m.to_json,m.cc_json,m.received_at FROM messages m
    WHERE EXISTS (
        SELECT 1 FROM message_folders mf JOIN folders f ON f.id=mf.folder_id
        WHERE mf.message_id=m.id AND f.role='sent'
    )
), addresses AS (
    SELECT to_json AS recipients,received_at FROM sent
    UNION ALL
    SELECT cc_json,received_at FROM sent
), recipients AS (
    SELECT lower(trim(json_extract(CASE r.type WHEN 'object' THEN r.value END, '$.email'))) AS email,
           received_at
    FROM addresses, json_each(CASE WHEN json_valid(recipients) THEN recipients ELSE '[]' END) r
)
INSERT INTO contacts(email,has_replied,last_seen_at)
SELECT email,1,MAX(received_at) FROM recipients WHERE email<>'' GROUP BY email
ON CONFLICT(email) DO UPDATE SET has_replied=1,last_seen_at=MAX(last_seen_at,excluded.last_seen_at);
