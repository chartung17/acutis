//! Keeps track of which drafts the mail server has.
//!
//! IMAP can't change a message, so each new version of a draft is stored as a new message and the
//! previous one is deleted. A draft changed both here and elsewhere becomes two drafts, so that
//! nothing is lost.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::Duration;

use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};

use super::accounts::{self, min_new_id, AccountConfig};
use super::draft_files::{self, DraftFile};
use super::pending::{self, FolderRef, MAX_ATTEMPTS};
use super::queries;
use super::sync_store;
use crate::error::AppResult;
use crate::models::Draft;
use crate::sync::compose::ReplyContext;
use crate::sync::drafts::DraftUse;
use crate::sync::mime::ParsedDraft;

/// Drafts `d` of accounts `a` that the server doesn't have in their current form. Ones that may
/// have been sent, or whose files are still being added, are left out.
const TO_UPLOAD: &str = "a.is_demo = 0 AND d.send_attempted = 0 AND d.forward_files_from IS NULL
    AND (d.synced_revision IS NOT d.revision OR d.remote_folder_id IS NOT
        (SELECT id FROM folders WHERE account_id = d.account_id AND role = 'drafts' LIMIT 1))";

/// When a draft may be uploaded: once it hasn't been changed for a while, and later if that means
/// sending large files again.
const DUE_AT: &str = "(d.changed_at + CASE WHEN
    (SELECT SUM(size_bytes) FROM draft_attachments WHERE draft_id = d.id) > 1000000
    THEN 60 ELSE 10 END)";

fn immediate(conn: &mut Connection) -> AppResult<Transaction<'_>> {
    Ok(conn.transaction_with_behavior(TransactionBehavior::Immediate)?)
}

/// The account's drafts folder. It may not exist on the server yet.
pub fn drafts_folder(conn: &Connection, account_id: i64) -> AppResult<Option<FolderRef>> {
    let id: Option<i64> = conn
        .query_row(
            "SELECT id FROM folders WHERE account_id = ?1 AND role = 'drafts' LIMIT 1",
            [account_id],
            |r| r.get(0),
        )
        .optional()?;
    id.map(|id| pending::folder(conn, id)).transpose()
}

/// Gives up the server's copy of a draft, which is then deleted. Call in a transaction.
pub fn abandon_copy(conn: &Connection, draft_id: i64) -> AppResult<()> {
    queue_deletion(conn, draft_id)?;
    discard_upload(conn, draft_id)?;
    conn.execute(
        "UPDATE drafts SET remote_folder_id = NULL, imap_uid = NULL, synced_revision = NULL
         WHERE id = ?1",
        [draft_id],
    )?;
    Ok(())
}

/// Queues the server's copy of a draft for deletion.
fn queue_deletion(conn: &Connection, draft_id: i64) -> AppResult<()> {
    conn.execute(
        "INSERT OR IGNORE INTO pending_expunges (folder_id, imap_uid, message_id_header)
         SELECT remote_folder_id, imap_uid, copy_message_id FROM drafts
         WHERE id = ?1 AND remote_folder_id IS NOT NULL AND imap_uid IS NOT NULL",
        [draft_id],
    )?;
    Ok(())
}

/// Forgets an unconfirmed upload. If it did arrive, it is deleted when it is found.
fn discard_upload(conn: &Connection, draft_id: i64) -> AppResult<()> {
    conn.execute(
        "INSERT OR IGNORE INTO discarded_uploads (account_id, message_id_header)
         SELECT account_id, upload_message_id FROM drafts
         WHERE id = ?1 AND upload_message_id IS NOT NULL",
        [draft_id],
    )?;
    conn.execute(
        "UPDATE drafts SET upload_message_id = NULL, upload_revision = NULL WHERE id = ?1",
        [draft_id],
    )?;
    Ok(())
}

/// Call in a transaction when a draft moves to another account, whose server gets its own copy.
pub fn change_account(conn: &Connection, draft_id: i64) -> AppResult<()> {
    abandon_copy(conn, draft_id)?;
    // A new revision, so that a late refusal by the previous server isn't counted.
    conn.execute(
        "UPDATE drafts SET revision = revision + 1, changed_at = unixepoch(), upload_attempts = 0
         WHERE id = ?1",
        [draft_id],
    )?;
    Ok(())
}

/// Deletes a draft here and on the server. Call in a transaction.
pub fn delete(conn: &Connection, draft_id: i64) -> AppResult<()> {
    abandon_copy(conn, draft_id)?;
    conn.execute("DELETE FROM drafts WHERE id = ?1", [draft_id])?;
    Ok(())
}

/// Accounts with drafts to upload now.
pub fn accounts_with_uploads(conn: &Connection) -> AppResult<Vec<i64>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT DISTINCT d.account_id FROM drafts d JOIN accounts a ON a.id = d.account_id
         WHERE {TO_UPLOAD} AND d.upload_attempts = 0 AND {DUE_AT} <= unixepoch()"
    ))?;
    let ids = stmt.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
    Ok(ids)
}

/// How long until another draft may be uploaded, if any are waiting for that.
pub fn next_due(conn: &Connection) -> AppResult<Option<Duration>> {
    let seconds: Option<i64> = conn.query_row(
        &format!(
            "SELECT MIN({DUE_AT} - unixepoch())
             FROM drafts d JOIN accounts a ON a.id = d.account_id
             WHERE {TO_UPLOAD} AND {DUE_AT} > unixepoch()"
        ),
        [],
        |r| r.get(0),
    )?;
    Ok(seconds.map(|s| Duration::from_secs(s.clamp(1, 60) as u64)))
}

/// Drafts to upload now. Ones the server has refused before are only included on request.
pub fn ready(conn: &Connection, account_id: i64, include_refused: bool) -> AppResult<Vec<i64>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT d.id FROM drafts d JOIN accounts a ON a.id = d.account_id
         WHERE d.account_id = ?1 AND {TO_UPLOAD} AND {DUE_AT} <= unixepoch()
           AND d.upload_attempts < CASE WHEN ?2 THEN ?3 ELSE 1 END
         ORDER BY d.id"
    ))?;
    let ids = stmt
        .query_map(params![account_id, include_refused, MAX_ATTEMPTS], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    Ok(ids)
}

pub struct Upload {
    pub account: AccountConfig,
    pub draft: Draft,
    pub files: Vec<DraftFile>,
    pub reply: Option<ReplyContext>,
    pub message_id: String,
    revision: i64,
    /// An earlier attempt may have arrived.
    pub may_exist: bool,
}

/// Loads a draft for uploading. Its Message-ID is saved first, so that an upload whose
/// confirmation gets lost can be recognized. Returns `None` if the draft shouldn't be uploaded to
/// this account any more, or not yet: it may have been changed since `ready`.
pub fn begin_upload(
    conn: &mut Connection,
    account_id: i64,
    draft_id: i64,
) -> AppResult<Option<Upload>> {
    let tx = immediate(conn)?;
    let row: Option<(i64, Option<String>, Option<i64>)> = tx
        .query_row(
            &format!(
                "SELECT d.revision, d.upload_message_id, d.upload_revision
                 FROM drafts d JOIN accounts a ON a.id = d.account_id
                 WHERE d.id = ?1 AND d.account_id = ?2 AND {TO_UPLOAD} AND {DUE_AT} <= unixepoch()"
            ),
            [draft_id, account_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((revision, earlier_id, earlier_revision)) = row else {
        return Ok(None);
    };
    let Some(account) = accounts::get_live_account(&tx, account_id)? else {
        return Ok(None);
    };
    let (message_id, may_exist) = match earlier_id {
        Some(id) if earlier_revision == Some(revision) => (id, true),
        _ => {
            discard_upload(&tx, draft_id)?;
            let domain = account.email.rsplit('@').next().unwrap_or("localhost");
            let id = format!("<{}@{domain}>", uuid::Uuid::new_v4());
            tx.execute(
                "UPDATE drafts SET upload_message_id = ?2, upload_revision = ?3 WHERE id = ?1",
                params![draft_id, id, revision],
            )?;
            (id, false)
        }
    };
    let upload = Upload {
        account,
        draft: queries::get_draft(&tx, draft_id)?,
        files: draft_files::load(&tx, draft_id)?,
        reply: queries::reply_context(&tx, draft_id)?,
        message_id,
        revision,
        may_exist,
    };
    tx.commit()?;
    Ok(Some(upload))
}

/// Records an upload and queues the previous version for deletion. Without a `uid`, the uploaded
/// message is found by its Message-ID when the folder is next synced.
pub fn finish_upload(
    conn: &mut Connection,
    upload: &Upload,
    folder_id: i64,
    uid: Option<u32>,
) -> AppResult<()> {
    let tx = immediate(conn)?;
    let is_current = tx
        .prepare("SELECT 1 FROM drafts WHERE id = ?1 AND upload_message_id = ?2")?
        .exists(params![upload.draft.id, upload.message_id])?;
    if is_current {
        replace_copy(&tx, upload.draft.id, folder_id, uid)?;
    } else if let Some(uid) = uid {
        // The draft was sent, discarded or moved to another account meanwhile.
        discard_found(&tx, upload.account.id, &upload.message_id, folder_id, uid)?;
    }
    tx.commit()?;
    Ok(())
}

/// Makes a message the draft's copy, in the revision that was being uploaded.
fn replace_copy(
    conn: &Connection,
    draft_id: i64,
    folder_id: i64,
    uid: Option<u32>,
) -> AppResult<()> {
    queue_deletion(conn, draft_id)?;
    conn.execute(
        "UPDATE drafts SET remote_folder_id = ?2, imap_uid = ?3,
                synced_revision = upload_revision, upload_attempts = 0,
                copy_message_id = upload_message_id,
                upload_message_id = CASE WHEN ?3 IS NULL THEN upload_message_id END,
                upload_revision = CASE WHEN ?3 IS NULL THEN upload_revision END
         WHERE id = ?1",
        params![draft_id, folder_id, uid],
    )?;
    Ok(())
}

/// Queues an unwanted upload for deletion. Returns `false` if it isn't known to be unwanted.
fn discard_found(
    conn: &Connection,
    account_id: i64,
    message_id: &str,
    folder_id: i64,
    uid: u32,
) -> AppResult<bool> {
    let known = conn.execute(
        "DELETE FROM discarded_uploads WHERE account_id = ?1 AND message_id_header = ?2",
        params![account_id, message_id],
    )?;
    if known > 0 {
        conn.execute(
            "INSERT OR IGNORE INTO pending_expunges (folder_id, imap_uid, message_id_header)
             VALUES (?1, ?2, ?3)",
            params![folder_id, uid, message_id],
        )?;
    }
    Ok(known > 0)
}

/// Counts a refusal. After too many, the draft stays on this computer until it's changed.
pub fn refuse_upload(conn: &Connection, upload: &Upload) -> AppResult<()> {
    conn.execute(
        "UPDATE drafts SET upload_attempts = upload_attempts + 1 WHERE id = ?1 AND revision = ?2",
        params![upload.draft.id, upload.revision],
    )?;
    Ok(())
}

/// The server renumbered the folder. Its drafts are downloaded again, except those changed or
/// open here, which are uploaded again.
pub fn reset(
    conn: &mut Connection,
    folder_id: i64,
    uid_validity: Option<u32>,
    in_use: &Mutex<DraftUse>,
) -> AppResult<()> {
    for (uid, id) in local_uids(conn, folder_id)? {
        if !remove_unchanged(conn, folder_id, id, uid, in_use)? {
            detach(conn, folder_id, id, uid)?;
        }
    }
    sync_store::reset_folder(conn, folder_id, uid_validity)
}

/// UID to draft.
pub fn local_uids(conn: &Connection, folder_id: i64) -> AppResult<HashMap<u32, i64>> {
    let mut stmt = conn.prepare(
        "SELECT imap_uid, id FROM drafts WHERE remote_folder_id = ?1 AND imap_uid IS NOT NULL",
    )?;
    let uids = stmt
        .query_map([folder_id], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    Ok(uids)
}

/// Removes a draft here, unless it was changed, is in use or has another copy by now.
fn remove_unchanged(
    conn: &mut Connection,
    folder_id: i64,
    draft_id: i64,
    uid: u32,
    in_use: &Mutex<DraftUse>,
) -> AppResult<bool> {
    let tx = immediate(conn)?;
    // Held until the draft is gone. Drafts are marked as in use before they are loaded, so either
    // this sees the mark or the draft can't be opened any more.
    let in_use = in_use.lock().unwrap();
    if in_use.contains(draft_id) {
        return Ok(false);
    }
    let removed = tx.execute(
        "DELETE FROM drafts
         WHERE id = ?1 AND imap_uid = ?2 AND remote_folder_id = ?3
           AND synced_revision = revision AND send_attempted = 0",
        params![draft_id, uid, folder_id],
    )?;
    tx.commit()?;
    Ok(removed > 0)
}

/// Makes a draft one that the server doesn't have.
fn detach(conn: &Connection, folder_id: i64, draft_id: i64, uid: u32) -> AppResult<()> {
    conn.execute(
        "UPDATE drafts SET imap_uid = NULL, synced_revision = NULL
         WHERE id = ?1 AND imap_uid = ?2 AND remote_folder_id = ?3",
        params![draft_id, uid, folder_id],
    )?;
    Ok(())
}

/// Handles drafts that were deleted or replaced on the server. Ones changed here since are kept
/// and uploaded again. Returns `false` if some are in use and have to be looked at again later:
/// they are deleted when they are closed without changes.
pub fn remove_gone(
    conn: &mut Connection,
    folder_id: i64,
    gone: &[(u32, i64)],
    in_use: &Mutex<DraftUse>,
) -> AppResult<bool> {
    let mut settled = true;
    for (uid, id) in gone {
        if remove_unchanged(conn, folder_id, *id, *uid, in_use)? {
            continue;
        }
        let tx = immediate(conn)?;
        // `None` if it moved to another account, whose copy isn't affected.
        let changed: Option<bool> = tx
            .query_row(
                "SELECT synced_revision IS NOT revision OR send_attempted = 1 FROM drafts
                 WHERE id = ?1 AND imap_uid = ?2 AND remote_folder_id = ?3",
                params![id, uid, folder_id],
                |r| r.get(0),
            )
            .optional()?;
        match changed {
            Some(true) => detach(&tx, folder_id, *id, *uid)?,
            Some(false) => settled = false,
            None => {}
        }
        tx.commit()?;
    }
    Ok(settled)
}

/// Stores a draft found on the server, unless it is an upload from here. Returns whether a draft
/// was added.
pub fn import(
    conn: &mut Connection,
    account_id: i64,
    folder_id: i64,
    uid: u32,
    parsed: &ParsedDraft,
) -> AppResult<bool> {
    let tx = immediate(conn)?;
    if let Some(message_id) = &parsed.message_id {
        let uploaded: Option<i64> = tx
            .query_row(
                "SELECT id FROM drafts WHERE account_id = ?1 AND upload_message_id = ?2",
                params![account_id, message_id],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(id) = uploaded {
            replace_copy(&tx, id, folder_id, Some(uid))?;
            tx.commit()?;
            return Ok(false);
        }
        if discard_found(&tx, account_id, message_id, folder_id, uid)? {
            tx.commit()?;
            return Ok(false);
        }
    }
    let mode = if parsed.in_reply_to.is_some() { "reply" } else { "new" };
    tx.execute(
        "INSERT INTO drafts (
            account_id, reply_to_message_id, mode, to_addrs, cc_addrs, bcc_addrs, subject,
            body_text, updated_at, in_reply_to, references_header, loses_formatting, id
         ) VALUES (?1,
            (SELECT id FROM messages WHERE account_id = ?1 AND message_id_header = ?2 LIMIT 1),
            ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?2, ?10, ?11,
            MAX(?12, (SELECT COALESCE(MAX(id), 0) + 1 FROM drafts)))",
        params![
            account_id,
            parsed.in_reply_to,
            mode,
            parsed.to_addrs,
            parsed.cc_addrs,
            parsed.bcc_addrs,
            parsed.subject,
            parsed.body_text,
            parsed.date,
            parsed.references.join(" "),
            parsed.loses_formatting,
            min_new_id()
        ],
    )?;
    let id = tx.last_insert_rowid();
    draft_files::insert(&tx, id, &parsed.files)?;
    tx.execute(
        "UPDATE drafts SET remote_folder_id = ?2, imap_uid = ?3, synced_revision = revision,
                copy_message_id = ?4
         WHERE id = ?1",
        params![id, folder_id, uid, parsed.message_id],
    )?;
    tx.commit()?;
    Ok(true)
}

/// Unwanted uploads that may still turn up.
pub fn discarded_uploads(conn: &Connection, account_id: i64) -> AppResult<Vec<String>> {
    let mut stmt =
        conn.prepare("SELECT message_id_header FROM discarded_uploads WHERE account_id = ?1")?;
    let ids = stmt
        .query_map([account_id], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    Ok(ids)
}

/// Call after every draft on the server has been seen. `discarded` are the unwanted uploads known
/// before that.
pub fn finish_pull(conn: &mut Connection, account_id: i64, discarded: &[String]) -> AppResult<()> {
    let tx = immediate(conn)?;
    for id in discarded {
        tx.execute(
            "DELETE FROM discarded_uploads WHERE account_id = ?1 AND message_id_header = ?2",
            params![account_id, id],
        )?;
    }
    // Reported as stored, but not there.
    tx.execute(
        "UPDATE drafts SET synced_revision = NULL
         WHERE account_id = ?1 AND upload_message_id IS NOT NULL AND imap_uid IS NULL",
        [account_id],
    )?;
    tx.commit()?;
    Ok(())
}

/// Where superseded drafts in Gmail go before they are deleted for good: taking a message out of
/// Gmail's drafts folder would leave it in All Mail. `None` for every other folder.
pub fn trash_for(conn: &Connection, folder_id: i64) -> AppResult<Option<FolderRef>> {
    let id: Option<i64> = conn
        .query_row(
            "SELECT t.id FROM folders d JOIN folders t ON t.account_id = d.account_id
             WHERE d.id = ?1 AND d.role = 'drafts' AND t.role = 'trash' AND t.exists_remote = 1
             LIMIT 1",
            [folder_id],
            |r| r.get(0),
        )
        .optional()?;
    id.map(|id| pending::folder(conn, id)).transpose()
}

/// Message-IDs of the drafts queued for deletion in a folder, by UID.
pub fn deleted_message_ids(conn: &Connection, folder_id: i64) -> AppResult<HashMap<u32, String>> {
    let mut stmt = conn.prepare(
        "SELECT imap_uid, message_id_header FROM pending_expunges
         WHERE folder_id = ?1 AND message_id_header IS NOT NULL",
    )?;
    let ids = stmt
        .query_map([folder_id], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    Ok(ids)
}

/// Remembers that a draft on the server can't be edited here. Its UID always means the same
/// content, so it doesn't have to be looked at again.
pub fn mark_unusable(conn: &Connection, folder_id: i64, uid: u32) -> AppResult<()> {
    conn.execute(
        "INSERT OR IGNORE INTO unusable_drafts (folder_id, imap_uid) VALUES (?1, ?2)",
        params![folder_id, uid],
    )?;
    Ok(())
}

pub fn unusable_uids(conn: &Connection, folder_id: i64) -> AppResult<HashSet<u32>> {
    let mut stmt = conn.prepare("SELECT imap_uid FROM unusable_drafts WHERE folder_id = ?1")?;
    let uids = stmt
        .query_map([folder_id], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    Ok(uids)
}
