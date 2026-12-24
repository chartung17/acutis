use std::time::Duration;

use tantivy::{doc, Term};
use tracing::{error, info, warn};

use crate::db::Database;
use crate::error::{AppError, AppResult};
use crate::search::SearchEngine;

const INDEX_BATCH_SIZE: usize = 2000;

struct PendingRow {
    id: i64,
    account_id: i64,
    date: i64,
    subject: String,
    from: String,
    to: String,
    body: String,
    is_partial: bool,
}

/// Purges documents of messages that no longer exist, so deleted mail leaves the disk.
/// Runs on the same task as indexing: a queued id is always gone from SQLite and, because ids
/// are never reused, can't belong to a newer message.
pub fn purge_deleted(db: &Database, search: &SearchEngine) -> AppResult<usize> {
    let ids: Vec<i64> = {
        let conn = db.conn()?;
        let mut stmt = conn.prepare_cached("SELECT message_id FROM index_deletions")?;
        let ids = stmt
            .query_map([], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        ids
    };
    if ids.is_empty() {
        return Ok(0);
    }
    {
        let mut writer = search
            .writer
            .lock()
            .expect("Tantivy IndexWriter mutex poisoned");
        for id in &ids {
            writer.delete_term(Term::from_field_u64(search.fields.message_id, *id as u64));
        }
        writer.commit()?;
    }
    search.reader.reload()?;

    // Forget the queue entries only after Tantivy committed, as with `needs_index`.
    let mut conn = db.conn()?;
    let tx = conn.transaction()?;
    {
        let mut stmt = tx.prepare_cached("DELETE FROM index_deletions WHERE message_id = ?1")?;
        for id in &ids {
            stmt.execute([id])?;
        }
    }
    tx.commit()?;
    drop(conn);
    drop_deleted_text(search, false)?;
    Ok(ids.len())
}

/// Rewrites parts of the index that still contain the text of deleted messages: Tantivy only marks
/// those as deleted. Unless `all`, large parts with few of them wait until the next start, as
/// rewriting them for each deleted message would be slow. If this fails, call it again with `all`.
pub fn drop_deleted_text(search: &SearchEngine, all: bool) -> AppResult<()> {
    let mut writer = search
        .writer
        .lock()
        .expect("Tantivy IndexWriter mutex poisoned");
    let mut is_changed = false;
    let mut failure = None;
    for segment in search.index.searchable_segment_metas()? {
        let deleted = segment.num_deleted_docs();
        let is_worth_it = segment.max_doc() <= 5_000 || deleted >= segment.max_doc() / 20;
        if deleted == 0 || !(all || is_worth_it) {
            continue;
        }
        // Also fails while Tantivy is merging this one itself.
        match writer.merge(&[segment.id()]).wait() {
            Ok(_) => is_changed = true,
            Err(e) => failure = Some(e),
        }
    }
    if is_changed {
        crate::security::restrict_dir_files_permissions(&search.index_dir)?;
    }
    // With `all`, an earlier attempt can have left files behind.
    if is_changed || all {
        // Closes the old files, so that they can be deleted.
        search.reader.reload()?;
        let left = writer.garbage_collect_files().wait()?.failed_to_delete_files;
        if !left.is_empty() {
            return Err(AppError::App(format!("{} old index files are still in use", left.len())));
        }
    }
    failure.map_or(Ok(()), |e| Err(e.into()))
}

/// Indexes up to `batch_size` rows where `needs_index = 1` into Tantivy, commits,
/// reloads the reader, and then marks `needs_index = 0` in SQLite.
/// Crash-safe: if a crash happens before `needs_index = 0` commits, re-indexing deletes
/// by `message_id` term before adding, preventing duplicate documents.
pub fn index_pending_batch(
    db: &Database,
    search: &SearchEngine,
    batch_size: usize,
) -> AppResult<usize> {
    let rows = {
        let conn = db.conn()?;
        let mut stmt = conn.prepare_cached(
            "SELECT id, account_id, date, subject,
                    TRIM(from_name || ' ' || from_addr) AS from_full,
                    to_addrs, body_text, is_partial
             FROM messages
             WHERE needs_index = 1
             ORDER BY id ASC
             LIMIT ?1",
        )?;
        let fetched = stmt
            .query_map([batch_size as i64], |r| {
                Ok(PendingRow {
                    id: r.get(0)?,
                    account_id: r.get(1)?,
                    date: r.get(2)?,
                    subject: r.get(3)?,
                    from: r.get(4)?,
                    to: r.get(5)?,
                    body: r.get(6)?,
                    is_partial: r.get(7)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        fetched
    };

    if rows.is_empty() {
        return Ok(0);
    }

    let fields = search.fields;
    {
        let mut writer = search
            .writer
            .lock()
            .expect("Tantivy IndexWriter mutex poisoned");

        for row in &rows {
            let msg_id_u64 = row.id as u64;
            // Idempotent delete-before-add guarantees crash safety without duplicates
            writer.delete_term(Term::from_field_u64(fields.message_id, msg_id_u64));
            writer.add_document(doc!(
                fields.message_id => msg_id_u64,
                fields.account_id => row.account_id as u64,
                fields.date => row.date,
                fields.subject => row.subject.as_str(),
                fields.from => row.from.as_str(),
                fields.to => row.to.as_str(),
                fields.body => row.body.as_str(),
            ))?;
        }

        writer.commit()?;
    }

    let _ = crate::security::restrict_dir_files_permissions(&search.index_dir);
    search.reader.reload()?;

    // Flip needs_index = 0 only AFTER Tantivy commit succeeded
    {
        let mut conn = db.conn()?;
        let tx = conn.transaction()?;
        {
            let mut stmt =
                // A message completed since it was read has a longer body still to be indexed.
                tx.prepare_cached(
                    "UPDATE messages SET needs_index = 0 WHERE id = ?1 AND is_partial = ?2",
                )?;
            for row in &rows {
                stmt.execute(rusqlite::params![row.id, row.is_partial])?;
            }
        }
        tx.commit()?;
    }

    Ok(rows.len())
}

/// Drains all currently pending `needs_index = 1` rows synchronously (useful in tests or CLI).
pub fn drain_all_pending(db: &Database, search: &SearchEngine) -> AppResult<usize> {
    let mut total = 0;
    loop {
        let count = index_pending_batch(db, search, INDEX_BATCH_SIZE)?;
        total += count;
        if count < INDEX_BATCH_SIZE {
            break;
        }
    }
    Ok(total)
}

/// Spawns the background Tokio worker that continuously indexes `needs_index = 1` rows.
pub fn spawn_indexer_worker(db: Database, search: SearchEngine) {
    tauri::async_runtime::spawn(async move {
        // Deleted text may be left from before the start, or after a failure.
        let mut has_leftovers = true;
        let mut is_retry = false;
        loop {
            let all = has_leftovers;
            let db_clone = db.clone();
            let search_clone = search.clone();

            let res = tauri::async_runtime::spawn_blocking(move || {
                let mut cleaned = purge_deleted(&db_clone, &search_clone).map(|_| ());
                if all && cleaned.is_ok() {
                    cleaned = drop_deleted_text(&search_clone, true);
                }
                if db_clone.is_log_unclean() {
                    cleaned = cleaned.and(db_clone.clear_log());
                }
                if let (Err(err), false) = (&cleaned, is_retry) {
                    warn!(%err, "could not remove all deleted mail; will retry");
                }
                // New mail doesn't have to wait for that.
                let indexed = index_pending_batch(&db_clone, &search_clone, INDEX_BATCH_SIZE);
                (cleaned.is_err(), indexed)
            })
            .await
            .map(|(failed, indexed)| {
                has_leftovers = failed;
                is_retry = failed;
                indexed
            });

            match res {
                Ok(Ok(indexed)) if indexed > 0 => {
                    info!(indexed, "Tantivy background indexer committed batch");
                    if indexed == INDEX_BATCH_SIZE {
                        // More rows likely pending — immediately continue without sleeping
                        tokio::task::yield_now().await;
                        continue;
                    }
                }
                Ok(Ok(_)) => {}
                Ok(Err(err)) => {
                    error!(%err, "Tantivy background indexing batch failed");
                }
                Err(join_err) => {
                    error!(%join_err, "Tantivy background indexing task panicked");
                }
            }

            // Wait for explicit notification or periodic 3s crash-recovery sweep
            tokio::select! {
                _ = search.notify.notified() => {},
                _ = tokio::time::sleep(Duration::from_secs(3)) => {},
            }
        }
    });
}
