//! Sends local changes to the server: read and star flags, Gmail labels, moves, deletions and sent mail.

use std::collections::{BTreeMap, HashMap, HashSet};

use super::imap::{uid_set, ImapConnection};
use crate::db::pending::{self, FolderRef, PendingAppend, PendingChange};
use crate::db::{draft_sync, Database};
use crate::error::{blocking, AppError, AppResult};

const UIDS_PER_COMMAND: usize = 500;

/// Pushes everything pending. Returns the folders whose server state changed.
///
/// A connection failure is returned and everything unconfirmed is tried again later. A refusal
/// by the server only affects the messages concerned; those are tried again only when
/// `retry_refused` is set, which callers do once per sync.
pub async fn push_changes(
    conn: &mut ImapConnection,
    db: &Database,
    account_id: i64,
    retry_refused: bool,
) -> AppResult<HashSet<i64>> {
    let mut touched = HashSet::new();
    push_expunges(conn, db, account_id, retry_refused, &mut touched).await?;
    push_sent_mail(conn, db, account_id, retry_refused, &mut touched).await?;

    let changes = {
        let db = db.clone();
        blocking(move || pending::load(&*db.conn()?, account_id, retry_refused)).await?
    };
    let mut by_folder: BTreeMap<i64, Vec<PendingChange>> = BTreeMap::new();
    for change in changes {
        by_folder
            .entry(change.source_folder)
            .or_default()
            .push(change);
    }
    for (folder_id, changes) in by_folder {
        for chunk in changes.chunks(UIDS_PER_COMMAND) {
            push_folder(conn, db, folder_id, chunk, &mut touched).await?;
        }
    }
    push_expunges(conn, db, account_id, false, &mut touched).await?;
    Ok(touched)
}

/// Deletes the originals of messages that were moved by copying, and drafts that were replaced,
/// sent or discarded.
async fn push_expunges(
    conn: &mut ImapConnection,
    db: &Database,
    account_id: i64,
    retry_refused: bool,
    touched: &mut HashSet<i64>,
) -> AppResult<()> {
    let pending = {
        let db = db.clone();
        blocking(move || pending::expunges(&*db.conn()?, account_id, retry_refused)).await?
    };
    let mut by_folder: BTreeMap<i64, Vec<u32>> = BTreeMap::new();
    for (folder_id, uid) in pending {
        by_folder.entry(folder_id).or_default().push(uid);
    }
    for (folder_id, uids) in by_folder {
        let folder = load_folder(db, folder_id).await?;
        touched.insert(folder_id);
        let mailbox = unless_refused(conn.select(&folder.path).await, "open a folder")?;
        if mailbox.as_ref().is_some_and(|m| m.uid_validity != folder.uid_validity) {
            // The stored UIDs no longer mean anything. Syncing the folder starts it over.
            continue;
        }
        // Without MOVE, drafts would only be copied to the trash.
        let trash = if conn.caps.gmail && conn.caps.uid_move && mailbox.is_some() {
            let db = db.clone();
            blocking(move || draft_sync::trash_for(&*db.conn()?, folder_id)).await?
        } else {
            None
        };
        if let Some(trash) = trash {
            touched.insert(trash.id);
            let deleted = delete_through_trash(conn, db, folder_id, &uids, &trash).await;
            let deleted = unless_refused(deleted, "delete drafts")?.is_some();
            finish_expunges(db, folder_id, uids, deleted).await?;
            continue;
        }
        for chunk in uids.chunks(UIDS_PER_COMMAND) {
            let deleted = mailbox.is_some()
                && unless_refused(conn.uid_delete(&uid_set(chunk)).await, "delete messages")?
                    .is_some();
            finish_expunges(db, folder_id, chunk.to_vec(), deleted).await?;
        }
    }
    Ok(())
}

async fn finish_expunges(
    db: &Database,
    folder_id: i64,
    uids: Vec<u32>,
    deleted: bool,
) -> AppResult<()> {
    let db = db.clone();
    blocking(move || {
        let mut conn = db.conn()?;
        if deleted {
            pending::finish_expunges(&mut conn, folder_id, &uids)
        } else {
            pending::refuse_expunges(&mut conn, folder_id, &uids)
        }
    })
    .await
}

/// Moves drafts from the selected folder to the trash and deletes them there. This can be
/// repeated after a failure: drafts already in the trash are found by Message-ID.
async fn delete_through_trash(
    conn: &mut ImapConnection,
    db: &Database,
    folder_id: i64,
    uids: &[u32],
    trash: &FolderRef,
) -> AppResult<()> {
    let message_ids = {
        let db = db.clone();
        blocking(move || draft_sync::deleted_message_ids(&*db.conn()?, folder_id)).await?
    };
    let mut moved = Vec::new();
    for chunk in uids.chunks(UIDS_PER_COMMAND) {
        moved.push(conn.uid_move(&uid_set(chunk), &trash.path).await?);
    }
    let uid_validity = conn.select(&trash.path).await?.uid_validity;
    let new_uids: HashMap<u32, u32> = moved
        .into_iter()
        .filter(|m| m.uid_validity.is_some() && m.uid_validity == uid_validity)
        .flat_map(|m| m.uids)
        .collect();
    let mut trashed = Vec::new();
    for uid in uids {
        if let Some(new_uid) = new_uids.get(uid) {
            trashed.push(*new_uid);
        } else if let Some(message_id) = message_ids.get(uid) {
            // Other apps may reuse the Message-ID for another version. Then it isn't clear which
            // one to delete, and Gmail empties the trash after a while anyway.
            if let [new_uid] = conn.find_messages(message_id).await?[..] {
                trashed.push(new_uid);
            }
        }
    }
    for chunk in trashed.chunks(UIDS_PER_COMMAND) {
        conn.uid_delete(&uid_set(chunk)).await?;
    }
    Ok(())
}

async fn load_folder(db: &Database, folder_id: i64) -> AppResult<FolderRef> {
    let db = db.clone();
    blocking(move || pending::folder(&*db.conn()?, folder_id)).await
}

/// Passes through connection errors; logs a refusal and returns `None`.
pub fn unless_refused<T>(result: AppResult<T>, what: &str) -> AppResult<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(AppError::Protocol(e)) => {
            tracing::warn!(error = %e, "the server refused to {what}");
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

async fn refuse(db: &Database, changes: Vec<PendingChange>) -> AppResult<()> {
    let db = db.clone();
    let undone = blocking(move || pending::refuse(&mut *db.conn()?, &changes)).await?;
    if undone > 0 {
        tracing::warn!(undone, "gave up on changes the server keeps refusing");
    }
    Ok(())
}

async fn push_folder(
    conn: &mut ImapConnection,
    db: &Database,
    folder_id: i64,
    changes: &[PendingChange],
    touched: &mut HashSet<i64>,
) -> AppResult<()> {
    let folder = load_folder(db, folder_id).await?;
    touched.insert(folder_id);
    let Some(mailbox) = unless_refused(conn.select(&folder.path).await, "open a folder")? else {
        return refuse(db, changes.to_vec()).await;
    };
    if mailbox.uid_validity != folder.uid_validity {
        // The stored UIDs no longer mean anything. Syncing the folder starts it over.
        return Ok(());
    }

    let mut refused: HashSet<i64> = HashSet::new();
    type Wanted = fn(&PendingChange) -> bool;
    let flags: [(&str, Wanted); 5] = [
        ("+FLAGS.SILENT (\\Seen)", |c| c.read_changed && c.is_read),
        ("-FLAGS.SILENT (\\Seen)", |c| c.read_changed && !c.is_read),
        ("+FLAGS.SILENT (\\Flagged)", |c| {
            c.star_changed && c.is_starred
        }),
        ("-FLAGS.SILENT (\\Flagged)", |c| {
            c.star_changed && !c.is_starred
        }),
        ("-X-GM-LABELS (\\Inbox)", |c| c.leaves_inbox),
    ];
    for (action, wanted) in flags {
        let group: Vec<&PendingChange> = changes.iter().filter(|c| wanted(c)).collect();
        if group.is_empty() {
            continue;
        }
        let uids: Vec<u32> = group.iter().map(|c| c.uid).collect();
        if unless_refused(conn.uid_store(&uid_set(&uids), action).await, "change messages")?.is_none() {
            refused.extend(group.iter().map(|c| c.message_id));
        }
    }
    let (refused, accepted): (Vec<_>, Vec<_>) = changes
        .iter()
        .cloned()
        .partition(|c| refused.contains(&c.message_id));
    if !refused.is_empty() {
        refuse(db, refused).await?;
    }

    let (deleted, kept): (Vec<_>, Vec<_>) = accepted.into_iter().partition(|c| c.is_deleted);
    let (in_place, moved): (Vec<_>, Vec<_>) = kept
        .into_iter()
        .partition(|c| c.target_folder == c.source_folder);

    if !in_place.is_empty() {
        let db = db.clone();
        blocking(move || pending::finish(&mut *db.conn()?, &in_place)).await?;
    }
    if !deleted.is_empty() {
        let uids: Vec<u32> = deleted.iter().map(|c| c.uid).collect();
        if unless_refused(conn.uid_delete(&uid_set(&uids)).await, "delete messages")?.is_some() {
            let db = db.clone();
            blocking(move || pending::finish_delete(&mut *db.conn()?, &deleted)).await?;
        } else {
            refuse(db, deleted).await?;
        }
    }

    let mut by_target: BTreeMap<i64, Vec<PendingChange>> = BTreeMap::new();
    for change in moved {
        by_target
            .entry(change.target_folder)
            .or_default()
            .push(change);
    }
    for (target_id, group) in by_target {
        let target = load_folder(db, target_id).await?;
        ensure_exists(conn, &target).await?;
        let uids: Vec<u32> = group.iter().map(|c| c.uid).collect();
        let result = conn.uid_move(&uid_set(&uids), &target.path).await;
        let Some(moved) = unless_refused(result, "move messages")? else {
            refuse(db, group).await?;
            continue;
        };
        touched.insert(target_id);
        let was_copied = !conn.caps.uid_move;
        let db = db.clone();
        blocking(move || {
            let mut conn = db.conn()?;
            pending::mark_folder_created(&conn, target_id)?;
            pending::finish_move(
                &mut conn,
                &group,
                target_id,
                moved.uid_validity,
                &moved.uids,
                was_copied,
            )
        })
        .await?;
    }
    Ok(())
}

/// Creates a folder the server doesn't have yet. Refusals are ignored: if the folder really is
/// missing, the command that needs it fails with a clearer reason.
pub async fn ensure_exists(conn: &mut ImapConnection, folder: &FolderRef) -> AppResult<()> {
    if !folder.exists_remote {
        unless_refused(conn.create_folder(&folder.path).await, "create a folder")?;
    }
    Ok(())
}

async fn store_sent_copy(
    conn: &mut ImapConnection,
    path: &str,
    copy: &PendingAppend,
) -> AppResult<()> {
    conn.select(path).await?;
    if conn.find_message(&copy.message_id_header).await?.is_none() {
        conn.append(path, "(\\Seen)", &copy.raw).await?;
    }
    Ok(())
}

/// Files copies of sent messages in the Sent folder.
async fn push_sent_mail(
    conn: &mut ImapConnection,
    db: &Database,
    account_id: i64,
    retry_refused: bool,
    touched: &mut HashSet<i64>,
) -> AppResult<()> {
    let ids = {
        let db = db.clone();
        blocking(move || pending::append_ids(&*db.conn()?, account_id, retry_refused)).await?
    };
    if ids.is_empty() {
        return Ok(());
    }
    let sent = {
        let db = db.clone();
        blocking(move || pending::sent_folder(&*db.conn()?, account_id)).await?
    };
    ensure_exists(conn, &sent).await?;
    for id in ids {
        let copy = {
            let db = db.clone();
            blocking(move || pending::load_append(&*db.conn()?, id)).await?
        };
        // The server may have saved its own copy, or an earlier attempt may have succeeded
        // just before the connection dropped.
        let stored = store_sent_copy(conn, &sent.path, &copy).await;
        if unless_refused(stored, "store a sent message")?.is_none() {
            // Never dropped: this may be the only copy of the message.
            let db = db.clone();
            blocking(move || pending::refuse_append(&*db.conn()?, id)).await?;
            continue;
        }
        touched.insert(sent.id);
        let (db, folder_id) = (db.clone(), sent.id);
        blocking(move || {
            let conn = db.conn()?;
            pending::mark_folder_created(&conn, folder_id)?;
            pending::finish_append(&conn, copy.id)
        })
        .await?;
    }
    Ok(())
}
