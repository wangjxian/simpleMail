-- 代理（本机设置，不参与同步）
CREATE TABLE proxies (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    kind TEXT NOT NULL,                 -- 'socks5'|'http'|'system'
    host TEXT,
    port INTEGER,
    username TEXT,
    keychain_ref TEXT                   -- 代理密码在钥匙串中的 key
);

CREATE TABLE accounts (
    id TEXT PRIMARY KEY,                -- UUID
    email TEXT NOT NULL UNIQUE,         -- 同一地址只能接入一次（直连与 OAuth 互斥）
    display_name TEXT NOT NULL DEFAULT '',
    sender_name TEXT NOT NULL DEFAULT '',
    provider_id TEXT NOT NULL,          -- 'qq'|'163'|'126'|'gmail'|'icloud'|...|'custom'
    transport TEXT NOT NULL,            -- 'imap'|'gmail_api'
    imap_host TEXT, imap_port INTEGER, imap_tls TEXT,   -- tls: 'implicit'|'starttls'
    smtp_host TEXT, smtp_port INTEGER, smtp_tls TEXT,
    oauth_client_id TEXT,               -- Gmail OAuth 账户授权时使用的 Client ID
    keychain_ref TEXT NOT NULL,         -- 授权码 / refresh token 在钥匙串中的 key
    proxy_id TEXT REFERENCES proxies(id) ON DELETE SET NULL,   -- 本机设置
    sent_autosave INTEGER,              -- NULL 未探测 | 1 服务器自动保存 | 0 需客户端 APPEND
    archive_mode TEXT NOT NULL DEFAULT 'auto',                 -- 'auto'|'folder'|'disabled'
    color_hex TEXT NOT NULL DEFAULT '',
    signature_html TEXT NOT NULL DEFAULT '',
    sort_order INTEGER NOT NULL DEFAULT 0,
    sync_paused INTEGER NOT NULL DEFAULT 0,
    gmail_history_id TEXT,
    initial_sync_done_at INTEGER,       -- 首次同步完成前不发新邮件通知
    updated_at INTEGER NOT NULL
);

-- IMAP 文件夹 / Gmail 标签
CREATE TABLE folders (
    id INTEGER PRIMARY KEY,
    account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    remote_name TEXT NOT NULL,          -- IMAP 文件夹全名 / Gmail label id
    display_name TEXT NOT NULL,
    role TEXT,                          -- 'inbox'|'drafts'|'sent'|'archive'|'trash'|'junk'|'starred'|'important'|'snoozed'|NULL
    uid_validity INTEGER,
    uid_next INTEGER,
    highest_modseq INTEGER,
    unread_count INTEGER NOT NULL DEFAULT 0,
    total_count INTEGER NOT NULL DEFAULT 0,
    is_favorite INTEGER NOT NULL DEFAULT 0,
    favorite_order INTEGER,
    UNIQUE (account_id, remote_name)
);

CREATE TABLE messages (
    id INTEGER PRIMARY KEY,
    account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    rfc_message_id TEXT,                -- RFC 5322 Message-ID，跨设备稳定定位用
    gmail_id TEXT,                      -- Gmail API message id
    thread_key TEXT NOT NULL,           -- Gmail threadId / IMAP 按 References + 主题归一化计算
    subject TEXT NOT NULL DEFAULT '',
    from_addr TEXT NOT NULL DEFAULT '',
    from_name TEXT NOT NULL DEFAULT '',
    to_json TEXT NOT NULL DEFAULT '[]',
    cc_json TEXT NOT NULL DEFAULT '[]',
    snippet TEXT NOT NULL DEFAULT '',
    received_at INTEGER NOT NULL,
    is_read INTEGER NOT NULL DEFAULT 0,
    is_starred INTEGER NOT NULL DEFAULT 0,
    has_attachments INTEGER NOT NULL DEFAULT 0,
    is_focused INTEGER NOT NULL DEFAULT 1,
    needs_relocate INTEGER NOT NULL DEFAULT 0,  -- 移动后拿不到新 UID，待按 Message-ID 找回
    body_path TEXT,                     -- 净化后正文的本地缓存文件，未下载为 NULL
    notified_at INTEGER,                -- 已发过通知（去重）
    UNIQUE (account_id, gmail_id)
);
CREATE INDEX idx_messages_thread ON messages(account_id, thread_key, received_at);
CREATE INDEX idx_messages_received ON messages(received_at DESC);
CREATE INDEX idx_messages_rfc_id ON messages(account_id, rfc_message_id);

-- 邮件所在位置：IMAP 一般一条；Gmail 每个标签一条
CREATE TABLE message_folders (
    message_id INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
    folder_id INTEGER NOT NULL REFERENCES folders(id) ON DELETE CASCADE,
    uid INTEGER,                        -- IMAP UID；Gmail 为 NULL
    PRIMARY KEY (message_id, folder_id)
);
CREATE UNIQUE INDEX idx_mf_uid ON message_folders(folder_id, uid) WHERE uid IS NOT NULL;

CREATE TABLE attachments (
    id INTEGER PRIMARY KEY,
    message_id INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
    part_id TEXT NOT NULL,              -- IMAP BODYSTRUCTURE 段号 / Gmail attachmentId
    content_id TEXT,                    -- 内联图片 cid
    filename TEXT NOT NULL,
    mime_type TEXT NOT NULL,
    size INTEGER NOT NULL,
    local_path TEXT,                    -- 下载后才有；LRU 淘汰时置空
    last_access_at INTEGER
);

-- 离线写回操作队列（见 2.2.1）
CREATE TABLE pending_ops (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    message_id INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,  -- 本地行 id
    op_type TEXT NOT NULL,              -- 'mark_read'|'mark_unread'|'star'|'unstar'|'move'|'archive'|'trash'|'snooze'|'unsnooze'
    payload_json TEXT NOT NULL DEFAULT '{}',   -- 如 move: {"to_folder_id": 12}
    state TEXT NOT NULL DEFAULT 'queued',      -- 'queued'|'running'|'failed'
    retry_count INTEGER NOT NULL DEFAULT 0,
    next_retry_at INTEGER,
    last_error TEXT,
    created_at INTEGER NOT NULL
);
CREATE INDEX idx_ops_message ON pending_ops(message_id, id);

CREATE TABLE drafts (
    id INTEGER PRIMARY KEY,
    account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    to_json TEXT NOT NULL DEFAULT '[]',
    cc_json TEXT NOT NULL DEFAULT '[]',
    bcc_json TEXT NOT NULL DEFAULT '[]',
    subject TEXT NOT NULL DEFAULT '',
    body_html TEXT NOT NULL DEFAULT '',
    importance TEXT NOT NULL DEFAULT 'normal',  -- 'normal'|'high'|'low'
    in_reply_to TEXT,
    references_hdr TEXT,
    attachments_json TEXT NOT NULL DEFAULT '[]',
    remote_ref TEXT,                    -- Gmail draft id / IMAP 草稿箱中的 UID
    remote_synced_at INTEGER,
    updated_at INTEGER NOT NULL
);

-- 发件箱（Recall 倒计时与发送失败重试）
CREATE TABLE outbox (
    id INTEGER PRIMARY KEY,
    account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    draft_id INTEGER REFERENCES drafts(id) ON DELETE SET NULL,
    mime_path TEXT NOT NULL,            -- 已构建好的 RFC 5322 原文
    rfc_message_id TEXT NOT NULL,
    send_after INTEGER NOT NULL,        -- 撤回窗口截止时间
    state TEXT NOT NULL DEFAULT 'waiting',  -- 'waiting'|'sending'|'failed'|'sent'
    last_error TEXT,
    created_at INTEGER NOT NULL
);

-- 推迟（见 2.2.5）
CREATE TABLE snoozes (
    message_id INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
    wake_at INTEGER NOT NULL,
    return_folder_id INTEGER REFERENCES folders(id) ON DELETE SET NULL
);
CREATE INDEX idx_snoozes_wake ON snoozes(wake_at);

-- 历史往来联系人：自动补全、重点分流、信任与屏蔽
CREATE TABLE contacts (
    email TEXT PRIMARY KEY,
    display_name TEXT NOT NULL DEFAULT '',
    has_replied INTEGER NOT NULL DEFAULT 0,
    focus_override INTEGER,             -- NULL 自动 | 1 强制重点 | 0 强制其他
    trust_remote_images INTEGER NOT NULL DEFAULT 0,
    is_blocked INTEGER NOT NULL DEFAULT 0,
    last_seen_at INTEGER NOT NULL
);

-- 译文缓存（见 2.2.4）
CREATE TABLE translation_cache (
    message_id INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
    content_hash TEXT NOT NULL,         -- 净化后正文 + 主题的哈希
    target_lang TEXT NOT NULL,
    engine_key TEXT NOT NULL,           -- 引擎 + 模型 + 提示词版本，如 'llm:<model>:p3'
    payload_json TEXT NOT NULL,         -- {"subject": "...", "blocks": {"0": "...", ...}}
    created_at INTEGER NOT NULL,
    PRIMARY KEY (message_id, content_hash, target_lang, engine_key)
);

-- 全文索引：写入前已用 jieba 分词并以空格连接；rowid = messages.id
CREATE VIRTUAL TABLE messages_fts USING fts5(
    subject, sender, body,
    content = '', contentless_delete = 1,
    tokenize = 'unicode61 remove_diacritics 2'
);

-- 其他本机设置（翻译引擎、通知、Bark、Recall 时长、Google Client ID 默认值等；密钥类只存钥匙串引用）
CREATE TABLE settings (
    key TEXT PRIMARY KEY,
    value_json TEXT NOT NULL
);
