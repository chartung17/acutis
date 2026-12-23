//! Local changes waiting to be sent to the mail server.
//!
//! A pending change records which parts of a message the user changed; the desired values are the
//! message's own columns. Repeated changes therefore merge, and pushing one twice is harmless.

use rusqlite::{params, Connection, TransactionBehavior};

use super::sync_store::{place_message, INBOX_LABEL};
use crate::error::{AppError, AppResult};

/// After this many refusals by the server, the local change is undone.
pub const MAX_ATTEMPTS: i64 = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Read,
    Star,
    /// Moved to another folder, or deleted for good.
    Location,
}

#[derive(Debug, Clone)]
pub struct PendingChange {
    pub message_id: i64,
    /// Detects changes the user makes while this one is being pushed.
    pub revision: i64,
    pub uid: u32,
    pub source_folder: i64,
    pub target_folder: i64,
    pub is_read: bool,
    pub is_starred: bool,
    pub is_deleted: bool,
    pub read_changed: bool,
    pub star_changed: bool,
    /// Archived in Gmail, where that only means taking the inbox label off.
    pub leaves_inbox: bool,
}

#[derive(Debug, Clone)]
pub struct FolderRef {
    pub id: i64,
    pub path: String,
    pub uid_validity: Option<u32>,
    pub exists_remote: bool,
}

#[derive(Debug)]
pub struct PendingAppend {
    pub id: i64,
    pub message_id_header: String,
    pub raw: Vec<u8>,
}

/// Queues a change. Call in the same transaction as the change itself. Does nothing for messages
/// that aren't on a server, such as sample mail.
pub fn enqueue(conn: &Connection, message_id: i64, change: Change) -> AppResult<()> {
    conn.prepare_cached(
        "INSERT INTO pending_changes (message_id, account_id, read_changed, star_changed)
         SELECT m.id, m.account_id, ?2, ?3
         FROM messages m JOIN accounts a ON a.id = m.account_id
         WHERE m.id = ?1 AND a.is_demo = 0 AND m.remote_folder_id IS NOT NULL
         ON CONFLICT(message_id) DO UPDATE SET
            read_changed = read_changed OR excluded.read_changed,
            star_changed = star_changed OR excluded.star_changed,
            revision = revision + 1,
            attempts = 0",
    )?
    .execute(params![
        message_id,
        change == Change::Read,
        change == Change::Star
    ])?;
    Ok(())
}

pub fn accounts_with_changes(conn: &Connection) -> AppResult<Vec<i64>> {
    let mut stmt = conn.prepare(
        "SELECT account_id FROM pending_changes UNION SELECT account_id FROM pending_appends
         UNION SELECT f.account_id FROM pending_expunges e JOIN folders f ON f.id = e.folder_id",
    )?;
    let ids = stmt
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    Ok(ids)
}

/// Changes that can be pushed, grouped by source folder. Messages whose UID is still unknown
/// after a move wait until the target folder has been synced. Changes the server has refused
/// before are only included on request. A message that other copies are about to be combined with
/// (see `merge_copies`) stays where it is until then.
pub fn load(
    conn: &Connection,
    account_id: i64,
    include_refused: bool,
) -> AppResult<Vec<PendingChange>> {
    let mut stmt = conn.prepare(
        "SELECT p.message_id, p.revision, m.imap_uid, m.remote_folder_id,
                -- A label view isn't a place messages can be moved to.
                CASE WHEN f.is_synced THEN m.folder_id ELSE m.remote_folder_id END,
                m.is_read, m.is_starred, m.is_deleted, p.read_changed, p.star_changed,
                m.folder_id = m.remote_folder_id AND f.role = 'archive' AND EXISTS
                    (SELECT 1 FROM message_labels ml WHERE ml.message_id = m.id AND ml.label = ?3)
         FROM pending_changes p
         JOIN messages m ON m.id = p.message_id
         JOIN folders f ON f.id = m.folder_id
         WHERE p.account_id = ?1 AND m.imap_uid IS NOT NULL AND m.remote_folder_id IS NOT NULL
           AND (?2 OR p.attempts = 0)
           AND NOT ((m.is_deleted OR (f.is_synced AND m.folder_id <> m.remote_folder_id))
                AND EXISTS (SELECT 1 FROM messages copy
                            JOIN pending_changes waiting ON waiting.message_id = copy.id
                            WHERE copy.remote_folder_id = m.remote_folder_id
                              AND copy.imap_uid IS NULL
                              AND copy.message_id_header = m.message_id_header
                              AND copy.from_addr = m.from_addr AND copy.subject = m.subject)
                AND EXISTS (SELECT 1 FROM folders v
                            WHERE v.account_id = m.account_id AND v.is_synced = 0))
         ORDER BY m.remote_folder_id, m.imap_uid",
    )?;
    let rows = stmt
        .query_map(params![account_id, include_refused, INBOX_LABEL], |r| {
            Ok(PendingChange {
                message_id: r.get(0)?,
                revision: r.get(1)?,
                uid: r.get(2)?,
                source_folder: r.get(3)?,
                target_folder: r.get(4)?,
                is_read: r.get(5)?,
                is_starred: r.get(6)?,
                is_deleted: r.get(7)?,
                read_changed: r.get(8)?,
                star_changed: r.get(9)?,
                leaves_inbox: r.get(10)?,
            })
        })?
        .collect::<Result<_, _>>()?;
    Ok(rows)
}

pub fn folder(conn: &Connection, folder_id: i64) -> AppResult<FolderRef> {
    Ok(conn.query_row(
        "SELECT id, imap_path, uid_validity, exists_remote FROM folders WHERE id = ?1",
        [folder_id],
        |r| {
            Ok(FolderRef {
                id: r.get(0)?,
                path: r.get(1)?,
                uid_validity: r.get(2)?,
                exists_remote: r.get(3)?,
            })
        },
    )?)
}

pub fn mark_folder_created(conn: &Connection, folder_id: i64) -> AppResult<()> {
    conn.execute(
        "UPDATE folders SET exists_remote = 1 WHERE id = ?1",
        [folder_id],
    )?;
    Ok(())
}

/// Marks changes as pushed, unless the user changed the message again in the meantime.
pub fn finish(conn: &mut Connection, changes: &[PendingChange]) -> AppResult<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    finish_in(&tx, changes)?;
    tx.commit()?;
    Ok(())
}

fn finish_in(conn: &Connection, changes: &[PendingChange]) -> AppResult<()> {
    let mut stmt = conn
        .prepare_cached("DELETE FROM pending_changes WHERE message_id = ?1 AND revision = ?2")?;
    for c in changes {
        let is_settled = stmt.execute(params![c.message_id, c.revision])? > 0;
        if c.leaves_inbox {
            conn.prepare_cached("DELETE FROM message_labels WHERE message_id = ?1 AND label = ?2")?
                .execute(params![c.message_id, INBOX_LABEL])?;
        }
        // Archived mail that was sent belongs in Sent, as if it had just been downloaded.
        if is_settled && !c.is_deleted && c.target_folder == c.source_folder {
            place_message(conn, c.message_id)?;
        }
    }
    Ok(())
}

/// Records where moved messages now live. `new_uids` pairs old UIDs with new ones; messages
/// missing from it are matched by Message-ID when the target folder is next synced. With
/// `was_copied`, the originals still have to be deleted; recording that separately means a failed
/// deletion doesn't copy the messages again.
pub fn finish_move(
    conn: &mut Connection,
    changes: &[PendingChange],
    target_folder: i64,
    uid_validity: Option<u32>,
    new_uids: &[(u32, u32)],
    was_copied: bool,
) -> AppResult<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if uid_validity.is_some() {
        tx.execute(
            "UPDATE folders SET uid_validity = COALESCE(uid_validity, ?2) WHERE id = ?1",
            params![target_folder, uid_validity],
        )?;
    }
    let known_validity: Option<u32> = tx.query_row(
        "SELECT uid_validity FROM folders WHERE id = ?1",
        [target_folder],
        |r| r.get(0),
    )?;
    let new_uids: std::collections::HashMap<u32, u32> =
        if uid_validity.is_some() && uid_validity == known_validity {
            new_uids.iter().copied().collect()
        } else {
            Default::default()
        };
    for c in changes {
        tx.prepare_cached(
            "UPDATE messages SET remote_folder_id = ?2, imap_uid = ?3 WHERE id = ?1",
        )?
        .execute(params![c.message_id, target_folder, new_uids.get(&c.uid)])?;
        if was_copied {
            tx.prepare_cached(
                "INSERT OR IGNORE INTO pending_expunges (folder_id, imap_uid) VALUES (?1, ?2)",
            )?
            .execute(params![c.source_folder, c.uid])?;
        }
    }
    finish_in(&tx, changes)?;
    tx.commit()?;
    Ok(())
}

/// Removes messages that were deleted from the server.
pub fn finish_delete(conn: &mut Connection, changes: &[PendingChange]) -> AppResult<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    for c in changes {
        tx.prepare_cached("DELETE FROM messages WHERE id = ?1")?
            .execute([c.message_id])?;
    }
    tx.commit()?;
    Ok(())
}

/// Counts a refusal. Changes refused too often are undone, so the app shows what the server has.
/// Returns how many were undone.
pub fn refuse(conn: &mut Connection, changes: &[PendingChange]) -> AppResult<usize> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut undone = 0;
    for c in changes {
        tx.prepare_cached(
            "UPDATE pending_changes SET attempts = attempts + 1
             WHERE message_id = ?1 AND revision = ?2",
        )?
        .execute(params![c.message_id, c.revision])?;
        let given_up = tx
            .prepare_cached("DELETE FROM pending_changes WHERE message_id = ?1 AND attempts >= ?2")?
            .execute(params![c.message_id, MAX_ATTEMPTS])?;
        if given_up > 0 {
            place_message(&tx, c.message_id)?;
            // Without a saved state, the next sync re-reads every flag in the folder.
            tx.prepare_cached("UPDATE folders SET highest_modseq = NULL WHERE id = ?1")?
                .execute([c.source_folder])?;
            undone += 1;
        }
    }
    tx.commit()?;
    Ok(undone)
}

/// Originals of copied messages that still have to be deleted, as folder and UID.
pub fn expunges(
    conn: &Connection,
    account_id: i64,
    include_refused: bool,
) -> AppResult<Vec<(i64, u32)>> {
    let mut stmt = conn.prepare(
        "SELECT e.folder_id, e.imap_uid
         FROM pending_expunges e JOIN folders f ON f.id = e.folder_id
         WHERE f.account_id = ?1 AND (?2 OR e.attempts = 0)
         ORDER BY e.folder_id, e.imap_uid",
    )?;
    let rows = stmt
        .query_map(params![account_id, include_refused], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    Ok(rows)
}

pub fn finish_expunges(conn: &mut Connection, folder_id: i64, uids: &[u32]) -> AppResult<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    for uid in uids {
        tx.prepare_cached("DELETE FROM pending_expunges WHERE folder_id = ?1 AND imap_uid = ?2")?
            .execute(params![folder_id, uid])?;
    }
    tx.commit()?;
    Ok(())
}

/// Counts a refusal. After too many, the originals are shown again next to their copies.
pub fn refuse_expunges(conn: &mut Connection, folder_id: i64, uids: &[u32]) -> AppResult<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    for uid in uids {
        tx.prepare_cached(
            "UPDATE pending_expunges SET attempts = attempts + 1
             WHERE folder_id = ?1 AND imap_uid = ?2",
        )?
        .execute(params![folder_id, uid])?;
    }
    let given_up = tx.execute(
        "DELETE FROM pending_expunges WHERE folder_id = ?1 AND attempts >= ?2",
        params![folder_id, MAX_ATTEMPTS],
    )?;
    if given_up > 0 {
        // Without the count, the next sync compares the whole folder.
        tx.execute(
            "UPDATE folders SET remote_exists_count = NULL WHERE id = ?1",
            [folder_id],
        )?;
    }
    tx.commit()?;
    Ok(())
}

pub fn send_attempted(conn: &Connection, draft_id: i64) -> AppResult<bool> {
    Ok(conn.query_row(
        "SELECT send_attempted FROM drafts WHERE id = ?1",
        [draft_id],
        |r| r.get(0),
    )?)
}

/// Set while a draft may have been sent without that being known, to prevent sending it twice.
/// Fails if the draft was deleted.
pub fn set_send_attempted(conn: &Connection, draft_id: i64, attempted: bool) -> AppResult<()> {
    let updated = conn.execute(
        "UPDATE drafts SET send_attempted = ?2 WHERE id = ?1",
        params![draft_id, attempted],
    )?;
    if updated == 0 {
        return Err(AppError::NotFound("This draft was deleted".to_string()));
    }
    Ok(())
}

/// Deletes a sent draft and queues its copy for the server's Sent folder, if one is wanted.
pub fn record_sent(
    conn: &mut Connection,
    account_id: i64,
    draft_id: i64,
    sent_copy: Option<(&str, &[u8])>,
) -> AppResult<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute("DELETE FROM drafts WHERE id = ?1", [draft_id])?;
    if let Some((message_id_header, raw)) = sent_copy {
        tx.execute(
            "INSERT INTO pending_appends (account_id, message_id_header, raw) VALUES (?1, ?2, ?3)",
            params![account_id, message_id_header, raw],
        )?;
    }
    tx.commit()?;
    Ok(())
}

pub fn append_ids(
    conn: &Connection,
    account_id: i64,
    include_refused: bool,
) -> AppResult<Vec<i64>> {
    let mut stmt = conn.prepare(
        "SELECT id FROM pending_appends
         WHERE account_id = ?1 AND (?2 OR attempts = 0) ORDER BY id",
    )?;
    let ids = stmt
        .query_map(params![account_id, include_refused], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    Ok(ids)
}

pub fn refuse_append(conn: &Connection, id: i64) -> AppResult<()> {
    conn.execute(
        "UPDATE pending_appends SET attempts = attempts + 1 WHERE id = ?1",
        [id],
    )?;
    Ok(())
}

pub fn load_append(conn: &Connection, id: i64) -> AppResult<PendingAppend> {
    Ok(conn.query_row(
        "SELECT id, message_id_header, raw FROM pending_appends WHERE id = ?1",
        [id],
        |r| {
            Ok(PendingAppend {
                id: r.get(0)?,
                message_id_header: r.get(1)?,
                raw: r.get(2)?,
            })
        },
    )?)
}

pub fn finish_append(conn: &Connection, id: i64) -> AppResult<()> {
    conn.execute("DELETE FROM pending_appends WHERE id = ?1", [id])?;
    Ok(())
}

pub fn sent_folder(conn: &Connection, account_id: i64) -> AppResult<FolderRef> {
    let id = conn.query_row(
        "SELECT id FROM folders WHERE account_id = ?1 AND role = 'sent' LIMIT 1",
        [account_id],
        |r| r.get(0),
    )?;
    folder(conn, id)
}
