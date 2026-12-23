//! Syncs drafts with the server's drafts folder. `db::draft_sync` explains how versions work.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use super::compose;
use super::imap::ImapConnection;
use super::mime;
use super::push::{ensure_exists, unless_refused};
use crate::db::draft_files::MAX_TOTAL_BYTES;
use crate::db::draft_sync::{self, Upload};
use crate::db::pending::{self, FolderRef};
use crate::db::{sync_store, Database};
use crate::error::{blocking, AppError, AppResult};

/// Encoding adds about a third to attached files.
const MAX_DOWNLOAD: u32 = (MAX_TOTAL_BYTES / 10 * 14) as u32;
const SIZE_CHUNK: usize = 500;

/// Drafts that syncing must not remove.
#[derive(Default)]
pub struct DraftUse {
    /// Open in the composer, or about to be.
    pub open: HashSet<i64>,
    /// Being sent right now, so none can be sent twice.
    pub sending: HashSet<i64>,
    /// Sending is blocked, because the app is about to close.
    pub is_blocked: bool,
    /// The user tried to send something since then.
    pub was_refused: bool,
}

impl DraftUse {
    pub fn contains(&self, draft_id: i64) -> bool {
        self.open.contains(&draft_id) || self.sending.contains(&draft_id)
    }
}

async fn drafts_folder(
    conn: &ImapConnection,
    db: &Database,
    account_id: i64,
) -> AppResult<Option<FolderRef>> {
    let db = db.clone();
    let folder = blocking(move || draft_sync::drafts_folder(&*db.conn()?, account_id)).await?;
    // Gmail always has one. If it isn't listed, the user has hidden it from mail apps.
    Ok(folder.filter(|f| f.exists_remote || !conn.caps.gmail))
}

pub struct Pulled {
    pub changed: bool,
    /// There is more to download.
    pub more: bool,
}

/// Makes local drafts match the server, downloading at most `budget`. Those in use are never
/// removed.
pub async fn pull(
    conn: &mut ImapConnection,
    db: &Database,
    account_id: i64,
    budget: usize,
    in_use: Arc<Mutex<DraftUse>>,
) -> AppResult<Pulled> {
    let mut result = Pulled { changed: false, more: false };
    let folder = drafts_folder(conn, db, account_id).await?;
    let Some(folder) = folder.filter(|f| f.exists_remote) else {
        return Ok(result);
    };
    let folder_id = folder.id;
    let mailbox = conn.select(&folder.path).await?;
    if mailbox.uid_validity != folder.uid_validity {
        let (db, in_use, uid_validity) = (db.clone(), in_use.clone(), mailbox.uid_validity);
        blocking(move || draft_sync::reset(&mut *db.conn()?, folder_id, uid_validity, &in_use))
            .await?;
        result.changed = folder.uid_validity.is_some();
    }
    let last_uid = mailbox.uid_next.map_or(0, |n| n.saturating_sub(1));
    let (known, local, hidden, unusable, discarded) = {
        let db = db.clone();
        blocking(move || {
            let conn = db.conn()?;
            Ok((
                sync_store::folder_state(&conn, folder_id)?,
                draft_sync::local_uids(&conn, folder_id)?,
                sync_store::hidden_uids(&conn, folder_id)?,
                draft_sync::unusable_uids(&conn, folder_id)?,
                draft_sync::discarded_uploads(&conn, account_id)?,
            ))
        })
        .await?
    };
    // Without CONDSTORE, drafts that were only marked as deleted would be missed.
    if mailbox.highest_modseq.is_some()
        && mailbox.uid_next.is_some()
        && known == (mailbox.highest_modseq, last_uid, Some(mailbox.exists))
    {
        return Ok(result);
    }

    let mut remote: HashSet<u32> = if mailbox.exists == 0 {
        HashSet::new()
    } else {
        conn.uid_search("UNDELETED").await?.into_iter().collect()
    };
    remote.retain(|uid| !hidden.contains(uid));
    let mut missing: Vec<u32> = remote
        .iter()
        .filter(|uid| !local.contains_key(uid) && !unusable.contains(uid))
        .copied()
        .collect();
    missing.sort_unstable_by(|a, b| b.cmp(a));

    let mut failed = false;
    // Only drafts that won't be missing next time count, or the others could use up every round.
    let mut settled = 0;
    'all: for chunk in missing.chunks(SIZE_CHUNK) {
        if settled >= budget {
            result.more = true;
            break;
        }
        let mut sizes = conn.uid_fetch(&super::imap::uid_set(chunk), "(UID RFC822.SIZE)").await?;
        sizes.sort_unstable_by_key(|m| std::cmp::Reverse(m.uid));
        // Servers may add unrequested flag updates, which have no size.
        for (uid, size) in sizes.iter().filter_map(|m| m.size.map(|s| (m.uid, s))) {
            if !chunk.contains(&uid) {
                continue;
            }
            if settled >= budget {
                result.more = true;
                break 'all;
            }
            let body = if size > MAX_DOWNLOAD {
                None
            } else {
                let fetched =
                    conn.uid_fetch(&uid.to_string(), "(UID INTERNALDATE BODY.PEEK[])").await;
                let message = unless_refused(fetched, "return a draft")?
                    .and_then(|all| all.into_iter().find(|m| m.uid == uid && m.body.is_some()));
                let Some((body, date)) = message.and_then(|m| Some((m.body?, m.internal_date)))
                else {
                    failed = true;
                    continue;
                };
                Some((body, date))
            };
            let db = db.clone();
            let added = blocking(move || {
                let mut conn = db.conn()?;
                let imported = match body {
                    Some((body, date)) => {
                        let parsed = mime::parse_draft(&body, date);
                        draft_sync::import(&mut conn, account_id, folder_id, uid, &parsed)
                    }
                    None => Err(AppError::InvalidInput("it is too large".to_string())),
                };
                match imported {
                    Err(AppError::InvalidInput(e)) => {
                        tracing::warn!(uid, error = %e, "a draft can't be edited here");
                        draft_sync::mark_unusable(&conn, folder_id, uid)?;
                        Ok(false)
                    }
                    other => other,
                }
            })
            .await?;
            settled += 1;
            result.changed |= added;
        }
    }

    // After downloading, so that a draft changed elsewhere doesn't disappear in between.
    let gone: Vec<(u32, i64)> =
        local.into_iter().filter(|(uid, _)| !remote.contains(uid)).collect();
    result.changed |= !gone.is_empty();
    let complete = !failed && !result.more;
    let (db, modseq, exists) = (db.clone(), mailbox.highest_modseq, mailbox.exists);
    blocking(move || {
        let mut conn = db.conn()?;
        let settled = draft_sync::remove_gone(&mut conn, folder_id, &gone, &in_use)?;
        if complete {
            draft_sync::finish_pull(&mut conn, account_id, &discarded)?;
        }
        // Without the count, the folder is compared again next time.
        let exists = (complete && settled).then_some(exists);
        sync_store::save_folder_state(&mut conn, folder_id, modseq, last_uid, exists, None)
    })
    .await?;
    Ok(result)
}

/// Uploads changed drafts. Returns whether previous versions may have to be deleted now.
pub async fn push(
    conn: &mut ImapConnection,
    db: &Database,
    account_id: i64,
    retry_refused: bool,
) -> AppResult<bool> {
    let ids = {
        let db = db.clone();
        blocking(move || draft_sync::ready(&*db.conn()?, account_id, retry_refused)).await?
    };
    if ids.is_empty() {
        return Ok(false);
    }
    let Some(folder) = drafts_folder(conn, db, account_id).await? else {
        return Ok(false);
    };
    if conn.caps.gmail {
        // Without the trash, every replaced version would stay in All Mail.
        let db = db.clone();
        let trash = blocking(move || draft_sync::gmail_trash(&*db.conn()?, account_id)).await?;
        if trash.is_none() || !conn.caps.uid_move {
            tracing::warn!("drafts stay on this computer: Gmail's trash isn't available");
            return Ok(false);
        }
    }
    ensure_exists(conn, &folder).await?;
    let Some(mailbox) = unless_refused(conn.select(&folder.path).await, "open the drafts folder")?
    else {
        return Ok(false);
    };
    if folder.exists_remote && folder.uid_validity != mailbox.uid_validity {
        // Pulling starts the folder over first.
        return Ok(false);
    }
    if !folder.exists_remote {
        let (db, uid_validity) = (db.clone(), mailbox.uid_validity);
        blocking(move || {
            let mut conn = db.conn()?;
            pending::mark_folder_created(&conn, folder.id)?;
            sync_store::reset_folder(&mut conn, folder.id, uid_validity)
        })
        .await?;
    }
    for id in ids {
        let upload = {
            let db = db.clone();
            blocking(move || draft_sync::begin_upload(&mut *db.conn()?, account_id, id)).await?
        };
        let Some(mut upload) = upload else { continue };
        let stored = store(conn, &folder.path, mailbox.uid_validity, &mut upload).await;
        let stored = match stored {
            Err(AppError::InvalidInput(e)) => Err(AppError::Protocol(e)),
            other => other,
        };
        let stored = unless_refused(stored, "store a draft")?;
        let db = db.clone();
        blocking(move || {
            let mut conn = db.conn()?;
            match stored {
                Some(uid) => draft_sync::finish_upload(&mut conn, &upload, folder.id, uid),
                None => draft_sync::refuse_upload(&conn, &upload),
            }
        })
        .await?;
    }
    Ok(true)
}

/// Stores a draft in the selected folder and returns its UID, if the server tells.
async fn store(
    conn: &mut ImapConnection,
    path: &str,
    uid_validity: Option<u32>,
    upload: &mut Upload,
) -> AppResult<Option<u32>> {
    if upload.may_exist {
        if let Some(uid) = find_upload(conn, &upload.message_id).await? {
            return Ok(Some(uid));
        }
    }
    let raw = compose::build_draft(
        &upload.account.display_name,
        &upload.account.email,
        &upload.draft,
        std::mem::take(&mut upload.files),
        upload.reply.as_ref(),
        &upload.message_id,
    )?;
    match conn.append(path, "(\\Seen \\Draft)", &raw).await? {
        Some((validity, uid)) if Some(validity) == uid_validity => Ok(Some(uid)),
        _ => find_upload(conn, &upload.message_id).await,
    }
}

/// Finds an upload in the selected folder. Skips versions that other apps saved under the same
/// Message-ID.
async fn find_upload(conn: &mut ImapConnection, message_id: &str) -> AppResult<Option<u32>> {
    for uid in conn.find_messages(message_id).await? {
        let found = conn.uid_fetch(&uid.to_string(), "(UID INTERNALDATE BODY.PEEK[])").await?;
        let is_upload = found.into_iter().filter(|m| m.uid == uid).any(|m| {
            m.body.is_some_and(|b| {
                mime::parse_draft(&b, None).upload_id.as_deref() == Some(message_id)
            })
        });
        if is_upload {
            return Ok(Some(uid));
        }
    }
    Ok(None)
}
