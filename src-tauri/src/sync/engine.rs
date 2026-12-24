//! Makes local folders match the server.
//!
//! Work is done in bounded slices so a large first download never delays new inbox mail: each
//! round visits every folder, inbox first, and downloads only the newest missing messages.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use super::drafts::{self, DraftUse};
use super::folders::{plan_folders, plan_gmail_folders};
use super::imap::{FetchedMessage, ImapConnection};
use super::mime::parse_message;
use super::push::push_changes;
use crate::db::sync_store::{self, IncomingMessage, SyncFolder};
use crate::db::Database;
use crate::error::{blocking, AppError, AppResult};

/// Messages larger than this are stored from their first part and completed when opened.
const PARTIAL_THRESHOLD: u32 = 512 * 1024;
const BATCH_MESSAGES: usize = 50;
const BATCH_BYTES: u64 = 4 * 1024 * 1024;
const SIZE_CHUNK: usize = 500;

/// Receives progress: called after each change to local mail.
pub trait Progress: Send + Sync {
    /// `remaining` is how many messages are still to be downloaded in this folder.
    fn mail_changed(&self, remaining: usize);
    /// Unread messages arrived since the last sync. They may not be in the inbox.
    fn mail_arrived(&self, _message_ids: Vec<i64>) {}
    /// Drafts being edited or sent, kept up to date.
    fn drafts_in_use(&self) -> Arc<Mutex<DraftUse>> {
        Arc::default()
    }
}

/// Refreshes the folder list from the server.
pub async fn sync_folder_list(
    conn: &mut ImapConnection,
    db: &Database,
    account_id: i64,
) -> AppResult<()> {
    let mailboxes = conn.list_mailboxes().await?;
    // Every server has an inbox. Without one the listing is broken, and acting on it would
    // delete local folders.
    if !mailboxes
        .iter()
        .any(|m| m.path.eq_ignore_ascii_case("INBOX"))
    {
        return Err(AppError::Protocol(
            "the server did not list an inbox".to_string(),
        ));
    }
    let gmail_plans = if conn.caps.gmail {
        plan_gmail_folders(&mailboxes)
    } else {
        None
    };
    let plans = gmail_plans.unwrap_or_else(|| plan_folders(&mailboxes));
    let db = db.clone();
    blocking(move || {
        let mut conn = db.conn()?;
        sync_store::reconcile_folders(&mut conn, account_id, &plans)
    })
    .await
}

/// Syncs every folder, downloading at most `budget` new messages from each. Local changes made
/// meanwhile are sent between folders. Returns `true` if there is more to download.
pub async fn sync_round(
    conn: &mut ImapConnection,
    db: &Database,
    account_id: i64,
    budget: usize,
    progress: &dyn Progress,
) -> AppResult<bool> {
    let mut more = false;
    let mut changed = push_changes(conn, db, account_id, true).await?;
    for folder in load_folders(db, account_id).await? {
        changed.extend(push_changes(conn, db, account_id, false).await?);
        // Loads the folder again, as pushing may have updated it.
        let only = HashSet::from([folder.id]);
        more |= sync_only(conn, db, account_id, &only, budget, progress).await?;
        changed.remove(&folder.id);
    }
    more |= sync_drafts(conn, db, account_id, budget, progress).await?;
    changed.extend(push_changes(conn, db, account_id, false).await?);
    more |= sync_only(conn, db, account_id, &changed, budget, progress).await?;
    Ok(more)
}

/// Syncs drafts both ways. As with folders, a refusal must not block the rest.
async fn sync_drafts(
    conn: &mut ImapConnection,
    db: &Database,
    account_id: i64,
    budget: usize,
    progress: &dyn Progress,
) -> AppResult<bool> {
    let in_use = progress.drafts_in_use();
    let more = match drafts::pull(conn, db, account_id, budget, in_use).await {
        Ok(pulled) => {
            if pulled.changed {
                progress.mail_changed(0);
            }
            pulled.more
        }
        Err(AppError::Protocol(e)) => {
            tracing::warn!(error = %e, "skipping drafts");
            return Ok(false);
        }
        Err(e) => return Err(e),
    };
    drafts::push(conn, db, account_id, true).await?;
    Ok(more)
}

/// Sends local changes, then refreshes only the folders involved.
pub async fn push_local(
    conn: &mut ImapConnection,
    db: &Database,
    account_id: i64,
    budget: usize,
    progress: &dyn Progress,
) -> AppResult<()> {
    let mut touched = push_changes(conn, db, account_id, false).await?;
    if drafts::push(conn, db, account_id, false).await? {
        touched.extend(push_changes(conn, db, account_id, false).await?);
    }
    sync_only(conn, db, account_id, &touched, budget, progress).await?;
    Ok(())
}

/// Like `sync_round`, but only for the given folders.
pub async fn sync_only(
    conn: &mut ImapConnection,
    db: &Database,
    account_id: i64,
    folder_ids: &HashSet<i64>,
    budget: usize,
    progress: &dyn Progress,
) -> AppResult<bool> {
    let mut more = false;
    if folder_ids.is_empty() {
        return Ok(more);
    }
    for folder in load_folders(db, account_id).await? {
        if folder_ids.contains(&folder.id) {
            more |= sync_or_skip(conn, db, account_id, &folder, budget, progress).await?;
        }
    }
    Ok(more)
}

async fn load_folders(db: &Database, account_id: i64) -> AppResult<Vec<SyncFolder>> {
    let db = db.clone();
    blocking(move || sync_store::syncable_folders(&*db.conn()?, account_id)).await
}

/// One broken or forbidden folder must not block the others.
async fn sync_or_skip(
    conn: &mut ImapConnection,
    db: &Database,
    account_id: i64,
    folder: &SyncFolder,
    budget: usize,
    progress: &dyn Progress,
) -> AppResult<bool> {
    match sync_folder(conn, db, account_id, folder, budget, progress).await {
        Err(AppError::Protocol(e)) if !folder.is_primary => {
            tracing::warn!(folder_id = folder.id, error = %e, "skipping folder");
            Ok(false)
        }
        other => other,
    }
}

async fn sync_folder(
    conn: &mut ImapConnection,
    db: &Database,
    account_id: i64,
    folder: &SyncFolder,
    budget: usize,
    progress: &dyn Progress,
) -> AppResult<bool> {
    let folder_id = folder.id;
    let mailbox = conn.select(&folder.path).await?;
    let mut complete_state = folder.remote_exists.zip(Some(folder.last_uid));
    let mut known_modseq = folder.highest_modseq;
    // Mail after this is new. Only the folder that receives new mail is announced.
    let mut announce_after = folder.announce_after.filter(|_| folder.is_primary);

    if mailbox.uid_validity != folder.uid_validity {
        let db = db.clone();
        let uid_validity = mailbox.uid_validity;
        blocking(move || sync_store::reset_folder(&mut *db.conn()?, folder_id, uid_validity))
            .await?;
        complete_state = None;
        known_modseq = None;
        announce_after = None;
        if folder.uid_validity.is_some() {
            progress.mail_changed(0);
        }
    }

    let last_uid = mailbox.uid_next.map_or(0, |n| n.saturating_sub(1));
    // Without CONDSTORE there is no cheap way to know whether flags changed.
    let unchanged = complete_state == Some((mailbox.exists, last_uid))
        && mailbox.uid_next.is_some()
        && mailbox.highest_modseq.is_some()
        && mailbox.highest_modseq == known_modseq;
    if unchanged {
        return Ok(false);
    }

    let mut remote: HashSet<u32> = if mailbox.exists == 0 {
        HashSet::new()
    } else {
        // Gmail keeps drafts in All Mail too.
        let criteria = if conn.caps.gmail {
            "UNDELETED UNDRAFT"
        } else {
            "UNDELETED"
        };
        conn.uid_search(criteria).await?.into_iter().collect()
    };
    let (local, hidden) = {
        let db = db.clone();
        blocking(move || {
            let conn = db.conn()?;
            Ok((
                sync_store::local_uids(&conn, folder_id)?,
                sync_store::hidden_uids(&conn, folder_id)?,
            ))
        })
        .await?
    };
    remote.retain(|uid| !hidden.contains(uid));

    let gone: Vec<u32> = local.difference(&remote).copied().collect();
    if !gone.is_empty() {
        let db = db.clone();
        blocking(move || sync_store::delete_uids(&mut *db.conn()?, folder_id, &gone)).await?;
        progress.mail_changed(0);
    }

    // Newest first, so recent mail is usable long before a big mailbox finishes.
    let mut missing: Vec<u32> = remote.difference(&local).copied().collect();
    missing.sort_unstable_by(|a, b| b.cmp(a));
    let mut remaining = missing.len();
    let mut failed: Vec<u32> = Vec::new();
    let mut handled = 0;
    let mut rest = missing.as_slice();
    while !rest.is_empty() && handled < budget {
        let (chunk, later) = rest.split_at(rest.len().min(SIZE_CHUNK).min(budget));
        let target = Target {
            account_id,
            folder_id,
            announce_after,
        };
        let result = download(conn, db, target, chunk, &mut remaining, progress).await?;
        // Drafts don't count: they are found missing every time, and would use up the budget.
        handled += chunk.len() - result.drafts;
        failed.extend(result.failed);
        rest = later;
    }
    if !rest.is_empty() {
        return Ok(true);
    }

    // New messages arrived with their flags, so only previously known ones can be stale.
    if !local.is_empty() {
        let items = if conn.caps.gmail {
            "(UID FLAGS X-GM-LABELS)"
        } else {
            "(UID FLAGS)"
        };
        let query = match (conn.caps.condstore, known_modseq) {
            (true, Some(modseq)) => format!("{items} (CHANGEDSINCE {modseq})"),
            _ => items.to_string(),
        };
        let (mut flags, mut labels) = (Vec::new(), Vec::new());
        for m in conn.fetch_many(local.into_iter().collect(), &query).await? {
            flags.extend(m.flags.map(|f| (m.uid, f)));
            labels.extend(m.gmail_labels.map(|l| (m.uid, l)));
        }
        let db = db.clone();
        let changed = blocking(move || {
            let mut conn = db.conn()?;
            Ok(sync_store::apply_flags(&mut conn, folder_id, &flags)?
                + sync_store::apply_labels(&mut conn, folder_id, &labels)?)
        })
        .await?;
        if changed > 0 {
            progress.mail_changed(0);
        }
    }

    // Saved only now: an interrupted sync resumes by comparing UIDs again. Values are from
    // SELECT, so anything that changed since is picked up next time.
    let db = db.clone();
    let modseq = mailbox.highest_modseq;
    // Without the count the folder never looks unchanged, so failed messages are tried again.
    let exists = failed.is_empty().then_some(mailbox.exists);
    let unannounced =
        announce_after.and_then(|after| failed.into_iter().filter(|uid| *uid > after).min());
    blocking(move || {
        let conn = &mut *db.conn()?;
        sync_store::save_folder_state(conn, folder_id, modseq, last_uid, exists, unannounced)
    })
    .await?;
    Ok(false)
}

struct Downloaded {
    /// Messages the server failed to deliver.
    failed: Vec<u32>,
    /// Messages skipped because Gmail labels them as drafts. Not all of them have the draft flag.
    drafts: usize,
}

#[derive(Clone, Copy)]
struct Target {
    account_id: i64,
    folder_id: i64,
    /// Messages with a higher UID are new mail.
    announce_after: Option<u32>,
}

/// Downloads `uids` (newest first), counting down `remaining`.
async fn download(
    conn: &mut ImapConnection,
    db: &Database,
    target: Target,
    uids: &[u32],
    remaining: &mut usize,
    progress: &dyn Progress,
) -> AppResult<Downloaded> {
    let items = if conn.caps.gmail {
        "(UID RFC822.SIZE X-GM-LABELS)"
    } else {
        "(UID RFC822.SIZE)"
    };
    let mut sized: Vec<(u32, u32)> = Vec::new();
    let mut drafts: HashSet<u32> = HashSet::new();
    for m in conn.uid_fetch(uids, items).await? {
        if m.gmail_labels.is_some_and(|l| sync_store::is_draft(&l)) {
            drafts.insert(m.uid);
        }
        // Servers may add unrequested flag updates, which have no size.
        sized.extend(m.size.map(|size| (m.uid, size)));
    }
    sized.retain(|(uid, _)| !drafts.contains(uid));
    *remaining = remaining.saturating_sub(drafts.len());
    sized.sort_unstable_by(|a, b| b.cmp(a));
    sized.dedup_by_key(|(uid, _)| *uid);
    let mut delivered: HashSet<u32> = HashSet::new();

    for (batch, partial) in batches(&sized) {
        let mut fetched = fetch_batch(conn, &batch, partial).await?;
        for m in fetched.iter_mut().filter(|m| m.size.is_none()) {
            // Sorted by UID, highest first.
            let at = sized.binary_search_by(|(uid, _)| m.uid.cmp(uid));
            m.size = at.ok().map(|at| sized[at].1);
        }
        delivered.extend(fetched.iter().filter(|m| m.body.is_some()).map(|m| m.uid));
        let db = db.clone();
        let count = batch.len();
        let (stored, arrived) = blocking(move || {
            let messages: Vec<IncomingMessage> = fetched
                .into_iter()
                .filter_map(|m| to_incoming(m, partial))
                .collect();
            let conn = &mut *db.conn()?;
            let Target {
                account_id,
                folder_id,
                announce_after,
            } = target;
            let stored = sync_store::insert_messages(conn, account_id, folder_id, &messages)?;
            let arrived = match announce_after {
                Some(uid) => sync_store::unread_after(conn, folder_id, uid, &batch)?,
                None => Vec::new(),
            };
            Ok((stored, arrived))
        })
        .await?;
        *remaining = remaining.saturating_sub(count);
        if stored > 0 {
            progress.mail_changed(*remaining);
        }
        if !arrived.is_empty() {
            progress.mail_arrived(arrived);
        }
    }
    Ok(Downloaded {
        drafts: drafts.len(),
        failed: uids
            .iter()
            .filter(|uid| !delivered.contains(uid) && !drafts.contains(uid))
            .copied()
            .collect(),
    })
}

/// Groups messages into fetches bounded by count and bytes. The flag marks partial downloads.
fn batches(sized: &[(u32, u32)]) -> Vec<(Vec<u32>, bool)> {
    let mut out: Vec<(Vec<u32>, bool)> = Vec::new();
    let mut bytes = 0u64;
    for (uid, size) in sized {
        let partial = *size > PARTIAL_THRESHOLD;
        let cost = u64::from((*size).min(PARTIAL_THRESHOLD));
        match out.last_mut() {
            Some((batch, p))
                if *p == partial && batch.len() < BATCH_MESSAGES && bytes + cost <= BATCH_BYTES =>
            {
                batch.push(*uid);
                bytes += cost;
            }
            _ => {
                out.push((vec![*uid], partial));
                bytes = cost;
            }
        }
    }
    out
}

async fn fetch_batch(
    conn: &mut ImapConnection,
    uids: &[u32],
    partial: bool,
) -> AppResult<Vec<FetchedMessage>> {
    let body = if partial {
        format!("BODY.PEEK[]<0.{PARTIAL_THRESHOLD}>")
    } else {
        "BODY.PEEK[]".to_string()
    };
    let gmail = if conn.caps.gmail {
        "X-GM-THRID X-GM-LABELS "
    } else {
        ""
    };
    let items = format!("(UID FLAGS INTERNALDATE RFC822.SIZE {gmail}{body})");
    match conn.uid_fetch(uids, &items).await {
        // The server refused the batch, usually over one corrupt message: isolate it.
        Err(AppError::Protocol(_)) => {
            let mut out = Vec::new();
            for uid in uids {
                match conn.uid_fetch(&[*uid], &items).await {
                    Ok(messages) => out.extend(messages),
                    Err(AppError::Protocol(e)) => {
                        tracing::warn!(uid, error = %e, "the server can't return this message");
                    }
                    Err(e) => return Err(e),
                }
            }
            Ok(out)
        }
        other => other,
    }
}

fn to_incoming(m: FetchedMessage, partial: bool) -> Option<IncomingMessage> {
    let body = m.body?;
    Some(IncomingMessage {
        uid: m.uid,
        flags: m.flags.unwrap_or_default(),
        size_bytes: i64::from(m.size.unwrap_or(body.len() as u32)),
        is_partial: partial,
        gmail_thread_id: m.gmail_thread_id,
        labels: m.gmail_labels.unwrap_or_default(),
        parsed: parse_message(&body, m.internal_date),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batches_are_bounded_and_separate_large_messages() {
        let mut sized: Vec<(u32, u32)> = (1..=120).map(|u| (u, 1000)).collect();
        sized.push((121, 30_000_000));
        sized.push((122, 500));
        let result = batches(&sized);
        assert!(result.iter().all(|(b, _)| b.len() <= BATCH_MESSAGES));
        assert_eq!(result.iter().map(|(b, _)| b.len()).sum::<usize>(), 122);
        let partial: Vec<_> = result.iter().filter(|(_, p)| *p).collect();
        assert_eq!(partial.len(), 1);
        assert_eq!(partial[0].0, [121]);

        let heavy: Vec<(u32, u32)> = (1..=20).map(|u| (u, 500 * 1024)).collect();
        assert!(batches(&heavy).iter().all(|(b, _)| b.len() <= 8));
    }
}
