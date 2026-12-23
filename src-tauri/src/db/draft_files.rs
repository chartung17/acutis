//! Files attached to drafts. Their contents live in SQLite, so they are saved, discarded and
//! protected together with the draft.

use rusqlite::{params, Connection, Transaction, TransactionBehavior};

use crate::error::{AppError, AppResult};
use crate::models::DraftAttachment;

/// Total size of the files in one message. Most providers refuse more than this.
pub const MAX_TOTAL_BYTES: usize = 25 * 1024 * 1024;

pub struct DraftFile {
    pub filename: String,
    pub content_type: String,
    pub data: Vec<u8>,
}

/// Attaches files, all or none.
pub fn add(
    conn: &mut Connection,
    draft_id: i64,
    files: &[DraftFile],
) -> AppResult<Vec<DraftAttachment>> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    check_exists(&tx, draft_id)?;
    insert(&tx, draft_id, files)?;
    let all = list(&tx, draft_id)?;
    tx.commit()?;
    Ok(all)
}

/// Attaches the files of the message being forwarded, and records that this is done. Does nothing
/// if the draft isn't waiting for the files of `message_id`.
pub fn add_forwarded(
    conn: &mut Connection,
    draft_id: i64,
    message_id: i64,
    files: &[DraftFile],
) -> AppResult<Vec<DraftAttachment>> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    check_exists(&tx, draft_id)?;
    let waiting = tx.execute(
        "UPDATE drafts SET forward_files_from = NULL WHERE id = ?1 AND forward_files_from = ?2",
        [draft_id, message_id],
    )?;
    if waiting > 0 {
        insert(&tx, draft_id, files)?;
    }
    let all = list(&tx, draft_id)?;
    tx.commit()?;
    Ok(all)
}

fn check_exists(tx: &Transaction<'_>, draft_id: i64) -> AppResult<()> {
    let mut stmt = tx.prepare("SELECT 1 FROM drafts WHERE id = ?1")?;
    if stmt.exists([draft_id])? {
        Ok(())
    } else {
        Err(AppError::NotFound(format!("Draft {draft_id} not found")))
    }
}

pub fn insert(tx: &Transaction<'_>, draft_id: i64, files: &[DraftFile]) -> AppResult<()> {
    let existing: i64 = tx.query_row(
        "SELECT COALESCE(SUM(size_bytes), 0) FROM draft_attachments WHERE draft_id = ?1",
        [draft_id],
        |r| r.get(0),
    )?;
    let added: usize = files.iter().map(|f| f.data.len()).sum();
    if existing as usize + added > MAX_TOTAL_BYTES {
        return Err(AppError::InvalidInput(format!(
            "attachments can total at most {} MB per message",
            MAX_TOTAL_BYTES / 1024 / 1024
        )));
    }
    for f in files {
        tx.execute(
            "INSERT INTO draft_attachments (draft_id, filename, content_type, size_bytes, data)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![draft_id, f.filename, f.content_type, f.data.len() as i64, f.data],
        )?;
    }
    Ok(())
}

pub fn list(conn: &Connection, draft_id: i64) -> AppResult<Vec<DraftAttachment>> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, filename, size_bytes FROM draft_attachments WHERE draft_id = ?1 ORDER BY id",
    )?;
    let rows = stmt
        .query_map([draft_id], |r| {
            Ok(DraftAttachment {
                id: r.get(0)?,
                filename: r.get(1)?,
                size_bytes: r.get(2)?,
            })
        })?
        .collect::<Result<_, _>>()?;
    Ok(rows)
}

pub fn load(conn: &Connection, draft_id: i64) -> AppResult<Vec<DraftFile>> {
    let mut stmt = conn.prepare(
        "SELECT filename, content_type, data FROM draft_attachments
         WHERE draft_id = ?1 ORDER BY id",
    )?;
    let rows = stmt
        .query_map([draft_id], |r| {
            Ok(DraftFile {
                filename: r.get(0)?,
                content_type: r.get(1)?,
                data: r.get(2)?,
            })
        })?
        .collect::<Result<_, _>>()?;
    Ok(rows)
}

pub fn remove(conn: &Connection, attachment_id: i64) -> AppResult<()> {
    conn.execute("DELETE FROM draft_attachments WHERE id = ?1", [attachment_id])?;
    Ok(())
}
