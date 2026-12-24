use std::collections::{HashMap, HashSet};
use std::time::Instant;

use rusqlite::{
    params, Connection, OptionalExtension, ToSql, Transaction, TransactionBehavior,
};

use crate::db::accounts::min_new_id;
use crate::db::{draft_files, draft_sync};
use crate::db::pending::{enqueue, Change};
use crate::error::{AppError, AppResult};
use crate::sync::compose::ReplyContext;
use crate::models::{
    Account, AddressSuggestion, AttachmentInfo, Draft, DraftInput, Folder, IndexStatus,
    MessageDetail, MessageListItem, MessageListPage, MessageListQuery, SortColumn, SortDirection,
    SortKey,
};

#[derive(Debug, Default, Clone)]
pub struct LiveSearchFilters {
    pub account_id: Option<i64>,
    pub folder_id: Option<i64>,
    pub is_read: Option<bool>,
    pub is_starred: Option<bool>,
    pub has_attachments: Option<bool>,
    pub before_ts: Option<i64>,
    pub after_ts: Option<i64>,
}

/// Folders whose messages only show up when the user looks there.
const HIDDEN_FOLDERS: &str = "(SELECT id FROM folders WHERE role IN ('trash', 'spam'))";
/// Most messages of a conversation that are shown at once.
const MAX_THREAD_MESSAGES: i64 = 100;
/// How much sent mail counts for who the user writes to.
const RECENT_SENT: i64 = 1000;

pub fn list_accounts(conn: &Connection) -> AppResult<Vec<Account>> {
    let mut stmt = conn.prepare(
        "SELECT id, email, display_name, provider, imap_host, imap_port,
                smtp_host, smtp_port, auth_type, is_enabled, is_demo
         FROM accounts
         ORDER BY id ASC",
    )?;
    let rows = stmt
        .query_map([], |row| {
            Ok(Account {
                id: row.get(0)?,
                email: row.get(1)?,
                display_name: row.get(2)?,
                provider: row.get(3)?,
                imap_host: row.get(4)?,
                imap_port: row.get(5)?,
                smtp_host: row.get(6)?,
                smtp_port: row.get(7)?,
                auth_type: row.get(8)?,
                is_enabled: row.get::<_, i64>(9)? != 0,
                is_demo: row.get::<_, i64>(10)? != 0,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

pub fn list_folders(conn: &Connection, account_id: Option<i64>) -> AppResult<Vec<Folder>> {
    let sql = if account_id.is_some() {
        "SELECT f.id, f.account_id, f.name, f.imap_path, f.role,
                COUNT(m.id) AS total_count,
                COALESCE(SUM(CASE WHEN m.is_read = 0 THEN 1 ELSE 0 END), 0) AS unread_count
         FROM folders f
         LEFT JOIN messages m ON m.folder_id = f.id AND m.is_deleted = 0
         WHERE f.account_id = ?1
         GROUP BY f.id
         ORDER BY
            CASE f.role
                WHEN 'inbox' THEN 1
                WHEN 'drafts' THEN 2
                WHEN 'sent' THEN 3
                WHEN 'archive' THEN 4
                WHEN 'trash' THEN 5
                ELSE 6
            END, f.name ASC"
    } else {
        "SELECT f.id, f.account_id, f.name, f.imap_path, f.role,
                COUNT(m.id) AS total_count,
                COALESCE(SUM(CASE WHEN m.is_read = 0 THEN 1 ELSE 0 END), 0) AS unread_count
         FROM folders f
         LEFT JOIN messages m ON m.folder_id = f.id AND m.is_deleted = 0
         GROUP BY f.id
         ORDER BY f.account_id ASC,
            CASE f.role
                WHEN 'inbox' THEN 1
                WHEN 'drafts' THEN 2
                WHEN 'sent' THEN 3
                WHEN 'archive' THEN 4
                WHEN 'trash' THEN 5
                ELSE 6
            END, f.name ASC"
    };

    let mut stmt = conn.prepare(sql)?;
    let map_row = |row: &rusqlite::Row<'_>| -> rusqlite::Result<Folder> {
        Ok(Folder {
            id: row.get(0)?,
            account_id: row.get(1)?,
            name: row.get(2)?,
            imap_path: row.get(3)?,
            role: row.get(4)?,
            total_count: row.get(5)?,
            unread_count: row.get(6)?,
        })
    };

    let mut rows = if let Some(aid) = account_id {
        stmt.query_map([aid], map_row)?
            .collect::<Result<Vec<_>, _>>()?
    } else {
        stmt.query_map([], map_row)?
            .collect::<Result<Vec<_>, _>>()?
    };

    // Messages a Gmail folder shows because of their label.
    let mut stmt = conn.prepare(
        "SELECT f.id, COUNT(*), SUM(m.is_read = 0)
         FROM folders f
         JOIN message_labels ml ON ml.label = f.label
         JOIN messages m ON m.id = ml.message_id AND m.account_id = f.account_id
         JOIN folders home ON home.id = m.folder_id
         WHERE m.is_deleted = 0 AND m.folder_id <> f.id AND home.role NOT IN ('trash', 'spam')
         GROUP BY f.id",
    )?;
    let labelled: HashMap<i64, (i64, i64)> = stmt
        .query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))?
        .collect::<Result<_, _>>()?;
    for folder in &mut rows {
        if let Some((total, unread)) = labelled.get(&folder.id) {
            folder.total_count += total;
            folder.unread_count += unread;
        }
    }

    Ok(rows)
}

/// SQL condition for "message `m` is shown in this folder", where `matches` selects folders by
/// their own columns, e.g. `id = ?1`. Gmail folders show the messages carrying their label in
/// addition to the ones filed in them.
fn in_folder_sql(matches: &str) -> String {
    format!(
        "(m.folder_id IN (SELECT id FROM folders WHERE {matches})
          OR m.id IN (
            SELECT ml.message_id
            FROM (SELECT account_id, label FROM folders WHERE label IS NOT NULL AND {matches}) lf
            JOIN message_labels ml ON ml.label = lf.label
            JOIN messages lm ON lm.id = ml.message_id AND lm.account_id = lf.account_id
            JOIN folders home ON home.id = lm.folder_id AND home.role NOT IN ('trash', 'spam')))"
    )
}

/// Like `in_folder_sql` for `folders.{column} = ?{param}`, but keeps the plain, index-ordered
/// condition when no such folder shows a label.
fn folder_condition(
    conn: &Connection,
    column: &str,
    param: usize,
    value: &dyn ToSql,
) -> AppResult<String> {
    let shows_label = conn
        .prepare_cached(&format!(
            "SELECT 1 FROM folders WHERE {column} = ?1 AND label IS NOT NULL"
        ))?
        .exists([value])?;
    let matches = format!("{column} = ?{param}");
    Ok(if shows_label {
        in_folder_sql(&matches)
    } else if column == "id" {
        format!("m.folder_id = ?{param}")
    } else {
        format!("m.folder_id IN (SELECT id FROM folders WHERE {matches})")
    })
}

fn build_order_by(sort: &[SortKey], prefix: &str) -> String {
    if sort.is_empty() {
        return format!("{prefix}is_read ASC, {prefix}date DESC, {prefix}id DESC");
    }

    let mut parts = Vec::with_capacity(sort.len() + 1);
    for key in sort {
        let dir = match key.direction {
            SortDirection::Asc => "ASC",
            SortDirection::Desc => "DESC",
        };
        let col = match key.column {
            SortColumn::IsRead => format!("{prefix}is_read {dir}"),
            SortColumn::IsStarred => format!("{prefix}is_starred {dir}"),
            SortColumn::From => {
                format!("LOWER(COALESCE(NULLIF({prefix}from_name, ''), {prefix}from_addr)) {dir}")
            }
            SortColumn::Subject => format!("LOWER({prefix}subject) {dir}"),
            SortColumn::Date => format!("{prefix}date {dir}"),
            SortColumn::Size => format!("{prefix}size_bytes {dir}"),
            SortColumn::HasAttachments => format!("{prefix}has_attachments {dir}"),
        };
        parts.push(col);
    }
    // Stable tie-breaker
    parts.push(format!("{prefix}date DESC, {prefix}id DESC"));
    parts.join(", ")
}

pub fn list_messages(conn: &Connection, query: &MessageListQuery) -> AppResult<MessageListPage> {
    let started = Instant::now();

    let mut where_clauses = vec!["m.is_deleted = 0".to_string()];
    let mut bind_values: Vec<Box<dyn ToSql>> = Vec::new();

    if let Some(fid) = query.folder_id {
        bind_values.push(Box::new(fid));
        where_clauses.push(folder_condition(conn, "id", bind_values.len(), &fid)?);
    } else {
        if let Some(aid) = query.account_id {
            bind_values.push(Box::new(aid));
            where_clauses.push(format!("m.account_id = ?{}", bind_values.len()));
        }
        if let Some(ref role) = query.folder_role {
            match role.as_str() {
                "starred" => {
                    where_clauses.push("m.is_starred = 1".to_string());
                }
                "all" => {
                    where_clauses.push("f.role NOT IN ('trash', 'spam')".to_string());
                }
                other => {
                    bind_values.push(Box::new(other.to_string()));
                    where_clauses.push(folder_condition(conn, "role", bind_values.len(), &other)?);
                }
            }
        }
    }

    let where_sql = where_clauses.join(" AND ");
    let limit = query.limit.clamp(1, 5000);
    let offset = query.offset.max(0);

    let (count_sql, data_sql) = if query.threaded {
        let order_by = build_order_by(&query.sort, "t.");
        let count = format!(
            "SELECT COUNT(*) FROM (
                SELECT 1
                FROM messages m
                JOIN folders f ON f.id = m.folder_id
                WHERE {where_sql}
                GROUP BY m.account_id, m.thread_id
            )"
        );
        let data = format!(
            "WITH ranked AS (
                SELECT
                    m.id,
                    m.account_id,
                    a.email AS account_email,
                    m.folder_id,
                    m.thread_id,
                    COUNT(*) OVER (PARTITION BY m.account_id, m.thread_id) AS thread_count,
                    m.from_name,
                    m.from_addr,
                    m.to_addrs,
                    m.subject,
                    m.snippet,
                    m.date,
                    m.size_bytes,
                    MIN(m.is_read) OVER (PARTITION BY m.account_id, m.thread_id) AS is_read,
                    MAX(m.is_starred) OVER (PARTITION BY m.account_id, m.thread_id) AS is_starred,
                    MAX(m.has_attachments) OVER (PARTITION BY m.account_id, m.thread_id) AS has_attachments,
                    ROW_NUMBER() OVER (
                        PARTITION BY m.account_id, m.thread_id
                        ORDER BY m.date DESC, m.id DESC
                    ) AS rn
                FROM messages m
                JOIN folders f ON f.id = m.folder_id
                JOIN accounts a ON a.id = m.account_id
                WHERE {where_sql}
            )
            SELECT
                t.id, t.account_id, t.account_email, t.folder_id, t.thread_id,
                t.thread_count, t.from_name, t.from_addr, t.to_addrs, t.subject,
                t.snippet, t.date, t.size_bytes, t.is_read, t.is_starred, t.has_attachments
            FROM ranked t
            WHERE t.rn = 1
            ORDER BY {order_by}
            LIMIT ?{} OFFSET ?{}",
            bind_values.len() + 1,
            bind_values.len() + 2
        );
        (count, data)
    } else {
        let order_by = build_order_by(&query.sort, "m.");
        let count = format!(
            "SELECT COUNT(*)
             FROM messages m
             JOIN folders f ON f.id = m.folder_id
             WHERE {where_sql}"
        );
        let data = format!(
            "SELECT
                m.id, m.account_id, a.email AS account_email, m.folder_id, m.thread_id,
                1 AS thread_count, m.from_name, m.from_addr, m.to_addrs, m.subject,
                m.snippet, m.date, m.size_bytes, m.is_read, m.is_starred, m.has_attachments
             FROM messages m
             JOIN folders f ON f.id = m.folder_id
             JOIN accounts a ON a.id = m.account_id
             WHERE {where_sql}
             ORDER BY {order_by}
             LIMIT ?{} OFFSET ?{}",
            bind_values.len() + 1,
            bind_values.len() + 2
        );
        (count, data)
    };

    let param_refs: Vec<&dyn ToSql> = bind_values.iter().map(|b| b.as_ref()).collect();
    let total: i64 = conn.query_row(&count_sql, param_refs.as_slice(), |r| r.get(0))?;

    let mut data_params: Vec<&dyn ToSql> = bind_values.iter().map(|b| b.as_ref()).collect();
    data_params.push(&limit);
    data_params.push(&offset);

    let mut stmt = conn.prepare(&data_sql)?;
    let items = stmt
        .query_map(data_params.as_slice(), |row| {
            Ok(MessageListItem {
                id: row.get(0)?,
                account_id: row.get(1)?,
                account_email: row.get(2)?,
                folder_id: row.get(3)?,
                thread_id: row.get(4)?,
                thread_count: row.get(5)?,
                from_name: row.get(6)?,
                from_addr: row.get(7)?,
                to_addrs: row.get(8)?,
                subject: row.get(9)?,
                snippet: row.get(10)?,
                highlighted_snippet: None,
                date: row.get(11)?,
                size_bytes: row.get(12)?,
                is_read: row.get::<_, i64>(13)? != 0,
                is_starred: row.get::<_, i64>(14)? != 0,
                has_attachments: row.get::<_, i64>(15)? != 0,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    Ok(MessageListPage {
        items,
        total,
        total_is_estimate: false,
        query_ms: started.elapsed().as_millis() as u64,
    })
}

/// Step 2 of the two-step search architecture:
/// Hydrates Tantivy-matched `message_id`s from SQLite and applies live mutable filters
/// (`is_read`, `is_starred`, `has_attachments`, `folder_id`, `is_deleted = 0`).
/// Preserves Tantivy relevance order BEFORE applying `limit`, and respects `threaded`.
/// If `tantivy_hits` is `None`, runs a pure SQLite filter query (e.g. `is:unread has:attachment`).
pub fn hydrate_search_results(
    conn: &Connection,
    tantivy_hits: Option<&[(i64, Option<String>)]>,
    filters: &LiveSearchFilters,
    sort: &[SortKey],
    threaded: bool,
    limit: usize,
) -> AppResult<MessageListPage> {
    let started = Instant::now();
    let limit_clamped = limit.clamp(1, 2000);

    let mut base_where = vec!["m.is_deleted = 0".to_string()];
    let mut base_binds: Vec<Box<dyn ToSql>> = Vec::new();

    if let Some(aid) = filters.account_id {
        base_binds.push(Box::new(aid));
        base_where.push(format!("m.account_id = ?{}", base_binds.len()));
    }
    if let Some(fid) = filters.folder_id {
        base_binds.push(Box::new(fid));
        base_where.push(folder_condition(conn, "id", base_binds.len(), &fid)?);
    } else {
        // Results don't say where they are, so junk would look like any other mail.
        base_where.push(format!("m.folder_id NOT IN {HIDDEN_FOLDERS}"));
    }
    if let Some(is_read) = filters.is_read {
        base_binds.push(Box::new(if is_read { 1i64 } else { 0i64 }));
        base_where.push(format!("m.is_read = ?{}", base_binds.len()));
    }
    if let Some(is_starred) = filters.is_starred {
        base_binds.push(Box::new(if is_starred { 1i64 } else { 0i64 }));
        base_where.push(format!("m.is_starred = ?{}", base_binds.len()));
    }
    if let Some(has_att) = filters.has_attachments {
        base_binds.push(Box::new(if has_att { 1i64 } else { 0i64 }));
        base_where.push(format!("m.has_attachments = ?{}", base_binds.len()));
    }
    if let Some(before) = filters.before_ts {
        base_binds.push(Box::new(before));
        base_where.push(format!("m.date <= ?{}", base_binds.len()));
    }
    if let Some(after) = filters.after_ts {
        base_binds.push(Box::new(after));
        base_where.push(format!("m.date >= ?{}", base_binds.len()));
    }

    // Pure SQLite filter query (no Tantivy text clauses)
    if tantivy_hits.is_none() {
        let where_sql = base_where.join(" AND ");
        let limit_i64 = limit_clamped as i64;
        let limit_idx = base_binds.len() + 1;

        let count_sql = if threaded {
            format!(
                "SELECT COUNT(*) FROM (
                    SELECT 1 FROM messages m
                    WHERE {where_sql}
                    GROUP BY m.account_id, m.thread_id
                )"
            )
        } else {
            format!("SELECT COUNT(*) FROM messages m WHERE {where_sql}")
        };

        let count_refs: Vec<&dyn ToSql> = base_binds.iter().map(|b| b.as_ref()).collect();
        let total: i64 = conn.query_row(&count_sql, count_refs.as_slice(), |r| r.get(0))?;

        let sql = if threaded {
            let order_by = build_order_by(sort, "t.");
            format!(
                "WITH ranked AS (
                    SELECT
                        m.id, m.account_id, a.email AS account_email, m.folder_id, m.thread_id,
                        COUNT(*) OVER (PARTITION BY m.account_id, m.thread_id) AS thread_count,
                        m.from_name, m.from_addr, m.to_addrs, m.subject, m.snippet,
                        m.date, m.size_bytes,
                        MIN(m.is_read) OVER (PARTITION BY m.account_id, m.thread_id) AS is_read,
                        MAX(m.is_starred) OVER (PARTITION BY m.account_id, m.thread_id) AS is_starred,
                        MAX(m.has_attachments) OVER (PARTITION BY m.account_id, m.thread_id) AS has_attachments,
                        ROW_NUMBER() OVER (
                            PARTITION BY m.account_id, m.thread_id
                            ORDER BY m.date DESC, m.id DESC
                        ) AS rn
                    FROM messages m
                    JOIN accounts a ON a.id = m.account_id
                    WHERE {where_sql}
                )
                SELECT
                    t.id, t.account_id, t.account_email, t.folder_id, t.thread_id,
                    t.thread_count, t.from_name, t.from_addr, t.to_addrs, t.subject,
                    t.snippet, t.date, t.size_bytes, t.is_read, t.is_starred, t.has_attachments
                FROM ranked t
                WHERE t.rn = 1
                ORDER BY {order_by}
                LIMIT ?{limit_idx}"
            )
        } else {
            let order_by = build_order_by(sort, "m.");
            format!(
                "SELECT
                    m.id, m.account_id, a.email AS account_email, m.folder_id, m.thread_id,
                    1 AS thread_count, m.from_name, m.from_addr, m.to_addrs, m.subject,
                    m.snippet, m.date, m.size_bytes, m.is_read, m.is_starred, m.has_attachments
                 FROM messages m
                 JOIN accounts a ON a.id = m.account_id
                 WHERE {where_sql}
                 ORDER BY {order_by}
                 LIMIT ?{limit_idx}"
            )
        };

        let mut param_refs: Vec<&dyn ToSql> = base_binds.iter().map(|b| b.as_ref()).collect();
        param_refs.push(&limit_i64);
        let mut stmt = conn.prepare(&sql)?;
        let items = stmt
            .query_map(param_refs.as_slice(), |row| {
                Ok(MessageListItem {
                    id: row.get(0)?,
                    account_id: row.get(1)?,
                    account_email: row.get(2)?,
                    folder_id: row.get(3)?,
                    thread_id: row.get(4)?,
                    thread_count: row.get(5)?,
                    from_name: row.get(6)?,
                    from_addr: row.get(7)?,
                    to_addrs: row.get(8)?,
                    subject: row.get(9)?,
                    snippet: row.get(10)?,
                    highlighted_snippet: None,
                    date: row.get(11)?,
                    size_bytes: row.get(12)?,
                    is_read: row.get::<_, i64>(13)? != 0,
                    is_starred: row.get::<_, i64>(14)? != 0,
                    has_attachments: row.get::<_, i64>(15)? != 0,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        return Ok(MessageListPage {
            items,
            total,
            total_is_estimate: false,
            query_ms: started.elapsed().as_millis() as u64,
        });
    }

    let hits = tantivy_hits.unwrap();
    if hits.is_empty() {
        return Ok(MessageListPage {
            items: Vec::new(),
            total: 0,
            total_is_estimate: false,
            query_ms: started.elapsed().as_millis() as u64,
        });
    }

    let mut snippet_map: HashMap<i64, Option<String>> = HashMap::with_capacity(hits.len());
    let mut rank_map: HashMap<i64, usize> = HashMap::with_capacity(hits.len());
    for (idx, (msg_id, snippet)) in hits.iter().enumerate() {
        snippet_map.insert(*msg_id, snippet.clone());
        rank_map.entry(*msg_id).or_insert(idx);
    }

    // Wrap all chunk reads and optional thread aggregation in a single SQLite read transaction
    // so every chunk observes one consistent WAL snapshot.
    let tx = conn.unchecked_transaction()?;

    let mut items: Vec<MessageListItem> = Vec::new();
    for chunk in hits.chunks(500) {
        let mut chunk_where = base_where.clone();
        let mut placeholders = Vec::with_capacity(chunk.len());
        let start_idx = base_binds.len() + 1;
        for (i, _) in chunk.iter().enumerate() {
            placeholders.push(format!("?{}", start_idx + i));
        }
        chunk_where.push(format!("m.id IN ({})", placeholders.join(",")));

        let sql = format!(
            "SELECT
                m.id, m.account_id, a.email AS account_email, m.folder_id, m.thread_id,
                1 AS thread_count, m.from_name, m.from_addr, m.to_addrs, m.subject,
                m.snippet, m.date, m.size_bytes, m.is_read, m.is_starred, m.has_attachments
             FROM messages m
             JOIN accounts a ON a.id = m.account_id
             WHERE {}",
            chunk_where.join(" AND ")
        );

        let mut param_refs: Vec<&dyn ToSql> = base_binds.iter().map(|b| b.as_ref()).collect();
        for (msg_id, _) in chunk {
            param_refs.push(msg_id);
        }

        let mut stmt = tx.prepare(&sql)?;
        let chunk_items = stmt
            .query_map(param_refs.as_slice(), |row| {
                let id: i64 = row.get(0)?;
                Ok(MessageListItem {
                    id,
                    account_id: row.get(1)?,
                    account_email: row.get(2)?,
                    folder_id: row.get(3)?,
                    thread_id: row.get(4)?,
                    thread_count: row.get(5)?,
                    from_name: row.get(6)?,
                    from_addr: row.get(7)?,
                    to_addrs: row.get(8)?,
                    subject: row.get(9)?,
                    snippet: row.get(10)?,
                    highlighted_snippet: snippet_map.get(&id).cloned().flatten(),
                    date: row.get(11)?,
                    size_bytes: row.get(12)?,
                    is_read: row.get::<_, i64>(13)? != 0,
                    is_starred: row.get::<_, i64>(14)? != 0,
                    has_attachments: row.get::<_, i64>(15)? != 0,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        items.extend(chunk_items);
    }

    // Group matching hits by (account_id, thread_id) when threaded view is active,
    // and compute complete thread aggregates from SQLite inside the same WAL snapshot.
    if threaded {
        items.sort_by_key(|item| rank_map.get(&item.id).copied().unwrap_or(usize::MAX));
        let mut seen_threads: HashSet<(i64, String)> =
            HashSet::new();
        let mut deduped: Vec<MessageListItem> = Vec::with_capacity(items.len());
        for item in items {
            let key = (item.account_id, item.thread_id.clone());
            if seen_threads.insert(key) {
                deduped.push(item);
            }
        }

        // Hydrate thread metadata using the same live filter scope (`base_where`) as the
        // filter-only search path so both paths follow one consistent metadata policy.
        let agg_sql = format!(
            "SELECT COUNT(*), MIN(m.is_read), MAX(m.is_starred), MAX(m.has_attachments), MAX(m.date)
             FROM messages m
             WHERE {} AND m.account_id = ?{} AND m.thread_id = ?{}",
            base_where.join(" AND "),
            base_binds.len() + 1,
            base_binds.len() + 2
        );
        let mut agg_stmt = tx.prepare(&agg_sql)?;
        for rep in &mut deduped {
            let mut agg_params: Vec<&dyn ToSql> = base_binds.iter().map(|b| b.as_ref()).collect();
            agg_params.push(&rep.account_id);
            agg_params.push(&rep.thread_id);
            if let Ok((cnt, min_read, max_star, max_att, max_date)) = agg_stmt.query_row(
                agg_params.as_slice(),
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, Option<i64>>(1)?,
                        r.get::<_, Option<i64>>(2)?,
                        r.get::<_, Option<i64>>(3)?,
                        r.get::<_, Option<i64>>(4)?,
                    ))
                },
            ) {
                if cnt > 0 {
                    rep.thread_count = cnt;
                    if let Some(v) = min_read {
                        rep.is_read = v != 0;
                    }
                    if let Some(v) = max_star {
                        rep.is_starred = v != 0;
                    }
                    if let Some(v) = max_att {
                        rep.has_attachments = v != 0;
                    }
                    if let Some(v) = max_date {
                        rep.date = v;
                    }
                }
            }
        }
        items = deduped;
    }

    drop(tx);

    // Apply relevance order (default) or explicit user sort BEFORE truncating to `limit`.
    // Uses ASCII case-folding to match SQLite's built-in LOWER(...) collation.
    if sort.is_empty() {
        items.sort_by_key(|item| rank_map.get(&item.id).copied().unwrap_or(usize::MAX));
    } else {
        items.sort_by(|a, b| {
            for key in sort {
                let ord = match key.column {
                    SortColumn::IsRead => a.is_read.cmp(&b.is_read),
                    SortColumn::IsStarred => a.is_starred.cmp(&b.is_starred),
                    SortColumn::From => {
                        let fa = if a.from_name.is_empty() {
                            &a.from_addr
                        } else {
                            &a.from_name
                        };
                        let fb = if b.from_name.is_empty() {
                            &b.from_addr
                        } else {
                            &b.from_name
                        };
                        fa.to_ascii_lowercase().cmp(&fb.to_ascii_lowercase())
                    }
                    SortColumn::Subject => a
                        .subject
                        .to_ascii_lowercase()
                        .cmp(&b.subject.to_ascii_lowercase()),
                    SortColumn::Date => a.date.cmp(&b.date),
                    SortColumn::Size => a.size_bytes.cmp(&b.size_bytes),
                    SortColumn::HasAttachments => a.has_attachments.cmp(&b.has_attachments),
                };
                let directed = match key.direction {
                    SortDirection::Asc => ord,
                    SortDirection::Desc => ord.reverse(),
                };
                if directed != std::cmp::Ordering::Equal {
                    return directed;
                }
            }
            b.date.cmp(&a.date).then_with(|| b.id.cmp(&a.id))
        });
    }

    let total = items.len() as i64;
    items.truncate(limit_clamped);
    Ok(MessageListPage {
        items,
        total,
        total_is_estimate: false,
        query_ms: started.elapsed().as_millis() as u64,
    })
}

pub fn get_message_detail(conn: &Connection, message_id: i64) -> AppResult<MessageDetail> {
    let mut detail = conn
        .query_row(
            "SELECT m.id, m.account_id, a.email, m.folder_id, m.thread_id, m.message_id_header,
                    m.from_name, m.from_addr, m.to_addrs, m.cc_addrs, m.subject,
                    m.body_text, m.body_html, m.date, m.size_bytes,
                    m.is_read, m.is_starred, m.has_attachments, m.is_partial, m.reply_to
             FROM messages m
             JOIN accounts a ON a.id = m.account_id
             WHERE m.id = ?1 AND m.is_deleted = 0",
            [message_id],
            |row| {
                Ok(MessageDetail {
                    id: row.get(0)?,
                    account_id: row.get(1)?,
                    account_email: row.get(2)?,
                    folder_id: row.get(3)?,
                    thread_id: row.get(4)?,
                    message_id_header: row.get(5)?,
                    from_name: row.get(6)?,
                    from_addr: row.get(7)?,
                    to_addrs: row.get(8)?,
                    cc_addrs: row.get(9)?,
                    subject: row.get(10)?,
                    body_text: row.get(11)?,
                    body_html: row.get(12)?,
                    date: row.get(13)?,
                    size_bytes: row.get(14)?,
                    is_read: row.get::<_, i64>(15)? != 0,
                    is_starred: row.get::<_, i64>(16)? != 0,
                    has_attachments: row.get::<_, i64>(17)? != 0,
                    is_partial: row.get::<_, i64>(18)? != 0,
                    reply_to: row.get(19)?,
                    attachments: Vec::new(),
                })
            },
        )
        .map_err(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => {
                AppError::NotFound(format!("Message {message_id} not found"))
            }
            other => AppError::Db(other),
        })?;

    detail.attachments = get_attachments(conn, message_id)?;
    Ok(detail)
}

/// The newest messages of a conversation that `opened_id` was opened from. Those in Spam and Trash
/// are left out unless it was opened there, as anyone can claim to reply to a conversation.
pub fn get_thread_messages(
    conn: &Connection,
    account_id: i64,
    thread_id: &str,
    opened_id: i64,
) -> AppResult<Vec<MessageDetail>> {
    let mut stmt = conn.prepare(&format!(
        "WITH shown AS (
            SELECT id FROM messages
            WHERE account_id = ?1 AND is_deleted = 0
              -- It can have moved to another conversation since it was opened.
              AND thread_id = COALESCE(
                    (SELECT thread_id FROM messages WHERE id = ?3 AND account_id = ?1), ?2)
              AND (folder_id NOT IN {HIDDEN_FOLDERS}
                   OR folder_id = (SELECT folder_id FROM messages WHERE id = ?3))
            ORDER BY id = ?3 DESC, date DESC, id DESC
            LIMIT {MAX_THREAD_MESSAGES}
         )
         SELECT m.id, m.account_id, a.email, m.folder_id, m.thread_id, m.message_id_header,
                m.from_name, m.from_addr, m.to_addrs, m.cc_addrs, m.subject,
                m.body_text, m.body_html, m.date, m.size_bytes,
                m.is_read, m.is_starred, m.has_attachments, m.is_partial, m.reply_to
         FROM messages m
         JOIN accounts a ON a.id = m.account_id
         WHERE m.id IN (SELECT id FROM shown)
         ORDER BY m.date ASC, m.id ASC"
    ))?;

    let mut messages = stmt
        .query_map(params![account_id, thread_id, opened_id], |row| {
            Ok(MessageDetail {
                id: row.get(0)?,
                account_id: row.get(1)?,
                account_email: row.get(2)?,
                folder_id: row.get(3)?,
                thread_id: row.get(4)?,
                message_id_header: row.get(5)?,
                from_name: row.get(6)?,
                from_addr: row.get(7)?,
                to_addrs: row.get(8)?,
                cc_addrs: row.get(9)?,
                subject: row.get(10)?,
                body_text: row.get(11)?,
                body_html: row.get(12)?,
                date: row.get(13)?,
                size_bytes: row.get(14)?,
                is_read: row.get::<_, i64>(15)? != 0,
                is_starred: row.get::<_, i64>(16)? != 0,
                has_attachments: row.get::<_, i64>(17)? != 0,
                is_partial: row.get::<_, i64>(18)? != 0,
                    reply_to: row.get(19)?,
                attachments: Vec::new(),
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    for msg in &mut messages {
        if msg.has_attachments {
            msg.attachments = get_attachments(conn, msg.id)?;
        }
    }

    Ok(messages)
}

fn get_attachments(conn: &Connection, message_id: i64) -> AppResult<Vec<AttachmentInfo>> {
    let mut stmt = conn.prepare(
        "SELECT id, message_id, filename, content_type, size_bytes, is_inline
         FROM attachments
         WHERE message_id = ?1
         ORDER BY id ASC",
    )?;
    let rows = stmt
        .query_map([message_id], |row| {
            let raw_name: String = row.get(2)?;
            let safe_name = crate::security::sanitize_attachment_filename(&raw_name);
            let is_high_risk = crate::security::is_high_risk_attachment(&safe_name);
            Ok(AttachmentInfo {
                id: row.get(0)?,
                message_id: row.get(1)?,
                filename: safe_name,
                content_type: row.get(3)?,
                size_bytes: row.get(4)?,
                is_inline: row.get::<_, i64>(5)? != 0,
                is_high_risk,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

pub fn set_messages_read(conn: &mut Connection, ids: &[i64], is_read: bool) -> AppResult<usize> {
    if ids.is_empty() {
        return Ok(0);
    }
    let tx = conn.transaction()?;
    let mut updated = 0;
    let val = if is_read { 1i64 } else { 0i64 };
    {
        let mut stmt = tx.prepare_cached("UPDATE messages SET is_read = ?1 WHERE id = ?2")?;
        for id in ids {
            updated += stmt.execute(params![val, id])?;
            enqueue(&tx, *id, Change::Read)?;
        }
    }
    tx.commit()?;
    Ok(updated)
}

pub fn set_thread_read(
    conn: &mut Connection,
    account_id: i64,
    thread_id: &str,
    is_read: bool,
    folder_id: Option<i64>,
    folder_role: Option<&str>,
) -> AppResult<usize> {
    let tx = conn.transaction()?;
    // A folder id wins over a role; with neither, the whole thread is updated.
    let ids: Vec<i64> = tx
        .prepare_cached(&format!(
            "UPDATE messages AS m SET is_read = ?1
             WHERE account_id = ?2 AND thread_id = ?3 AND is_deleted = 0
               AND CASE
                 WHEN ?4 IS NOT NULL THEN {}
                 WHEN ?5 IS NULL THEN 1
                 WHEN ?5 = 'starred' THEN is_starred = 1
                 WHEN ?5 = 'all' THEN folder_id IN
                   (SELECT id FROM folders WHERE role NOT IN ('trash', 'spam'))
                 ELSE {}
               END
             RETURNING id",
            in_folder_sql("id = ?4"),
            in_folder_sql("role = ?5")
        ))?
        .query_map(
            params![is_read, account_id, thread_id, folder_id, folder_role],
            |r| r.get(0),
        )?
        .collect::<Result<_, _>>()?;
    for id in &ids {
        enqueue(&tx, *id, Change::Read)?;
    }
    tx.commit()?;
    Ok(ids.len())
}

pub fn set_messages_starred(
    conn: &mut Connection,
    ids: &[i64],
    is_starred: bool,
) -> AppResult<usize> {
    if ids.is_empty() {
        return Ok(0);
    }
    let tx = conn.transaction()?;
    let mut updated = 0;
    let val = if is_starred { 1i64 } else { 0i64 };
    {
        let mut stmt = tx.prepare_cached("UPDATE messages SET is_starred = ?1 WHERE id = ?2")?;
        for id in ids {
            updated += stmt.execute(params![val, id])?;
            enqueue(&tx, *id, Change::Star)?;
        }
    }
    tx.commit()?;
    Ok(updated)
}

pub fn archive_messages(conn: &mut Connection, ids: &[i64]) -> AppResult<usize> {
    if ids.is_empty() {
        return Ok(0);
    }
    let tx = conn.transaction()?;
    let mut updated = 0;
    {
        let mut stmt = tx.prepare_cached(
            "UPDATE messages
             SET folder_id = (
                 SELECT f.id FROM folders f
                 WHERE f.account_id = messages.account_id AND f.role = 'archive'
                 LIMIT 1
             )
             WHERE id = ?1
               AND EXISTS (
                   SELECT 1 FROM folders f
                   WHERE f.account_id = messages.account_id AND f.role = 'archive'
               )",
        )?;
        for id in ids {
            super::sync_store::leave_spam(&tx, *id)?;
            let changed = stmt.execute([id])?;
            if changed > 0 {
                enqueue(&tx, *id, Change::Location)?;
            }
            updated += changed;
        }
    }
    tx.commit()?;
    Ok(updated)
}

/// Moves messages to Trash when `from_trash == false`, or soft-deletes messages already in Trash
/// when `from_trash == true`. Separating the two transitions prevents repeated Inbox Delete
/// actions from accidentally skipping Trash.
pub fn delete_messages(conn: &mut Connection, ids: &[i64], from_trash: bool) -> AppResult<usize> {
    if ids.is_empty() {
        return Ok(0);
    }
    let tx = conn.transaction()?;
    let mut updated = 0;
    {
        if from_trash {
            let mut soft_delete = tx.prepare_cached(
                "UPDATE messages
                 SET is_deleted = 1
                 WHERE id = ?1
                   AND folder_id IN (SELECT id FROM folders WHERE role = 'trash')",
            )?;
            for id in ids {
                let changed = soft_delete.execute([id])?;
                if changed > 0 {
                    enqueue(&tx, *id, Change::Location)?;
                }
                updated += changed;
            }
        } else {
            let mut move_to_trash = tx.prepare_cached(
                "UPDATE messages
                 SET folder_id = (
                     SELECT f.id FROM folders f
                     WHERE f.account_id = messages.account_id AND f.role = 'trash'
                     LIMIT 1
                 )
                 WHERE id = ?1
                   AND is_deleted = 0
                   AND folder_id NOT IN (SELECT id FROM folders WHERE role = 'trash')
                   AND EXISTS (
                       SELECT 1 FROM folders f
                       WHERE f.account_id = messages.account_id AND f.role = 'trash'
                   )",
            )?;
            for id in ids {
                let changed = move_to_trash.execute([id])?;
                if changed > 0 {
                    enqueue(&tx, *id, Change::Location)?;
                }
                updated += changed;
            }
        }
    }
    tx.commit()?;
    Ok(updated)
}

pub fn save_draft(conn: &Connection, input: &DraftInput) -> AppResult<Draft> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    let draft = save_draft_in(&tx, input)?;
    tx.commit()?;
    Ok(draft)
}

fn save_draft_in(conn: &Connection, input: &DraftInput) -> AppResult<Draft> {
    let now = chrono::Utc::now().timestamp();
    let id = if let Some(existing_id) = input.id {
        let moved = conn.prepare("SELECT 1 FROM drafts WHERE id = ?1 AND account_id <> ?2")?
            .exists([existing_id, input.account_id])?;
        if moved {
            draft_sync::change_account(conn, existing_id)?;
        }
        let affected = conn.execute(
            "UPDATE drafts
             SET account_id = ?1, reply_to_message_id = ?2, mode = ?3,
                 to_addrs = ?4, cc_addrs = ?5, bcc_addrs = ?6,
                 subject = ?7, body_html = ?8, body_text = ?9, updated_at = ?10,
                 -- Only ever cleared: this may have been read before the files were attached.
                 forward_files_from = CASE WHEN ?11 IS NOT NULL THEN forward_files_from END
             WHERE id = ?12",
            params![
                input.account_id,
                input.reply_to_message_id,
                input.mode,
                input.to_addrs,
                input.cc_addrs,
                input.bcc_addrs,
                input.subject,
                input.body_html,
                input.body_text,
                now,
                input.forward_files_from,
                existing_id
            ],
        )?;
        if affected == 0 {
            return Err(AppError::NotFound(format!(
                "Draft {existing_id} not found"
            )));
        }
        existing_id
    } else {
        conn.execute(
            "INSERT INTO drafts (
                account_id, reply_to_message_id, mode, to_addrs, cc_addrs, bcc_addrs,
                subject, body_html, body_text, updated_at, changed_at, forward_files_from, id
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10, ?11,
                -- Never reused, so finishing a send can't delete a newer draft.
                MAX(?12, (SELECT COALESCE(MAX(id), 0) + 1 FROM drafts)))",
            params![
                input.account_id,
                input.reply_to_message_id,
                input.mode,
                input.to_addrs,
                input.cc_addrs,
                input.bcc_addrs,
                input.subject,
                input.body_html,
                input.body_text,
                now,
                input.forward_files_from,
                min_new_id()
            ],
        )?;
        conn.last_insert_rowid()
    };

    get_draft(conn, id)
}

pub fn list_drafts(conn: &Connection, account_id: Option<i64>) -> AppResult<Vec<Draft>> {
    let sql = if account_id.is_some() {
        "SELECT id, account_id, reply_to_message_id, mode, to_addrs, cc_addrs, bcc_addrs,
                subject, body_html, body_text, updated_at, forward_files_from, loses_formatting
         FROM drafts WHERE account_id = ?1 ORDER BY updated_at DESC"
    } else {
        "SELECT id, account_id, reply_to_message_id, mode, to_addrs, cc_addrs, bcc_addrs,
                subject, body_html, body_text, updated_at, forward_files_from, loses_formatting
         FROM drafts ORDER BY updated_at DESC"
    };
    let mut stmt = conn.prepare(sql)?;
    let map_row = |row: &rusqlite::Row<'_>| -> rusqlite::Result<Draft> {
        Ok(Draft {
            id: row.get(0)?,
            account_id: row.get(1)?,
            reply_to_message_id: row.get(2)?,
            mode: row.get(3)?,
            to_addrs: row.get(4)?,
            cc_addrs: row.get(5)?,
            bcc_addrs: row.get(6)?,
            subject: row.get(7)?,
            body_html: row.get(8)?,
            body_text: row.get(9)?,
            attachments: Vec::new(),
            updated_at: row.get(10)?,
            forward_files_from: row.get(11)?,
            loses_formatting: row.get(12)?,
        })
    };
    let mut rows = if let Some(aid) = account_id {
        stmt.query_map([aid], map_row)?
            .collect::<Result<Vec<_>, _>>()?
    } else {
        stmt.query_map([], map_row)?
            .collect::<Result<Vec<_>, _>>()?
    };
    for draft in &mut rows {
        draft.attachments = draft_files::list(conn, draft.id)?;
    }
    Ok(rows)
}

pub fn get_draft(conn: &Connection, draft_id: i64) -> AppResult<Draft> {
    let account_id: Option<i64> = conn
        .query_row("SELECT account_id FROM drafts WHERE id = ?1", [draft_id], |r| r.get(0))
        .optional()?;
    list_drafts(conn, account_id.or(Some(-1)))?
        .into_iter()
        .find(|d| d.id == draft_id)
        .ok_or_else(|| AppError::NotFound(format!("Draft {draft_id} not found")))
}

/// What a draft replies to. `None` if it isn't a reply, or the original has no Message-ID.
pub fn reply_context(conn: &Connection, draft_id: i64) -> AppResult<Option<ReplyContext>> {
    Ok(conn
        .query_row(
            "SELECT COALESCE(m.message_id_header, d.in_reply_to),
                    CASE WHEN m.message_id_header IS NULL THEN d.references_header
                         ELSE COALESCE(m.references_header, m.in_reply_to, '') END
             FROM drafts d LEFT JOIN messages m ON m.id = d.reply_to_message_id
             WHERE d.id = ?1 AND d.mode <> 'forward'
               AND COALESCE(m.message_id_header, d.in_reply_to) IS NOT NULL",
            [draft_id],
            |r| {
                Ok(ReplyContext {
                    message_id: r.get(0)?,
                    references: r.get(1)?,
                })
            },
        )
        .optional()?)
}

pub fn delete_draft(conn: &Connection, draft_id: i64) -> AppResult<()> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    draft_sync::delete(&tx, draft_id)?;
    tx.commit()?;
    Ok(())
}

pub fn any_draft_exists(conn: &Connection, ids: &HashSet<i64>) -> AppResult<bool> {
    let mut stmt = conn.prepare("SELECT 1 FROM drafts WHERE id = ?1")?;
    for id in ids {
        if stmt.exists([id])? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn autocomplete_addresses(
    conn: &Connection,
    prefix: &str,
    limit: i64,
) -> AppResult<Vec<AddressSuggestion>> {
    let pattern = format!("%{}%", prefix.trim().to_lowercase());
    let mut stmt = conn.prepare(&format!(
        "SELECT MAX(from_name) AS name, LOWER(from_addr) AS email, COUNT(*) AS freq
         FROM messages
         WHERE is_deleted = 0 AND folder_id NOT IN {HIDDEN_FOLDERS}
           AND (LOWER(from_addr) LIKE ?1 OR LOWER(from_name) LIKE ?1)
         GROUP BY LOWER(from_addr)
         ORDER BY freq DESC
         LIMIT 50"
    ))?;
    let mut rows = stmt
        .query_map([pattern], |row| {
            Ok(AddressSuggestion {
                name: row.get(0)?,
                email: row.get(1)?,
                frequency: row.get(2)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    // People the user writes to come first, so that a similar address can't take their place.
    let written_to: HashSet<String> = conn
        .prepare(&format!(
            "SELECT LOWER(m.to_addrs || ' ' || m.cc_addrs) FROM messages m
             WHERE {} ORDER BY m.date DESC LIMIT {RECENT_SENT}",
            in_folder_sql("role = 'sent'")
        ))?
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?
        .iter()
        .flat_map(|addresses| addresses.split([' ', ',', '<', '>']).map(str::to_string))
        .collect();
    rows.sort_by_key(|r: &AddressSuggestion| !written_to.contains(&r.email));
    rows.truncate(limit.clamp(1, 20) as usize);
    Ok(rows)
}

pub fn get_index_status(conn: &Connection) -> AppResult<IndexStatus> {
    let total_messages: i64 =
        conn.query_row("SELECT COUNT(*) FROM messages WHERE is_deleted = 0", [], |r| {
            r.get(0)
        })?;
    let pending_index: i64 = conn.query_row(
        "SELECT COUNT(*) FROM messages WHERE needs_index = 1",
        [],
        |r| r.get(0),
    )?;
    Ok(IndexStatus {
        total_messages,
        pending_index,
        indexed_messages: (total_messages - pending_index).max(0),
    })
}
