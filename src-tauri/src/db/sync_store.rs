//! SQLite persistence for the sync engine. Every write is one short immediate transaction, so
//! WAL readers and user actions are never starved.

use std::collections::{HashMap, HashSet};

use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};

use crate::db::accounts::min_new_id;
use crate::db::pending::{enqueue, Change};
use crate::error::{AppError, AppResult};
use crate::sync::folders::FolderPlan;
use crate::sync::imap::MessageFlags;
use crate::sync::mime::ParsedMessage;

#[derive(Debug, Clone)]
pub struct SyncFolder {
    pub id: i64,
    pub path: String,
    /// The folder new mail arrives in: the inbox, or Gmail's All Mail.
    pub is_primary: bool,
    pub uid_validity: Option<u32>,
    pub highest_modseq: Option<u64>,
    /// `UIDNEXT - 1` at the end of the last complete sync.
    pub last_uid: u32,
    /// `EXISTS` at the end of the last complete sync; `None` until the first one finishes.
    pub remote_exists: Option<u32>,
    /// Messages after this are new mail. `None` until a sync has finished.
    pub announce_after: Option<u32>,
}

#[derive(Debug)]
pub struct IncomingMessage {
    pub uid: u32,
    pub flags: MessageFlags,
    pub size_bytes: i64,
    pub is_partial: bool,
    pub parsed: ParsedMessage,
    /// Gmail's own conversation id.
    pub gmail_thread_id: Option<u64>,
    pub labels: Vec<String>,
}

pub const INBOX_LABEL: &str = "\\Inbox";
/// Gmail's documentation and its server may not agree on the name.
const DRAFT_LABELS: [&str; 2] = ["\\Draft", "\\Drafts"];

pub fn is_draft(labels: &[String]) -> bool {
    labels.iter().any(|l| DRAFT_LABELS.contains(&l.as_str()))
}

/// Where a message lives on the server.
#[derive(Debug, Clone)]
pub struct RemoteLocation {
    pub account_id: i64,
    pub folder_path: String,
    pub uid_validity: Option<u32>,
    pub uid: u32,
}

fn immediate(conn: &mut Connection) -> AppResult<Transaction<'_>> {
    Ok(conn.transaction_with_behavior(TransactionBehavior::Immediate)?)
}

/// Where a message with local changes goes when its folder is no longer downloaded.
struct Rehomed {
    message_id: i64,
    folder_id: i64,
    /// Path of the folder its new copy will be downloaded from.
    home: String,
    /// Role of the folder the user moved it to, if that hasn't reached the server.
    moved_to: Option<String>,
}

/// Gmail accounts switch between downloading All Mail and downloading each folder when All Mail is
/// shown or hidden in the Gmail settings. Finds the messages whose local changes must outlive that.
fn find_rehomed(
    conn: &Connection,
    account_id: i64,
    plans: &[FolderPlan],
) -> AppResult<Vec<Rehomed>> {
    let plan = |path: &str| plans.iter().find(|p| p.path == path);
    let all_mail = plans
        .iter()
        .any(|p| !p.is_synced)
        .then(|| plans.iter().find(|p| p.role == "archive" && p.is_synced))
        .flatten();
    let mut stmt = conn.prepare(
        "SELECT m.id, home.id, home.imap_path, home.role,
                CASE WHEN shown.role = 'trash'
                       OR shown.role = 'archive' AND (shown.id <> home.id OR EXISTS
                            (SELECT 1 FROM message_labels ml
                             WHERE ml.message_id = m.id AND ml.label = ?2))
                     THEN shown.role END
         FROM pending_changes p
         JOIN messages m ON m.id = p.message_id
         JOIN folders home ON home.id = m.remote_folder_id
         JOIN folders shown ON shown.id = m.folder_id
         WHERE p.account_id = ?1 AND m.message_id_header IS NOT NULL",
    )?;
    let rows = stmt.query_map(params![account_id, INBOX_LABEL], |r| {
        Ok((
            Rehomed {
                message_id: r.get(0)?,
                folder_id: r.get(1)?,
                home: r.get(2)?,
                moved_to: r.get(4)?,
            },
            r.get::<_, String>(3)?,
        ))
    })?;
    let mut labelled = conn.prepare(
        "SELECT v.imap_path
         FROM message_labels ml
         JOIN folders v ON v.label = ml.label OR (v.role = 'inbox' AND ml.label = ?3)
         WHERE ml.message_id = ?1 AND v.account_id = ?2 AND v.is_synced = 0
         ORDER BY v.role = 'inbox' DESC, v.role = 'sent' DESC, v.imap_path",
    )?;
    let mut found = Vec::new();
    for row in rows {
        let (mut message, role) = row?;
        let current = plan(&message.home);
        if current.is_some_and(|p| p.is_synced) {
            continue;
        }
        let home = match all_mail {
            Some(all_mail) => current.map(|_| all_mail.path.clone()),
            None if role == "archive" => labelled
                .query_map(params![message.message_id, account_id, INBOX_LABEL], |r| r.get(0))?
                .collect::<Result<Vec<String>, _>>()?
                .into_iter()
                .find(|path| plan(path).is_some()),
            None => None,
        };
        if let Some(home) = home {
            message.home = home;
            found.push(message);
        }
    }
    Ok(found)
}

/// Points messages at their new folder, where they are matched when it is downloaded.
fn rehome(
    conn: &Connection,
    account_id: i64,
    plans: &[FolderPlan],
    messages: Vec<Rehomed>,
) -> AppResult<()> {
    let folder_id = |path: &str| -> AppResult<i64> {
        Ok(conn.query_row(
            "SELECT id FROM folders WHERE account_id = ?1 AND imap_path = ?2",
            params![account_id, path],
            |r| r.get(0),
        )?)
    };
    let to_views = plans.iter().any(|p| !p.is_synced);
    for m in messages {
        let home = folder_id(&m.home)?;
        let moved_to = m
            .moved_to
            .as_ref()
            .and_then(|role| plans.iter().find(|p| p.role == *role));
        let shown = match moved_to {
            Some(plan) => folder_id(&plan.path)?,
            None if to_views => m.folder_id,
            None => home,
        };
        conn.execute(
            "UPDATE messages SET remote_folder_id = ?2, imap_uid = NULL, folder_id = ?3
             WHERE id = ?1",
            params![m.message_id, home, shown],
        )?;
        // Otherwise the copy waits until something changes in that folder.
        conn.execute("UPDATE folders SET remote_exists_count = NULL WHERE id = ?1", [home])?;
        if !to_views {
            conn.execute("DELETE FROM message_labels WHERE message_id = ?1", [m.message_id])?;
        } else if moved_to.is_some_and(|p| p.role == "archive") {
            // Archiving means taking this label off.
            conn.execute(
                "INSERT OR IGNORE INTO message_labels (message_id, label) VALUES (?1, ?2)",
                params![m.message_id, INBOX_LABEL],
            )?;
        }
    }
    Ok(())
}

/// Makes the account's folders match the server's.
pub fn reconcile_folders(
    conn: &mut Connection,
    account_id: i64,
    plans: &[FolderPlan],
) -> AppResult<()> {
    let tx = immediate(conn)?;
    let existing: HashMap<String, i64> = {
        let mut stmt = tx.prepare("SELECT imap_path, id FROM folders WHERE account_id = ?1")?;
        let rows = stmt
            .query_map([account_id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        rows
    };
    let rehomed = find_rehomed(&tx, account_id, plans)?;
    for plan in plans {
        tx.execute(
            "INSERT INTO folders (account_id, name, imap_path, role, exists_remote, label, is_synced, id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7,
                MAX(?8, (SELECT COALESCE(MAX(id), 0) + 1 FROM folders)))
             ON CONFLICT(account_id, imap_path) DO UPDATE SET
                name = excluded.name, role = excluded.role, exists_remote = excluded.exists_remote,
                label = excluded.label, is_synced = excluded.is_synced",
            params![
                account_id,
                plan.name,
                plan.path,
                plan.role,
                plan.exists_remote,
                plan.label,
                plan.is_synced,
                min_new_id()
            ],
        )?;
    }
    rehome(&tx, account_id, plans, rehomed)?;
    let wanted: HashSet<&str> = plans.iter().map(|p| p.path.as_str()).collect();
    for (path, id) in &existing {
        if !wanted.contains(path.as_str()) {
            // Messages on their way into this folder still exist where they came from.
            tx.execute(
                "UPDATE messages SET folder_id = remote_folder_id
                 WHERE folder_id = ?1 AND remote_folder_id <> ?1",
                [id],
            )?;
            tx.execute("DELETE FROM folders WHERE id = ?1", [id])?;
        }
    }
    // Folders that used to be downloaded but are label views now: their mail comes from All Mail.
    tx.execute(
        "DELETE FROM messages WHERE remote_folder_id IN
            (SELECT id FROM folders WHERE account_id = ?1 AND is_synced = 0)",
        [account_id],
    )?;
    tx.execute(
        "UPDATE folders SET uid_validity = NULL, highest_modseq = NULL, last_uid = 0,
                remote_exists_count = NULL, synced_at = NULL, unannounced_uid = NULL
         WHERE account_id = ?1 AND is_synced = 0",
        [account_id],
    )?;
    tx.commit()?;
    Ok(())
}

/// Folders whose mail to download, the one receiving new mail first. Drafts are synced separately.
pub fn syncable_folders(conn: &Connection, account_id: i64) -> AppResult<Vec<SyncFolder>> {
    let mut stmt = conn.prepare(
        "SELECT id, imap_path, uid_validity, highest_modseq, last_uid, remote_exists_count,
                CASE WHEN synced_at IS NOT NULL
                     THEN MIN(last_uid, COALESCE(unannounced_uid - 1, last_uid)) END
         FROM folders
         WHERE account_id = ?1 AND exists_remote = 1 AND is_synced = 1 AND role <> 'drafts'
         ORDER BY CASE role
            WHEN 'inbox' THEN 0 WHEN 'sent' THEN 1 WHEN 'archive' THEN 2
            WHEN 'custom' THEN 3 ELSE 4 END, id",
    )?;
    let mut rows = stmt
        .query_map([account_id], |r| {
            Ok(SyncFolder {
                id: r.get(0)?,
                path: r.get(1)?,
                is_primary: false,
                uid_validity: r.get(2)?,
                highest_modseq: r.get::<_, Option<i64>>(3)?.map(|v| v as u64),
                last_uid: r.get(4)?,
                remote_exists: r.get(5)?,
                announce_after: r.get(6)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    if let Some(first) = rows.first_mut() {
        first.is_primary = true;
    }
    Ok(rows)
}

/// The server renumbered the folder, so every stored UID is meaningless: start over.
pub fn reset_folder(conn: &mut Connection, folder_id: i64, uid_validity: Option<u32>) -> AppResult<()> {
    let tx = immediate(conn)?;
    // Messages without a UID, such as those just moved here, are matched by Message-ID instead.
    // Do the same for ones with local changes, so the changes aren't lost.
    tx.execute(
        "UPDATE messages SET imap_uid = NULL
         WHERE remote_folder_id = ?1 AND message_id_header IS NOT NULL
           AND id IN (SELECT message_id FROM pending_changes)",
        [folder_id],
    )?;
    tx.execute("DELETE FROM pending_expunges WHERE folder_id = ?1", [folder_id])?;
    tx.execute("DELETE FROM unusable_drafts WHERE folder_id = ?1", [folder_id])?;
    tx.execute(
        "DELETE FROM messages WHERE remote_folder_id = ?1 AND imap_uid IS NOT NULL",
        [folder_id],
    )?;
    tx.execute(
        "UPDATE folders SET uid_validity = ?2, highest_modseq = NULL, last_uid = 0,
                remote_exists_count = NULL, synced_at = NULL, unannounced_uid = NULL
         WHERE id = ?1",
        params![folder_id, uid_validity],
    )?;
    tx.commit()?;
    Ok(())
}

pub fn local_uids(conn: &Connection, folder_id: i64) -> AppResult<HashSet<u32>> {
    let mut stmt = conn.prepare(
        "SELECT imap_uid FROM messages WHERE remote_folder_id = ?1 AND imap_uid IS NOT NULL",
    )?;
    let uids = stmt
        .query_map([folder_id], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    Ok(uids)
}

/// UIDs of messages that were moved elsewhere by copying, and still have to be deleted here.
pub fn hidden_uids(conn: &Connection, folder_id: i64) -> AppResult<HashSet<u32>> {
    let mut stmt = conn.prepare("SELECT imap_uid FROM pending_expunges WHERE folder_id = ?1")?;
    let uids = stmt
        .query_map([folder_id], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    Ok(uids)
}

pub fn delete_uids(conn: &mut Connection, folder_id: i64, uids: &[u32]) -> AppResult<usize> {
    let mut deleted = 0;
    for chunk in uids.chunks(1000) {
        let tx = immediate(conn)?;
        {
            let mut stmt = tx.prepare_cached(
                "DELETE FROM messages WHERE remote_folder_id = ?1 AND imap_uid = ?2",
            )?;
            for uid in chunk {
                deleted += stmt.execute(params![folder_id, uid])?;
            }
        }
        tx.commit()?;
    }
    Ok(deleted)
}

/// Applies server flags, except where a local change is waiting to be pushed. Returns how many messages actually changed.
pub fn apply_flags(
    conn: &mut Connection,
    folder_id: i64,
    updates: &[(u32, MessageFlags)],
) -> AppResult<usize> {
    let mut changed = 0;
    for chunk in updates.chunks(2000) {
        let tx = immediate(conn)?;
        {
            let mut stmt = tx.prepare_cached(
                "UPDATE messages SET
                    is_read = IIF(id IN (SELECT message_id FROM pending_changes WHERE read_changed),
                                  is_read, ?3),
                    is_starred = IIF(id IN (SELECT message_id FROM pending_changes WHERE star_changed),
                                     is_starred, ?4)
                 WHERE remote_folder_id = ?1 AND imap_uid = ?2
                   AND (is_read <> ?3 OR is_starred <> ?4)",
            )?;
            for (uid, flags) in chunk {
                changed += stmt.execute(params![folder_id, uid, flags.seen, flags.flagged])?;
            }
        }
        tx.commit()?;
    }
    Ok(changed)
}

/// Applies Gmail labels from the server and shows each message where they say it belongs. Returns
/// how many messages actually changed.
pub fn apply_labels(
    conn: &mut Connection,
    folder_id: i64,
    updates: &[(u32, Vec<String>)],
) -> AppResult<usize> {
    let mut changed = 0;
    for chunk in updates.chunks(500) {
        let tx = immediate(conn)?;
        for (uid, labels) in chunk {
            let id: Option<i64> = tx
                .prepare_cached(
                    "SELECT id FROM messages WHERE remote_folder_id = ?1 AND imap_uid = ?2",
                )?
                .query_row(params![folder_id, uid], |r| r.get(0))
                .optional()?;
            if let Some(id) = id {
                let was_moved = is_moved(&tx, id)?;
                if set_labels(&tx, id, labels)? {
                    changed += 1;
                    if !was_moved {
                        place_message(&tx, id)?;
                    }
                }
            }
        }
        tx.commit()?;
    }
    Ok(changed)
}

/// Whether the user has moved or deleted the message and that hasn't been pushed yet.
fn is_moved(conn: &Connection, message_id: i64) -> AppResult<bool> {
    Ok(conn
        .prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM pending_changes p WHERE p.message_id = m.id)
                AND (m.is_deleted
                  OR (f.is_synced AND m.folder_id <> m.remote_folder_id)
                  OR (f.role = 'archive' AND EXISTS
                        (SELECT 1 FROM message_labels ml
                         WHERE ml.message_id = m.id AND ml.label = ?2)))
             FROM messages m JOIN folders f ON f.id = m.folder_id
             WHERE m.id = ?1",
        )?
        .query_row(params![message_id, INBOX_LABEL], |r| r.get(0))?)
}

/// Returns whether anything changed.
fn set_labels(conn: &Connection, message_id: i64, labels: &[String]) -> AppResult<bool> {
    let current: HashSet<String> = conn
        .prepare_cached("SELECT label FROM message_labels WHERE message_id = ?1")?
        .query_map([message_id], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let wanted: HashSet<String> = labels.iter().cloned().collect();
    if current == wanted {
        return Ok(false);
    }
    for label in current.difference(&wanted) {
        conn.prepare_cached("DELETE FROM message_labels WHERE message_id = ?1 AND label = ?2")?
            .execute(params![message_id, label])?;
    }
    for label in wanted.difference(&current) {
        conn.prepare_cached("INSERT INTO message_labels (message_id, label) VALUES (?1, ?2)")?
            .execute(params![message_id, label])?;
    }
    Ok(true)
}

/// Shows a message in the folder it has on the server. A message in Gmail's All Mail is shown in
/// the inbox or in Sent if it is labelled so.
pub fn place_message(conn: &Connection, message_id: i64) -> AppResult<()> {
    conn.prepare_cached(
        "UPDATE messages SET is_deleted = 0, folder_id = COALESCE(
            (SELECT f.id
             FROM folders f
             JOIN folders home ON home.id = messages.remote_folder_id AND home.role = 'archive'
             JOIN message_labels ml ON ml.message_id = messages.id
             WHERE f.account_id = messages.account_id AND f.is_synced = 0
               AND ((f.role = 'inbox' AND ml.label = ?2) OR (f.role = 'sent' AND ml.label = f.label))
             ORDER BY f.role = 'inbox' DESC
             LIMIT 1),
            remote_folder_id)
         WHERE id = ?1 AND remote_folder_id IS NOT NULL",
    )?
    .execute(params![message_id, INBOX_LABEL])?;
    Ok(())
}

/// Copies of a message that were downloaded from several folders become one message in Gmail's
/// All Mail. Only one copy is matched to it, so this hands it what the user changed on the others.
fn merge_copies(conn: &Connection, folder_id: i64) -> AppResult<()> {
    // (copy, message, read changed, starred changed)
    let copies: Vec<(i64, i64, bool, bool)> = conn
        .prepare(
            "SELECT copy.id, MIN(m.id), p.read_changed, p.star_changed
             FROM messages copy
             JOIN pending_changes p ON p.message_id = copy.id
             JOIN messages m ON m.remote_folder_id = copy.remote_folder_id
                AND m.imap_uid IS NOT NULL AND m.message_id_header = copy.message_id_header
                AND m.from_addr = copy.from_addr AND m.subject = copy.subject
             WHERE copy.remote_folder_id = ?1 AND copy.imap_uid IS NULL
               AND EXISTS (SELECT 1 FROM folders f
                           WHERE f.account_id = copy.account_id AND f.is_synced = 0)
             GROUP BY copy.id
             -- Otherwise it isn't clear which message this was a copy of.
             HAVING COUNT(*) = 1",
        )?
        .query_map([folder_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<Result<_, _>>()?;
    for (copy, message, read_changed, star_changed) in copies {
        // A change to the message itself wins.
        let (has_read, has_star): (bool, bool) = conn
            .query_row(
                "SELECT read_changed, star_changed FROM pending_changes WHERE message_id = ?1",
                [message],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
            .unwrap_or_default();
        if read_changed && !has_read {
            conn.execute(
                "UPDATE messages SET is_read = (SELECT is_read FROM messages WHERE id = ?1)
                 WHERE id = ?2",
                [copy, message],
            )?;
            enqueue(conn, message, Change::Read)?;
        }
        if star_changed && !has_star {
            conn.execute(
                "UPDATE messages SET is_starred = (SELECT is_starred FROM messages WHERE id = ?1)
                 WHERE id = ?2",
                [copy, message],
            )?;
            enqueue(conn, message, Change::Star)?;
        }
        if is_moved(conn, copy)? && !is_moved(conn, message)? {
            // Archiving means taking the inbox label off, if there still is one. If the copy was
            // deleted for good, the message only goes to Trash: it was kept in another folder, and
            // this can still be undone.
            let moved = conn.execute(
                "UPDATE messages SET folder_id = target.id
                 FROM (SELECT f.id, f.role FROM messages copy JOIN folders f ON f.id = copy.folder_id
                       WHERE copy.id = ?1) AS target
                 WHERE messages.id = ?2
                   AND (target.role <> 'archive' OR EXISTS
                        (SELECT 1 FROM message_labels ml
                         WHERE ml.message_id = messages.id AND ml.label = ?3))",
                params![copy, message, INBOX_LABEL],
            )?;
            if moved > 0 {
                enqueue(conn, message, Change::Location)?;
            }
        }
    }
    Ok(())
}

pub fn folder_state(
    conn: &Connection,
    folder_id: i64,
) -> AppResult<(Option<u64>, u32, Option<u32>)> {
    Ok(conn.query_row(
        "SELECT highest_modseq, last_uid, remote_exists_count FROM folders WHERE id = ?1",
        [folder_id],
        |r| Ok((r.get::<_, Option<i64>>(0)?.map(|v| v as u64), r.get(1)?, r.get(2)?)),
    )?)
}

/// Records that the folder matches the server as of this state. `remote_exists` is `None` if some
/// messages could not be downloaded, so the next sync looks for them again.
/// What `save_folder_state` saved last.
pub fn save_folder_state(
    conn: &mut Connection,
    folder_id: i64,
    highest_modseq: Option<u64>,
    last_uid: u32,
    remote_exists: Option<u32>,
    unannounced: Option<u32>,
) -> AppResult<()> {
    let tx = immediate(conn)?;
    if remote_exists.is_some() {
        merge_copies(&tx, folder_id)?;
        // No downloaded message matched these: the server's copy, if any, is a new message.
        tx.execute(
            "DELETE FROM messages WHERE remote_folder_id = ?1 AND imap_uid IS NULL",
            [folder_id],
        )?;
    }
    tx.execute(
        "UPDATE folders SET highest_modseq = ?2, last_uid = ?3, remote_exists_count = ?4,
                synced_at = ?5, unannounced_uid = ?6
         WHERE id = ?1",
        params![
            folder_id,
            highest_modseq.map(|v| v as i64),
            last_uid,
            remote_exists,
            chrono::Utc::now().timestamp(),
            unannounced
        ],
    )?;
    tx.commit()?;
    Ok(())
}

/// Stores downloaded messages. Already-known UIDs are ignored, so retries are harmless.
pub fn insert_messages(
    conn: &mut Connection,
    account_id: i64,
    folder_id: i64,
    messages: &[IncomingMessage],
) -> AppResult<usize> {
    let tx = immediate(conn)?;
    let now = chrono::Utc::now().timestamp();
    let is_spam = tx
        .prepare_cached("SELECT 1 FROM folders WHERE id = ?1 AND role = 'spam'")?
        .exists([folder_id])?;
    let mut inserted = 0;
    for m in messages {
        // Drafts aren't synced.
        if is_draft(&m.labels) {
            continue;
        }
        let known = tx
            .prepare_cached("SELECT 1 FROM messages WHERE remote_folder_id = ?1 AND imap_uid = ?2")?
            .exists(params![folder_id, m.uid])?;
        if known {
            continue;
        }
        let p = &m.parsed;
        // A message moved here from another folder keeps its identity. Different messages can
        // share a Message-ID, also on purpose, so the rest must match too. The size includes
        // headers that a sender can't foresee.
        let gmail_thread = m.gmail_thread_id.map(|thread| format!("gm-{thread}"));
        let moved: Option<i64> = tx
            .prepare_cached(
                "UPDATE messages SET
                    imap_uid = ?3,
                    thread_id = COALESCE(?8, thread_id),
                    is_read = IIF(id IN (SELECT message_id FROM pending_changes WHERE read_changed),
                                  is_read, ?4),
                    is_starred = IIF(id IN (SELECT message_id FROM pending_changes WHERE star_changed),
                                     is_starred, ?5)
                 WHERE id = (SELECT id FROM messages
                             WHERE remote_folder_id = ?1 AND imap_uid IS NULL
                               AND message_id_header = ?2 AND from_addr = ?6 AND subject = ?7
                               AND size_bytes = ?9
                             LIMIT 1)
                 RETURNING id",
            )?
            .query_row(
                params![
                    folder_id,
                    p.message_id,
                    m.uid,
                    m.flags.seen,
                    m.flags.flagged,
                    p.from_addr,
                    p.subject,
                    gmail_thread,
                    m.size_bytes
                ],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(id) = moved {
            let was_moved = is_moved(&tx, id)?;
            set_labels(&tx, id, &m.labels)?;
            // Even if the labels are the same: it may still be shown where it used to be stored.
            if !was_moved {
                place_message(&tx, id)?;
            }
            inserted += 1;
            continue;
        }
        let id = next_message_id(&tx)?;
        let thread_id = match gmail_thread {
            Some(thread) => thread,
            None => resolve_thread(&tx, account_id, id, p, !is_spam)?,
        };
        tx.prepare_cached(
            "INSERT INTO messages (
                id, account_id, folder_id, remote_folder_id, imap_uid, message_id_header,
                in_reply_to, references_header, thread_id, from_name, from_addr, to_addrs,
                cc_addrs, subject, snippet, body_text, body_html, date, size_bytes, is_read,
                is_starred, has_attachments, is_partial, needs_index, created_at, reply_to
             ) VALUES (?1, ?2, ?3, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15,
                       ?16, ?17, ?18, ?19, ?20, ?21, ?22, 1, ?23, ?24)",
        )?
        .execute(params![
            id,
            account_id,
            folder_id,
            m.uid,
            p.message_id,
            p.in_reply_to.as_ref().or(p.references.last()),
            (!p.references.is_empty()).then(|| p.references.join(" ")),
            thread_id,
            p.from_name,
            p.from_addr,
            p.to_addrs,
            p.cc_addrs,
            p.subject,
            p.snippet,
            p.body_text,
            p.body_html,
            p.date,
            m.size_bytes,
            m.flags.seen,
            m.flags.flagged,
            p.has_attachments(),
            m.is_partial,
            now,
            p.reply_to
        ])?;
        insert_attachments(&tx, id, p)?;
        if set_labels(&tx, id, &m.labels)? {
            place_message(&tx, id)?;
        }
        inserted += 1;
    }
    tx.commit()?;
    Ok(inserted)
}

/// Of the messages just downloaded, those the user hasn't seen that arrived after `last_uid`.
pub fn unread_after(
    conn: &Connection,
    folder_id: i64,
    last_uid: u32,
    downloaded: &[u32],
) -> AppResult<Vec<i64>> {
    let mut stmt = conn.prepare_cached(
        "SELECT id FROM messages WHERE remote_folder_id = ?1 AND imap_uid = ?2 AND is_read = 0",
    )?;
    let mut ids = Vec::new();
    for uid in downloaded.iter().filter(|uid| **uid > last_uid) {
        ids.extend(stmt.query_row(params![folder_id, uid], |r| r.get::<_, i64>(0)).optional()?);
    }
    Ok(ids)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewMail {
    pub id: i64,
    pub from_name: String,
    pub from_addr: String,
    pub subject: String,
}

/// Those of the messages that are still unread in an inbox, newest first.
pub fn unread_in_inbox(conn: &Connection, ids: &[i64]) -> AppResult<Vec<NewMail>> {
    let mut stmt = conn.prepare_cached(
        "SELECT m.id, m.from_name, m.from_addr, m.subject, m.date
         FROM messages m JOIN folders f ON f.id = m.folder_id
         WHERE m.id = ?1 AND f.role = 'inbox' AND m.is_read = 0 AND m.is_deleted = 0",
    )?;
    let mut found: Vec<(i64, NewMail)> = Vec::new();
    for id in ids {
        let row = stmt.query_row([id], |r| {
            Ok((
                r.get(4)?,
                NewMail {
                    id: r.get(0)?,
                    from_name: r.get(1)?,
                    from_addr: r.get(2)?,
                    subject: r.get(3)?,
                },
            ))
        });
        found.extend(row.optional()?);
    }
    found.sort_by_key(|(date, m)| std::cmp::Reverse((*date, m.id)));
    Ok(found.into_iter().map(|(_, m)| m).collect())
}

fn next_message_id(tx: &Transaction<'_>) -> AppResult<i64> {
    // Seeded demo rows don't use the sequence, hence the MAX.
    Ok(tx
        .prepare_cached(
            "UPDATE message_id_seq
             SET last_id = MAX(last_id, (SELECT COALESCE(MAX(id), 0) FROM messages)) + 1
             RETURNING last_id",
        )?
        .query_row([], |r| r.get(0))?)
}

fn insert_attachments(tx: &Transaction<'_>, message_id: i64, p: &ParsedMessage) -> AppResult<()> {
    let mut stmt = tx.prepare_cached(
        "INSERT INTO attachments
            (message_id, part_index, filename, content_type, size_bytes, content_id, is_inline)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
    )?;
    for a in &p.attachments {
        stmt.execute(params![
            message_id,
            a.part_index,
            a.filename,
            a.content_type,
            a.size_bytes,
            a.content_id,
            a.is_inline
        ])?;
    }
    Ok(())
}

/// Finds the conversation a message belongs to, regardless of the order mail is downloaded in.
///
/// A thread is named after the oldest message its members refer to. A reply downloaded before
/// its parent uses the parent's id; when the parent turns out to belong to an older thread, the
/// replies already filed under it are moved there too. `may_move` is for mail that isn't in Spam:
/// only that moves replies, and it doesn't follow what is in Spam.
fn resolve_thread(
    tx: &Transaction<'_>,
    account_id: i64,
    id: i64,
    p: &ParsedMessage,
    may_move: bool,
) -> AppResult<String> {
    let mut parents: Vec<&String> = p.references.iter().collect();
    if let Some(reply_to) = &p.in_reply_to {
        if !parents.contains(&reply_to) {
            parents.push(reply_to);
        }
    }
    parents.retain(|r| Some(*r) != p.message_id.as_ref());

    let own = match &p.message_id {
        Some(mid) => format!("ref:{mid}"),
        None => format!("msg:{id}"),
    };
    let mut known = None;
    let mut stmt = tx.prepare_cached(
        // Something in Spam may only claim to be that message, or to belong to a conversation.
        "SELECT thread_id FROM messages WHERE account_id = ?1 AND message_id_header = ?2
           AND (NOT ?3 OR folder_id NOT IN (SELECT id FROM folders WHERE role = 'spam'))
         ORDER BY folder_id IN (SELECT id FROM folders WHERE role = 'spam') LIMIT 1",
    )?;
    // Nearest ancestor first: some mailing lists trim the oldest references.
    for parent in parents.iter().rev() {
        known = stmt
            .query_row(params![account_id, parent, may_move], |r| r.get::<_, String>(0))
            .optional()?;
        if known.is_some() {
            break;
        }
    }
    let thread = known.unwrap_or_else(|| match parents.first() {
        Some(oldest) => format!("ref:{oldest}"),
        None => own.clone(),
    });
    if let Some(mid) = p.message_id.as_ref().filter(|_| may_move) {
        join_replies(tx, account_id, id, mid, &thread)?;
    }
    Ok(thread)
}

/// Moves replies that arrived before the message they answer to its conversation.
fn join_replies(
    tx: &Transaction<'_>,
    account_id: i64,
    id: i64,
    message_id: &str,
    thread: &str,
) -> AppResult<()> {
    // The first message with this ID has already moved them. Another could be forged to bring
    // conversations together. Those in Spam haven't moved any.
    let is_first = !tx
        .prepare_cached(
            "SELECT 1 FROM messages
             WHERE account_id = ?1 AND message_id_header = ?2 AND id <> ?3
               AND folder_id NOT IN (SELECT id FROM folders WHERE role = 'spam')",
        )?
        .exists(params![account_id, message_id, id])?;
    if !is_first {
        return Ok(());
    }
    let own = format!("ref:{message_id}");
    if thread != own {
        tx.prepare_cached(
            "UPDATE messages SET thread_id = ?3 WHERE account_id = ?1 AND thread_id = ?2",
        )?
        .execute(params![account_id, own, thread])?;
    }
    // Replies that arrived earlier may know ancestors this message doesn't mention. What those in
    // Spam claim doesn't count.
    tx.prepare_cached(
        "UPDATE messages SET thread_id = ?3
         WHERE account_id = ?1 AND thread_id <> ?3 AND thread_id IN
            (SELECT thread_id FROM messages WHERE account_id = ?1 AND in_reply_to = ?2
               AND folder_id NOT IN (SELECT id FROM folders WHERE role = 'spam'))",
    )?
    .execute(params![account_id, message_id, thread])?;
    Ok(())
}

/// Finds the conversation of a message that the user takes out of Spam, and moves the answers to
/// it there too. Call it before moving the message. As it still may not be what it claims to be,
/// other messages stay where they are.
pub fn leave_spam(tx: &Transaction<'_>, id: i64) -> AppResult<()> {
    let found: Option<(i64, Option<String>, Option<String>, String)> = tx
        .prepare_cached(
            "SELECT account_id, message_id_header, in_reply_to, thread_id FROM messages
             WHERE id = ?1 AND thread_id NOT LIKE 'gm-%'
               AND folder_id IN (SELECT id FROM folders WHERE role = 'spam')",
        )?
        .query_row([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .optional()?;
    let Some((account_id, message_id, in_reply_to, current)) = found else {
        return Ok(());
    };
    let thread_of = |condition: &str, value: &str| -> AppResult<Option<String>> {
        let sql = format!(
            "SELECT thread_id FROM messages WHERE account_id = ?1 AND {condition} = ?2 AND id <> ?3
               AND folder_id NOT IN (SELECT id FROM folders WHERE role = 'spam')
             ORDER BY id LIMIT 1"
        );
        let mut stmt = tx.prepare_cached(&sql)?;
        Ok(stmt.query_row(params![account_id, value, id], |r| r.get(0)).optional()?)
    };
    let own = message_id.as_ref().map(|mid| format!("ref:{mid}"));
    let mut thread = match &in_reply_to {
        Some(parent) => thread_of("message_id_header", parent)?,
        None => None,
    };
    if let (None, Some(mid), true) = (&thread, &message_id, own.as_ref() == Some(&current)) {
        // It names no earlier message, but an answer to it may.
        thread = thread_of("in_reply_to", mid)?;
    }
    let thread = thread.unwrap_or(current);
    tx.prepare_cached("UPDATE messages SET thread_id = ?2 WHERE id = ?1")?
        .execute(params![id, thread])?;

    let (Some(message_id), Some(own)) = (message_id, own) else {
        return Ok(());
    };
    if thread_of("message_id_header", &message_id)?.is_some() {
        // The answers are to that one.
        return Ok(());
    }
    tx.prepare_cached(
        "WITH RECURSIVE answers(id, message_id_header) AS (
            SELECT id, message_id_header FROM messages
            WHERE account_id = ?1 AND in_reply_to = ?2
              AND folder_id NOT IN (SELECT id FROM folders WHERE role = 'spam')
            UNION
            SELECT m.id, m.message_id_header FROM answers a
            JOIN messages m ON m.account_id = ?1 AND m.in_reply_to = a.message_id_header
            WHERE m.folder_id NOT IN (SELECT id FROM folders WHERE role = 'spam')
              -- Otherwise it may answer the other message with that ID.
              AND NOT EXISTS (
                SELECT 1 FROM messages o
                WHERE o.account_id = ?1 AND o.message_id_header = a.message_id_header
                  AND o.id <> a.id
                  AND o.folder_id NOT IN (SELECT id FROM folders WHERE role = 'spam'))
         )
         UPDATE messages SET thread_id = ?4
         WHERE account_id = ?1 AND thread_id NOT LIKE 'gm-%'
           AND (thread_id = ?3 OR id IN (SELECT id FROM answers))",
    )?
    .execute(params![account_id, message_id, own, thread])?;
    Ok(())
}

/// Replaces a partially downloaded message's content with the complete version.
pub fn complete_message(conn: &mut Connection, message_id: i64, p: &ParsedMessage) -> AppResult<()> {
    let tx = immediate(conn)?;
    let updated = tx.execute(
        "UPDATE messages SET body_text = ?2, body_html = ?3, snippet = ?4, has_attachments = ?5,
                is_partial = 0, needs_index = 1
         WHERE id = ?1",
        params![
            message_id,
            p.body_text,
            p.body_html,
            p.snippet,
            p.has_attachments()
        ],
    )?;
    if updated > 0 {
        tx.execute("DELETE FROM attachments WHERE message_id = ?1", [message_id])?;
        insert_attachments(&tx, message_id, p)?;
    }
    tx.commit()?;
    Ok(())
}

pub fn remote_location(conn: &Connection, message_id: i64) -> AppResult<RemoteLocation> {
    conn.query_row(
        "SELECT m.account_id, f.imap_path, f.uid_validity, m.imap_uid
         FROM messages m JOIN folders f ON f.id = m.remote_folder_id
         WHERE m.id = ?1 AND m.imap_uid IS NOT NULL",
        [message_id],
        |r| {
            Ok(RemoteLocation {
                account_id: r.get(0)?,
                folder_path: r.get(1)?,
                uid_validity: r.get(2)?,
                uid: r.get(3)?,
            })
        },
    )
    .optional()?
    .ok_or_else(|| AppError::NotFound("This message is not available on a mail server".to_string()))
}

/// Returns the position within the message, and original filename. Attachment ids can be reused
/// after a sync, so the message and the (sanitized) name the user saw must match too.
pub fn attachment_source(
    conn: &Connection,
    attachment_id: i64,
    message_id: i64,
    shown_name: &str,
) -> AppResult<(i64, String)> {
    conn.query_row(
        "SELECT part_index, filename FROM attachments
         WHERE id = ?1 AND message_id = ?2 AND part_index IS NOT NULL",
        [attachment_id, message_id],
        |r| Ok((r.get(0)?, r.get::<_, String>(1)?)),
    )
    .optional()?
    .filter(|(_, name)| crate::security::sanitize_attachment_filename(name) == shown_name)
    .ok_or_else(|| AppError::NotFound("This attachment has no downloadable content".to_string()))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::db::accounts::{insert_account, AccountConfig};
    use crate::db::{queries, Database};
    use tempfile::TempDir;

    pub(crate) fn account(email: &str) -> AccountConfig {
        AccountConfig {
            id: 0,
            email: email.to_string(),
            display_name: "Test".to_string(),
            provider: "imap".to_string(),
            username: email.to_string(),
            imap_host: "localhost".to_string(),
            imap_port: 993,
            imap_security: "tls".to_string(),
            smtp_host: "localhost".to_string(),
            smtp_port: 465,
            smtp_security: "tls".to_string(),
            auth_type: "password".to_string(),
        }
    }

    pub(crate) fn plan(path: &str, role: &str) -> FolderPlan {
        FolderPlan {
            path: path.to_string(),
            name: path.to_string(),
            role: role.to_string(),
            exists_remote: true,
            label: None,
            is_synced: true,
        }
    }

    fn setup() -> (TempDir, Database, i64, i64) {
        let dir = TempDir::new().unwrap();
        let db = Database::open(&dir.path().join("t.db")).unwrap();
        let mut conn = db.conn().unwrap();
        let account_id = insert_account(&conn, &account("me@example.com")).unwrap();
        reconcile_folders(&mut conn, account_id, &[plan("INBOX", "inbox")]).unwrap();
        let folder_id = syncable_folders(&conn, account_id).unwrap()[0].id;
        drop(conn);
        (dir, db, account_id, folder_id)
    }

    #[test]
    fn accounts_sharing_a_keychain_entry_are_refused() {
        let (_dir, db, _, _) = setup();
        let conn = db.conn().unwrap();
        assert!(insert_account(&conn, &account("Me@Example.com")).is_err());
        insert_account(&conn, &account("jos\u{e9}@example.com")).unwrap();
        assert!(insert_account(&conn, &account("JOS\u{c9}@example.com")).is_err());
    }

    fn message(uid: u32, id: &str, references: &[&str], reply_to: Option<&str>) -> IncomingMessage {
        IncomingMessage {
            uid,
            flags: MessageFlags::default(),
            size_bytes: 10,
            is_partial: false,
            gmail_thread_id: None,
            labels: Vec::new(),
            parsed: ParsedMessage {
                message_id: Some(id.to_string()),
                in_reply_to: reply_to.map(str::to_string),
                references: references.iter().map(|r| r.to_string()).collect(),
                from_addr: "a@example.com".to_string(),
                ..ParsedMessage::default()
            },
        }
    }

    fn thread_count(conn: &Connection) -> i64 {
        conn.query_row("SELECT COUNT(DISTINCT thread_id) FROM messages", [], |r| {
            r.get(0)
        })
        .unwrap()
    }

    #[test]
    fn threads_are_the_same_in_any_download_order() {
        // c -> b -> a, where c only names its direct parent.
        let make = || {
            vec![
                message(1, "<a>", &[], None),
                message(2, "<b>", &["<a>"], Some("<a>")),
                message(3, "<c>", &[], Some("<b>")),
            ]
        };
        for order in [[0, 1, 2], [2, 1, 0], [2, 0, 1], [1, 2, 0], [0, 2, 1], [1, 0, 2]] {
            let (_dir, db, account_id, folder_id) = setup();
            let mut conn = db.conn().unwrap();
            for idx in order {
                let mut all = make();
                let m = all.swap_remove(idx);
                insert_messages(&mut conn, account_id, folder_id, &[m]).unwrap();
            }
            assert_eq!(thread_count(&conn), 1, "order {order:?}");
        }
    }

    #[test]
    fn late_work_for_a_removed_account_cannot_reach_its_replacement() {
        let (_dir, db, old_account, old_folder) = setup();
        let mut conn = db.conn().unwrap();
        crate::db::accounts::delete_account(&conn, old_account).unwrap();
        let new_account = insert_account(&conn, &account("me@example.com")).unwrap();
        reconcile_folders(&mut conn, new_account, &[plan("INBOX", "inbox")]).unwrap();
        let new_folder = syncable_folders(&conn, new_account).unwrap()[0].id;
        assert_ne!(old_account, new_account);
        assert_ne!(old_folder, new_folder);

        let late = [message(1, "<a>", &[], None)];
        assert!(insert_messages(&mut conn, old_account, old_folder, &late).is_err());
        assert!(reconcile_folders(&mut conn, old_account, &[plan("X", "custom")]).is_err());
        assert!(local_uids(&conn, new_folder).unwrap().is_empty());
    }

    #[test]
    fn a_late_parent_joins_replies_that_know_older_ancestors() {
        for order in [[0, 1], [1, 0]] {
            let (_dir, db, account_id, folder_id) = setup();
            let mut conn = db.conn().unwrap();
            for idx in order {
                let mut both = vec![
                    message(1, "<c>", &["<b>"], None),
                    message(2, "<d>", &["<a>", "<b>", "<c>"], None),
                ];
                let m = both.swap_remove(idx);
                insert_messages(&mut conn, account_id, folder_id, &[m]).unwrap();
            }
            assert_eq!(thread_count(&conn), 1, "order {order:?}");
        }
    }

    fn folder_by_path(conn: &Connection, path: &str) -> i64 {
        conn.query_row("SELECT id FROM folders WHERE imap_path = ?1", [path], |r| r.get(0))
            .unwrap()
    }

    fn row(conn: &Connection, id: i64) -> Option<(Option<u32>, bool, bool)> {
        conn.query_row(
            "SELECT imap_uid, is_read, is_starred FROM messages WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .unwrap()
    }

    #[test]
    fn messages_without_a_uid_wait_for_a_matching_download() {
        let (_dir, db, account_id, folder_id) = setup();
        let mut conn = db.conn().unwrap();
        insert_messages(&mut conn, account_id, folder_id, &[message(1, "<a>", &[], None)]).unwrap();
        let id: i64 = conn.query_row("SELECT id FROM messages", [], |r| r.get(0)).unwrap();
        queries::set_messages_read(&mut conn, &[id], true).unwrap();

        // Renumbering keeps messages with local changes, even if a download fails.
        reset_folder(&mut conn, folder_id, Some(2)).unwrap();
        save_folder_state(&mut conn, folder_id, None, 9, None, None).unwrap();
        assert_eq!(row(&conn, id), Some((None, true, false)));

        // Another message with the same Message-ID is not it.
        let mut other = message(7, "<a>", &[], None);
        other.parsed.subject = "other".to_string();
        let mut same = message(8, "<a>", &[], None);
        same.flags.flagged = true;
        insert_messages(&mut conn, account_id, folder_id, &[other, same]).unwrap();
        // The server's star arrives; the local read change stays queued and wins.
        assert_eq!(row(&conn, id), Some((Some(8), true, true)));
        apply_flags(&mut conn, folder_id, &[(8, MessageFlags::default())]).unwrap();
        assert_eq!(row(&conn, id), Some((Some(8), true, false)));

        // One that isn't on the server is removed once everything has been downloaded.
        reset_folder(&mut conn, folder_id, Some(3)).unwrap();
        save_folder_state(&mut conn, folder_id, None, 9, Some(0), None).unwrap();
        assert_eq!(row(&conn, id), None);
    }

    #[test]
    fn a_forged_copy_does_not_replace_a_moved_message() {
        let (_dir, db, account_id, folder_id) = setup();
        let mut conn = db.conn().unwrap();
        insert_messages(&mut conn, account_id, folder_id, &[message(1, "<a>", &[], None)]).unwrap();
        let id: i64 = conn.query_row("SELECT id FROM messages", [], |r| r.get(0)).unwrap();
        conn.execute("UPDATE messages SET imap_uid = NULL", []).unwrap();
        let mut forged = message(2, "<a>", &[], None);
        forged.size_bytes = 11;
        insert_messages(&mut conn, account_id, folder_id, &[forged]).unwrap();
        assert_eq!(row(&conn, id).unwrap().0, None);
        insert_messages(&mut conn, account_id, folder_id, &[message(3, "<a>", &[], None)]).unwrap();
        assert_eq!(row(&conn, id).unwrap().0, Some(3));
    }

    #[test]
    fn forged_messages_do_not_bring_conversations_together() {
        let (_dir, db, account_id, _) = setup();
        let mut conn = db.conn().unwrap();
        let plans = [plan("INBOX", "inbox"), plan("Junk", "spam"), plan("Archive", "archive")];
        reconcile_folders(&mut conn, account_id, &plans).unwrap();
        let (inbox, junk) = (folder_by_path(&conn, "INBOX"), folder_by_path(&conn, "Junk"));
        let real = [
            message(1, "<a>", &[], None),
            message(2, "<b>", &[], None),
            message(3, "<c>", &["<b>"], Some("<b>")),
            // Its parent <x> hasn't arrived.
            message(4, "<d>", &["<x>"], Some("<x>")),
        ];
        insert_messages(&mut conn, account_id, inbox, &real).unwrap();
        assert_eq!(thread_count(&conn), 3);
        // Claims to be <b>, in reply to <a>.
        let forged = message(5, "<b>", &["<a>"], Some("<a>"));
        insert_messages(&mut conn, account_id, inbox, &[forged]).unwrap();
        let forged = message(1, "<x>", &["<a>"], Some("<a>"));
        insert_messages(&mut conn, account_id, junk, &[forged]).unwrap();
        assert_eq!(thread_count(&conn), 3);

        // Unless the user takes it out of Spam: then <d> belongs to <a> too.
        let sql = "SELECT id FROM messages WHERE folder_id = ?1";
        let id: i64 = conn.query_row(sql, [junk], |r| r.get(0)).unwrap();
        queries::archive_messages(&mut conn, &[id]).unwrap();
        assert_eq!(thread_count(&conn), 2);

        // A tab of <d> still has the old conversation.
        let sql = "SELECT id FROM messages WHERE message_id_header = '<d>'";
        let id: i64 = conn.query_row(sql, [], |r| r.get(0)).unwrap();
        let shown = queries::get_thread_messages(&conn, account_id, "ref:<x>", id).unwrap();
        assert_eq!(shown.len(), 4);
    }

    #[test]
    fn replies_in_spam_do_not_move_conversations() {
        let (_dir, db, account_id, _) = setup();
        let mut conn = db.conn().unwrap();
        let plans = [plan("INBOX", "inbox"), plan("Junk", "spam"), plan("Archive", "archive")];
        reconcile_folders(&mut conn, account_id, &plans).unwrap();
        let (inbox, junk) = (folder_by_path(&conn, "INBOX"), folder_by_path(&conn, "Junk"));
        let mut insert = |folder, m| {
            insert_messages(&mut conn, account_id, folder, &[m]).unwrap();
        };
        insert(inbox, message(1, "<a>", &[], None));
        // Replies to itself, within the conversation of <a>.
        insert(junk, message(1, "<b>", &["<a>"], Some("<b>")));
        // Belongs to <c>, but says otherwise.
        insert(junk, message(2, "<d>", &["<a>"], Some("<c>")));
        insert(inbox, message(2, "<b>", &[], None));
        insert(inbox, message(3, "<c>", &[], None));
        insert(inbox, message(4, "<e>", &["<b>"], Some("<b>")));
        let thread = |conn: &Connection, folder: i64, id: &str| -> String {
            let sql = "SELECT thread_id FROM messages WHERE folder_id = ?1 AND message_id_header = ?2";
            conn.query_row(sql, params![folder, id], |r| r.get(0)).unwrap()
        };
        assert_eq!(thread(&conn, inbox, "<a>"), "ref:<a>");
        assert_eq!(thread(&conn, inbox, "<b>"), "ref:<b>");
        assert_eq!(thread(&conn, inbox, "<c>"), "ref:<c>");
        assert_eq!(thread(&conn, inbox, "<e>"), "ref:<b>");

        let sql = "SELECT id FROM messages WHERE message_id_header = '<d>'";
        let id: i64 = conn.query_row(sql, [], |r| r.get(0)).unwrap();
        queries::archive_messages(&mut conn, &[id]).unwrap();
        assert_eq!(thread(&conn, folder_by_path(&conn, "Archive"), "<d>"), "ref:<c>");
        assert_eq!(thread(&conn, inbox, "<a>"), "ref:<a>");
    }

    #[test]
    fn answers_to_spam_do_not_move_conversations() {
        let (_dir, db, account_id, _) = setup();
        let mut conn = db.conn().unwrap();
        let plans = [plan("INBOX", "inbox"), plan("Junk", "spam"), plan("Archive", "archive")];
        reconcile_folders(&mut conn, account_id, &plans).unwrap();
        let (inbox, junk) = (folder_by_path(&conn, "INBOX"), folder_by_path(&conn, "Junk"));
        let mut insert = |folder, m| {
            insert_messages(&mut conn, account_id, folder, &[m]).unwrap();
        };
        insert(inbox, message(1, "<a>", &[], None));
        insert(junk, message(1, "<c>", &["<a>"], Some("<b>")));
        // Answers to <c>: one names <a> as well, one doesn't. The third answers an answer.
        insert(inbox, message(2, "<d>", &["<a>", "<c>"], Some("<c>")));
        insert(inbox, message(3, "<e>", &["<c>"], Some("<c>")));
        insert(inbox, message(4, "<f>", &["<a>", "<c>", "<d>"], Some("<d>")));
        insert(inbox, message(5, "<b>", &[], None));
        // Another conversation, and an answer to <c> that claims an ID from it.
        insert(inbox, message(7, "<x>", &[], None));
        insert(inbox, message(8, "<y>", &["<x>"], Some("<x>")));
        insert(inbox, message(9, "<z>", &["<x>", "<y>"], Some("<y>")));
        insert(inbox, message(10, "<y>", &["<a>", "<c>"], Some("<c>")));
        // Names nothing, but its answer does.
        insert(junk, message(2, "<g>", &[], None));
        insert(inbox, message(6, "<h>", &["<a>", "<g>"], Some("<g>")));
        let thread = |conn: &Connection, id: &str| -> String {
            let sql = "SELECT thread_id FROM messages WHERE message_id_header = ?1";
            conn.query_row(sql, [id], |r| r.get(0)).unwrap()
        };
        assert_eq!(thread(&conn, "<b>"), "ref:<b>");
        assert_eq!(thread(&conn, "<e>"), "ref:<c>");

        for id in ["<c>", "<g>"] {
            let sql = "SELECT id FROM messages WHERE message_id_header = ?1";
            let id: i64 = conn.query_row(sql, [id], |r| r.get(0)).unwrap();
            queries::archive_messages(&mut conn, &[id]).unwrap();
        }
        for id in ["<b>", "<c>", "<d>", "<e>", "<f>"] {
            assert_eq!(thread(&conn, id), "ref:<b>", "{id}");
        }
        for id in ["<a>", "<g>", "<h>"] {
            assert_eq!(thread(&conn, id), "ref:<a>", "{id}");
        }
        assert_eq!(thread(&conn, "<x>"), "ref:<x>");
        assert_eq!(thread(&conn, "<z>"), "ref:<x>");
    }

    #[test]
    fn junk_shows_up_only_in_its_own_folder() {
        use crate::db::queries::{hydrate_search_results, LiveSearchFilters};
        let (_dir, db, account_id, _) = setup();
        let mut conn = db.conn().unwrap();
        let plans = [plan("INBOX", "inbox"), plan("Junk", "spam"), plan("Sent", "sent")];
        reconcile_folders(&mut conn, account_id, &plans).unwrap();
        let folder = |path| folder_by_path(&conn, path);
        let (inbox, junk, sent) = (folder("INBOX"), folder("Junk"), folder("Sent"));
        let from = |uid, addr: &str| {
            let mut m = message(uid, &format!("<{addr}{uid}>"), &["<a>"], Some("<a>"));
            m.parsed.from_addr = addr.to_string();
            m
        };
        let mut reply = from(1, "me@example.com");
        reply.parsed.to_addrs = "Sam <Sam@example.com>".to_string();
        insert_messages(&mut conn, account_id, sent, &[reply]).unwrap();
        let mail = [from(1, "sam@example.com"), from(2, "sam@examp1e.com"), from(3, "sam@examp1e.com")];
        insert_messages(&mut conn, account_id, inbox, &mail).unwrap();
        insert_messages(&mut conn, account_id, junk, &[from(1, "sam@junk.example")]).unwrap();

        let suggested = queries::autocomplete_addresses(&conn, "sam", 8).unwrap();
        let emails: Vec<_> = suggested.iter().map(|s| s.email.as_str()).collect();
        assert_eq!(emails, ["sam@example.com", "sam@examp1e.com"]);

        let id = |folder: i64| -> i64 {
            let sql = "SELECT id FROM messages WHERE folder_id = ?1 LIMIT 1";
            conn.query_row(sql, [folder], |r| r.get(0)).unwrap()
        };
        let shown = |opened| {
            queries::get_thread_messages(&conn, account_id, "ref:<a>", opened).unwrap().len()
        };
        assert_eq!(shown(id(inbox)), 4);
        assert_eq!(shown(id(junk)), 5);

        let all: Vec<(i64, Option<String>)> = (1..=10).map(|id| (id, None)).collect();
        for threaded in [false, true] {
            for hits in [None, Some(all.as_slice())] {
                let count = |folder_id| {
                    let filters = LiveSearchFilters { folder_id, ..Default::default() };
                    let page = hydrate_search_results(&conn, hits, &filters, &[], threaded, 50).unwrap();
                    page.items.iter().map(|m| m.thread_count).sum::<i64>()
                };
                assert_eq!(count(None), 4);
                assert_eq!(count(Some(junk)), 1);
            }
        }
    }

    #[test]
    fn long_conversations_are_shown_in_part() {
        let (_dir, db, account_id, folder_id) = setup();
        let mut conn = db.conn().unwrap();
        let many: Vec<_> = (1..=150)
            .map(|uid| {
                let mut m = message(uid, &format!("<{uid}>"), &["<a>"], None);
                m.parsed.date = i64::from(uid);
                m
            })
            .collect();
        insert_messages(&mut conn, account_id, folder_id, &many).unwrap();
        let first: i64 = conn.query_row("SELECT MIN(id) FROM messages", [], |r| r.get(0)).unwrap();
        let shown = queries::get_thread_messages(&conn, account_id, "ref:<a>", first).unwrap();
        assert_eq!(shown.len(), 100);
        assert_eq!((shown[0].date, shown[1].date, shown[99].date), (1, 52, 150));
    }

    #[test]
    fn text_of_removed_accounts_leaves_the_disk() {
        use crate::search::indexer::{drain_all_pending, drop_deleted_text, purge_deleted};
        let (dir, db, account_id, folder_id) = setup();
        let search = crate::search::SearchEngine::open(&dir.path().join("index")).unwrap();
        let on_disk = |word: &str| {
            let files = [dir.path().to_path_buf(), dir.path().join("index")]
                .into_iter()
                .flat_map(|d| std::fs::read_dir(d).unwrap())
                .map(|entry| entry.unwrap().path())
                .filter(|path| path.is_file());
            files.fold(0, |found, path| {
                let bytes = std::fs::read(path).unwrap_or_default();
                found + usize::from(bytes.windows(word.len()).any(|w| w == word.as_bytes()))
            })
        };
        let secret = |uid, word: &str| {
            let mut m = message(uid, &format!("<{uid}>"), &[], None);
            m.parsed.body_text = format!("{word} {}", "text ".repeat(2000));
            m
        };
        let mail = [secret(1, "xylophone"), secret(2, "marzipan")];
        insert_messages(&mut db.conn().unwrap(), account_id, folder_id, &mail).unwrap();
        drain_all_pending(&db, &search).unwrap();
        assert!(on_disk("xylophone") > 1 && on_disk("marzipan") > 1);

        delete_uids(&mut db.conn().unwrap(), folder_id, &[1]).unwrap();
        purge_deleted(&db, &search).unwrap();
        db.clear_log().unwrap();
        assert_eq!(on_disk("xylophone"), 0);
        assert!(on_disk("marzipan") > 1);

        crate::db::accounts::delete_account(&db.conn().unwrap(), account_id).unwrap();
        purge_deleted(&db, &search).unwrap();
        drop_deleted_text(&search, true).unwrap();
        {
            // Something that is still being read keeps the log in use.
            let reader = db.conn().unwrap();
            let tx = reader.unchecked_transaction().unwrap();
            tx.query_row("SELECT COUNT(*) FROM messages", [], |_| Ok(())).unwrap();
            assert!(db.clear_log().is_err());
            assert!(db.is_log_unclean());
        }
        // One attempt at a time, or an earlier success could hide a later failure.
        let earlier = db.is_log_unclean.lock().unwrap();
        let later = std::thread::spawn({
            let db = db.clone();
            move || db.clear_log()
        });
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert!(!later.is_finished());
        drop(earlier);
        later.join().unwrap().unwrap();
        db.clear_log().unwrap();
        assert!(!db.is_log_unclean());
        assert_eq!(on_disk("marzipan"), 0);
        assert_eq!(search.reader.searcher().num_docs(), 0);
    }

    #[test]
    fn discarded_uploads_are_deleted_even_if_they_cannot_be_edited() {
        use crate::db::draft_sync;
        let (_dir, db, account_id, folder_id) = setup();
        let mut conn = db.conn().unwrap();
        conn.execute(
            "INSERT INTO discarded_uploads (account_id, message_id_header) VALUES (?1, '<a@b.c>')",
            [account_id],
        )
        .unwrap();
        // More nested messages than are read.
        let nested = "Content-Type: message/rfc822\r\n\r\n".repeat(1000);
        let raw = format!("Message-ID: <a@b.c>\r\nX-Acutis-Upload: <a@b.c>\r\n{nested}");
        assert!(crate::sync::mime::parse_draft(raw.as_bytes(), None).is_err());
        let id = crate::sync::mime::find_upload_id(raw.as_bytes());
        assert_eq!(id.as_deref(), Some("<a@b.c>"));
        for uid in [1, 2] {
            // The second is only a copy of it.
            draft_sync::mark_unusable(&mut conn, account_id, folder_id, uid, id.as_deref()).unwrap();
        }
        let expunged: Vec<u32> = conn
            .prepare("SELECT imap_uid FROM pending_expunges")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(expunged, [1]);
        assert!(draft_sync::unusable_uids(&conn, folder_id).unwrap().into_iter().eq([2]));
    }

    #[test]
    fn looking_up_moved_messages_uses_an_index() {
        let (_dir, db, ..) = setup();
        let plan: String = db
            .conn()
            .unwrap()
            .query_row(
                "EXPLAIN QUERY PLAN SELECT id FROM messages
                 WHERE remote_folder_id = ?1 AND imap_uid IS NULL AND message_id_header = ?2
                   AND from_addr = ?3 AND subject = ?4 LIMIT 1",
                params![1, "a", "b", "c"],
                |r| r.get(3),
            )
            .unwrap();
        assert!(plan.contains("idx_messages_unassigned_uid"), "{plan}");
    }

    #[test]
    fn copied_originals_are_hidden_until_deleted() {
        use crate::db::pending;
        let (_dir, db, account_id, _) = setup();
        let mut conn = db.conn().unwrap();
        let plans = [plan("INBOX", "inbox"), plan("Archive", "archive")];
        reconcile_folders(&mut conn, account_id, &plans).unwrap();
        let (inbox, archive) = (folder_by_path(&conn, "INBOX"), folder_by_path(&conn, "Archive"));
        insert_messages(&mut conn, account_id, inbox, &[message(1, "<a>", &[], None)]).unwrap();
        let id: i64 = conn.query_row("SELECT id FROM messages", [], |r| r.get(0)).unwrap();
        queries::archive_messages(&mut conn, &[id]).unwrap();
        let changes = pending::load(&conn, account_id, true).unwrap();
        pending::finish_move(&mut conn, &changes, archive, None, &[], true).unwrap();

        // The copy is never repeated; only deleting the original is.
        assert!(pending::load(&conn, account_id, true).unwrap().is_empty());
        assert_eq!(pending::accounts_with_changes(&conn).unwrap(), [account_id]);
        for _ in 0..pending::MAX_ATTEMPTS {
            assert_eq!(pending::expunges(&conn, account_id, true).unwrap(), [(inbox, 1)]);
            assert!(hidden_uids(&conn, inbox).unwrap().contains(&1));
            pending::refuse_expunges(&mut conn, inbox, &[1]).unwrap();
        }
        // After too many refusals the original is shown again.
        assert!(hidden_uids(&conn, inbox).unwrap().is_empty());
    }

    #[test]
    fn attachments_are_found_only_as_shown() {
        let (_dir, db, account_id, folder_id) = setup();
        let mut conn = db.conn().unwrap();
        insert_messages(&mut conn, account_id, folder_id, &[message(1, "<a>", &[], None)]).unwrap();
        let id: i64 = conn
            .query_row("SELECT id FROM messages", [], |r| r.get(0))
            .unwrap();
        conn.execute(
            "INSERT INTO attachments (id, message_id, filename, content_type, size_bytes,
                is_inline, part_index) VALUES (5, ?1, 'a.pdf', 'application/pdf', 1, 0, 2)",
            [id],
        )
        .unwrap();
        assert_eq!(attachment_source(&conn, 5, id, "a.pdf").unwrap().0, 2);
        assert!(attachment_source(&conn, 5, id + 1, "a.pdf").is_err());
        assert!(attachment_source(&conn, 5, id, "b.pdf").is_err());
    }

    #[test]
    fn unrelated_messages_are_not_threaded() {
        let (_dir, db, account_id, folder_id) = setup();
        let mut conn = db.conn().unwrap();
        let mut anonymous = message(3, "", &[], None);
        anonymous.parsed.message_id = None;
        let mut anonymous2 = message(4, "", &[], None);
        anonymous2.parsed.message_id = None;
        insert_messages(
            &mut conn,
            account_id,
            folder_id,
            &[
                message(1, "<a>", &[], None),
                message(2, "<b>", &[], None),
                anonymous,
                anonymous2,
            ],
        )
        .unwrap();
        assert_eq!(thread_count(&conn), 4);
    }

    #[test]
    fn inserts_are_idempotent_and_ids_are_never_reused() {
        let (_dir, db, account_id, folder_id) = setup();
        let mut conn = db.conn().unwrap();
        let batch = [message(1, "<a>", &[], None), message(2, "<b>", &[], None)];
        assert_eq!(insert_messages(&mut conn, account_id, folder_id, &batch).unwrap(), 2);
        assert_eq!(insert_messages(&mut conn, account_id, folder_id, &batch).unwrap(), 0);

        let max = |c: &Connection| -> i64 {
            c.query_row("SELECT MAX(id) FROM messages", [], |r| r.get(0)).unwrap()
        };
        let before = max(&conn);
        delete_uids(&mut conn, folder_id, &[2]).unwrap();
        insert_messages(&mut conn, account_id, folder_id, &[message(3, "<c>", &[], None)]).unwrap();
        assert!(max(&conn) > before);
    }

    #[test]
    fn removing_an_account_queues_its_mail_for_index_removal() {
        let (_dir, db, account_id, folder_id) = setup();
        let mut conn = db.conn().unwrap();
        insert_messages(&mut conn, account_id, folder_id, &[message(1, "<a>", &[], None)]).unwrap();
        let email = crate::db::accounts::delete_account(&conn, account_id).unwrap();
        assert_eq!(email.as_deref(), Some("me@example.com"));
        let (messages, queued): (i64, i64) = conn
            .query_row(
                "SELECT (SELECT COUNT(*) FROM messages), (SELECT COUNT(*) FROM index_deletions)",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((messages, queued), (0, 1));
    }

    #[test]
    fn folders_removed_on_the_server_are_removed_locally() {
        let (_dir, db, account_id, folder_id) = setup();
        let mut conn = db.conn().unwrap();
        reconcile_folders(
            &mut conn,
            account_id,
            &[plan("INBOX", "inbox"), plan("Old", "custom")],
        )
        .unwrap();
        reconcile_folders(&mut conn, account_id, &[plan("INBOX", "inbox")]).unwrap();
        let folders = syncable_folders(&conn, account_id).unwrap();
        assert_eq!(folders.len(), 1);
        assert_eq!(folders[0].id, folder_id, "surviving folders keep their id");
    }
}
