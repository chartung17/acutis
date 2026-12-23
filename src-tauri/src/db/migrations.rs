//! Versioned schema upgrades, tracked with `PRAGMA user_version`.
//!
//! `schema.sql` is the frozen Phase 1 baseline and always runs first. Every later change is an
//! entry in `MIGRATIONS`; released entries must never be edited, only appended to.

use rusqlite::{Connection, TransactionBehavior};

use crate::error::{AppError, AppResult};

const MIGRATIONS: &[&str] = &[
    // 1: live IMAP sync
    "
    ALTER TABLE accounts ADD COLUMN username TEXT NOT NULL DEFAULT '';
    ALTER TABLE accounts ADD COLUMN imap_security TEXT NOT NULL DEFAULT 'tls';
    ALTER TABLE accounts ADD COLUMN smtp_security TEXT NOT NULL DEFAULT 'starttls';
    ALTER TABLE accounts ADD COLUMN is_demo INTEGER NOT NULL DEFAULT 0;
    -- Phase 1 could only create seeded accounts, so every existing one is demo data.
    UPDATE accounts SET is_demo = 1;

    -- 0 = placeholder for a folder that does not exist on the server yet.
    ALTER TABLE folders ADD COLUMN exists_remote INTEGER NOT NULL DEFAULT 1;
    ALTER TABLE folders ADD COLUMN remote_exists_count INTEGER;

    -- `folder_id` is where the message is shown; `remote_folder_id` + `imap_uid` say where it
    -- lives on the server. Demo messages have no remote folder.
    ALTER TABLE messages ADD COLUMN remote_folder_id INTEGER REFERENCES folders(id) ON DELETE CASCADE;
    -- 1 = only the first part of a large message has been downloaded.
    ALTER TABLE messages ADD COLUMN is_partial INTEGER NOT NULL DEFAULT 0;
    CREATE UNIQUE INDEX idx_messages_remote_uid
        ON messages(remote_folder_id, imap_uid)
        WHERE remote_folder_id IS NOT NULL AND imap_uid IS NOT NULL;

    -- Finds replies that were downloaded before the message they answer.
    CREATE INDEX idx_messages_in_reply_to ON messages(account_id, in_reply_to)
        WHERE in_reply_to IS NOT NULL;

    ALTER TABLE attachments ADD COLUMN part_index INTEGER;

    -- Message ids are never reused, so an open tab can't end up pointing at a different message.
    CREATE TABLE message_id_seq (last_id INTEGER NOT NULL);
    INSERT INTO message_id_seq SELECT COALESCE(MAX(id), 0) FROM messages;

    -- Ids whose documents must still be purged from Tantivy.
    CREATE TABLE index_deletions (message_id INTEGER PRIMARY KEY);
    CREATE TRIGGER messages_queue_index_deletion AFTER DELETE ON messages
    BEGIN
        INSERT OR IGNORE INTO index_deletions(message_id) VALUES (OLD.id);
    END;
    ",
    // 2: sending mail and pushing local changes to the server
    "
    ALTER TABLE messages ADD COLUMN reply_to TEXT NOT NULL DEFAULT '';

    CREATE TABLE pending_changes (
        message_id   INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
        account_id   INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
        read_changed INTEGER NOT NULL DEFAULT 0,
        star_changed INTEGER NOT NULL DEFAULT 0,
        revision     INTEGER NOT NULL DEFAULT 0,
        attempts     INTEGER NOT NULL DEFAULT 0
    );

    -- Copies of sent messages still to be stored in the server's Sent folder.
    CREATE TABLE pending_appends (
        id                INTEGER PRIMARY KEY,
        account_id        INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
        message_id_header TEXT NOT NULL,
        raw               BLOB NOT NULL,
        attempts          INTEGER NOT NULL DEFAULT 0
    );

    -- Originals of messages moved by copying, on servers without MOVE. They are hidden here until
    -- they have been deleted.
    CREATE TABLE pending_expunges (
        folder_id  INTEGER NOT NULL REFERENCES folders(id) ON DELETE CASCADE,
        imap_uid   INTEGER NOT NULL,
        attempts   INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY (folder_id, imap_uid)
    ) WITHOUT ROWID;

    -- Finds the local copy of a message whose UID isn't known after a move.
    CREATE INDEX idx_messages_unassigned_uid ON messages(remote_folder_id, message_id_header)
        WHERE remote_folder_id IS NOT NULL AND imap_uid IS NULL;

    -- 1 = handed to the mail server without learning whether it was accepted.
    ALTER TABLE drafts ADD COLUMN send_attempted INTEGER NOT NULL DEFAULT 0;

    -- The message whose files must still be attached to this forward.
    ALTER TABLE drafts ADD COLUMN forward_files_from INTEGER;

    -- Ids are never reused, so removing a file twice can't remove another draft's file.
    CREATE TABLE draft_attachments (
        id           INTEGER PRIMARY KEY AUTOINCREMENT,
        draft_id     INTEGER NOT NULL REFERENCES drafts(id) ON DELETE CASCADE,
        filename     TEXT NOT NULL,
        content_type TEXT NOT NULL,
        size_bytes   INTEGER NOT NULL,
        data         BLOB NOT NULL
    );
    CREATE INDEX idx_draft_attachments_draft ON draft_attachments(draft_id);
    ",
    // 3: Gmail. Its folders are labels on messages that are stored once, in All Mail.
    "
    -- The Gmail label whose messages this folder shows besides those with this `folder_id`.
    ALTER TABLE folders ADD COLUMN label TEXT;
    -- 0 = a view of messages that are downloaded from another folder.
    ALTER TABLE folders ADD COLUMN is_synced INTEGER NOT NULL DEFAULT 1;
    CREATE INDEX idx_message_labels_label ON message_labels(label, message_id);
    ",
    // 4: app settings, where a missing row means the default, and notifications
    "
    CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL) WITHOUT ROWID;

    -- The oldest new message that couldn't be downloaded yet, so that it's still announced later.
    ALTER TABLE folders ADD COLUMN unannounced_uid INTEGER;
    ",
    // 5: draft syncing. `drafts.imap_uid` is the draft's copy in `remote_folder_id`.
    "
    ALTER TABLE drafts ADD COLUMN remote_folder_id INTEGER REFERENCES folders(id) ON DELETE SET NULL;
    -- Counts changes to the content. The server has the revision in `synced_revision`, if any.
    ALTER TABLE drafts ADD COLUMN revision INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE drafts ADD COLUMN synced_revision INTEGER;
    ALTER TABLE drafts ADD COLUMN changed_at INTEGER NOT NULL DEFAULT 0;
    -- Message-ID and revision of an upload that hasn't been confirmed.
    ALTER TABLE drafts ADD COLUMN upload_message_id TEXT;
    ALTER TABLE drafts ADD COLUMN upload_revision INTEGER;
    ALTER TABLE drafts ADD COLUMN upload_attempts INTEGER NOT NULL DEFAULT 0;
    -- Message-ID of the copy that is `imap_uid`, to find it again if it moves to another folder.
    ALTER TABLE drafts ADD COLUMN copy_message_id TEXT;
    ALTER TABLE pending_expunges ADD COLUMN message_id_header TEXT;
    -- What a downloaded draft replies to, in case that message isn't on this computer.
    ALTER TABLE drafts ADD COLUMN in_reply_to TEXT;
    ALTER TABLE drafts ADD COLUMN references_header TEXT NOT NULL DEFAULT '';
    -- 1 = written in another app with formatting that the composer can't show.
    ALTER TABLE drafts ADD COLUMN loses_formatting INTEGER NOT NULL DEFAULT 0;
    UPDATE drafts SET imap_uid = NULL;

    CREATE TRIGGER drafts_changed
    AFTER UPDATE OF to_addrs, cc_addrs, bcc_addrs, subject, body_text ON drafts
    WHEN (old.to_addrs, old.cc_addrs, old.bcc_addrs, old.subject, old.body_text)
        IS NOT (new.to_addrs, new.cc_addrs, new.bcc_addrs, new.subject, new.body_text)
    BEGIN
        UPDATE drafts SET revision = revision + 1, changed_at = unixepoch(), upload_attempts = 0,
                          loses_formatting = 0
        WHERE id = new.id;
    END;
    CREATE TRIGGER draft_file_added AFTER INSERT ON draft_attachments BEGIN
        UPDATE drafts SET revision = revision + 1, changed_at = unixepoch(), upload_attempts = 0
        WHERE id = new.draft_id;
    END;
    CREATE TRIGGER draft_file_removed AFTER DELETE ON draft_attachments BEGIN
        UPDATE drafts SET revision = revision + 1, changed_at = unixepoch(), upload_attempts = 0
        WHERE id = old.draft_id;
    END;

    -- Message-IDs of unconfirmed uploads that are no longer wanted. If they turn up on the
    -- server, they are deleted there.
    CREATE TABLE discarded_uploads (
        account_id        INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
        message_id_header TEXT NOT NULL,
        PRIMARY KEY (account_id, message_id_header)
    ) WITHOUT ROWID;

    -- Drafts on the server that can't be edited here, such as ones with too many files.
    CREATE TABLE unusable_drafts (
        folder_id INTEGER NOT NULL REFERENCES folders(id) ON DELETE CASCADE,
        imap_uid  INTEGER NOT NULL,
        PRIMARY KEY (folder_id, imap_uid)
    ) WITHOUT ROWID;
    ",
];

pub fn run(conn: &mut Connection) -> AppResult<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let current: i64 = tx.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    let current = usize::try_from(current).unwrap_or(0);
    if current > MIGRATIONS.len() {
        return Err(AppError::InvalidInput(
            "This mail database was created by a newer version of Acutis Mail".to_string(),
        ));
    }
    for sql in &MIGRATIONS[current..] {
        tx.execute_batch(sql)?;
    }
    tx.pragma_update(None, "user_version", MIGRATIONS.len() as i64)?;
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upgrades_a_phase_1_database_and_is_idempotent() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(include_str!("schema.sql")).unwrap();
        conn.execute_batch(
            "INSERT INTO accounts (id, email, created_at, updated_at) VALUES (1, 'a@example.com', 0, 0);
             INSERT INTO folders (id, account_id, name, imap_path, role) VALUES (1, 1, 'Inbox', 'INBOX', 'inbox');
             INSERT INTO messages (id, account_id, folder_id, imap_uid, thread_id, from_addr, date, created_at)
             VALUES (41, 1, 1, 7, 't', 'b@example.com', 0, 0);",
        )
        .unwrap();

        run(&mut conn).unwrap();
        run(&mut conn).unwrap();

        let demo: i64 = conn
            .query_row("SELECT is_demo FROM accounts", [], |r| r.get(0))
            .unwrap();
        assert_eq!(demo, 1);
        let seq: i64 = conn
            .query_row("SELECT last_id FROM message_id_seq", [], |r| r.get(0))
            .unwrap();
        assert_eq!(seq, 41);
    }

    #[test]
    fn refuses_a_database_from_a_newer_version() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "user_version", 9999).unwrap();
        assert!(run(&mut conn).is_err());
    }
}
