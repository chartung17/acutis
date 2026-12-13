CREATE TABLE IF NOT EXISTS accounts (
    id              INTEGER PRIMARY KEY,
    email           TEXT NOT NULL UNIQUE,
    display_name    TEXT NOT NULL DEFAULT '',
    provider        TEXT NOT NULL DEFAULT 'imap',
    imap_host       TEXT NOT NULL DEFAULT '',
    imap_port       INTEGER NOT NULL DEFAULT 993,
    smtp_host       TEXT NOT NULL DEFAULT '',
    smtp_port       INTEGER NOT NULL DEFAULT 587,
    auth_type       TEXT NOT NULL DEFAULT 'password',
    is_enabled      INTEGER NOT NULL DEFAULT 1,
    created_at      INTEGER NOT NULL,
    updated_at      INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS folders (
    id              INTEGER PRIMARY KEY,
    account_id      INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    name            TEXT NOT NULL,
    imap_path       TEXT NOT NULL,
    role            TEXT NOT NULL DEFAULT 'custom',
    uid_validity    INTEGER,
    highest_modseq  INTEGER,
    last_uid        INTEGER NOT NULL DEFAULT 0,
    synced_at       INTEGER,
    UNIQUE(account_id, imap_path)
);

CREATE TABLE IF NOT EXISTS messages (
    id                INTEGER PRIMARY KEY,
    account_id        INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    folder_id         INTEGER NOT NULL REFERENCES folders(id) ON DELETE CASCADE,
    imap_uid          INTEGER,
    message_id_header TEXT,
    in_reply_to       TEXT,
    references_header TEXT,
    thread_id         TEXT NOT NULL,
    gmail_msg_id      TEXT,
    gmail_thr_id      TEXT,
    from_name         TEXT NOT NULL DEFAULT '',
    from_addr         TEXT NOT NULL,
    to_addrs          TEXT NOT NULL DEFAULT '',
    cc_addrs          TEXT NOT NULL DEFAULT '',
    subject           TEXT NOT NULL DEFAULT '',
    snippet           TEXT NOT NULL DEFAULT '',
    body_text         TEXT NOT NULL DEFAULT '',
    body_html         TEXT,
    date              INTEGER NOT NULL,
    size_bytes        INTEGER NOT NULL DEFAULT 0,
    is_read           INTEGER NOT NULL DEFAULT 0,
    is_starred        INTEGER NOT NULL DEFAULT 0,
    is_deleted        INTEGER NOT NULL DEFAULT 0,
    has_attachments   INTEGER NOT NULL DEFAULT 0,
    modseq            INTEGER,
    needs_index       INTEGER NOT NULL DEFAULT 1,
    created_at        INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS message_labels (
    message_id      INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
    label           TEXT NOT NULL,
    PRIMARY KEY (message_id, label)
);

CREATE TABLE IF NOT EXISTS attachments (
    id              INTEGER PRIMARY KEY,
    message_id      INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
    filename        TEXT NOT NULL,
    content_type    TEXT NOT NULL DEFAULT 'application/octet-stream',
    size_bytes      INTEGER NOT NULL DEFAULT 0,
    content_id      TEXT,
    is_inline       INTEGER NOT NULL DEFAULT 0,
    local_path      TEXT
);

CREATE TABLE IF NOT EXISTS drafts (
    id                  INTEGER PRIMARY KEY,
    account_id          INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    reply_to_message_id INTEGER REFERENCES messages(id) ON DELETE SET NULL,
    mode                TEXT NOT NULL DEFAULT 'new',
    to_addrs            TEXT NOT NULL DEFAULT '',
    cc_addrs            TEXT NOT NULL DEFAULT '',
    bcc_addrs           TEXT NOT NULL DEFAULT '',
    subject             TEXT NOT NULL DEFAULT '',
    body_html           TEXT NOT NULL DEFAULT '',
    body_text           TEXT NOT NULL DEFAULT '',
    attachments_json    TEXT NOT NULL DEFAULT '[]',
    imap_uid            INTEGER,
    updated_at          INTEGER NOT NULL
);

-- Disciplined indexes: default sort + sync/index internals ONLY.
-- Arbitrary single- and multi-column sorting runs on the fly without extra B-tree bloat.
CREATE INDEX IF NOT EXISTS idx_messages_folder_default
    ON messages(folder_id, is_read ASC, date DESC);

CREATE INDEX IF NOT EXISTS idx_messages_account_default
    ON messages(account_id, is_read ASC, date DESC);

CREATE INDEX IF NOT EXISTS idx_messages_needs_index
    ON messages(id) WHERE needs_index = 1;

CREATE INDEX IF NOT EXISTS idx_messages_thread
    ON messages(account_id, thread_id, date DESC);

CREATE INDEX IF NOT EXISTS idx_messages_uid
    ON messages(folder_id, imap_uid);

CREATE INDEX IF NOT EXISTS idx_messages_msgid_hdr
    ON messages(account_id, message_id_header);

CREATE INDEX IF NOT EXISTS idx_attachments_message
    ON attachments(message_id);
