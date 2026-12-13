use std::collections::HashMap;
use std::time::Instant;

use rusqlite::{params, Connection, ToSql};

use crate::error::{AppError, AppResult};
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

pub fn list_accounts(conn: &Connection) -> AppResult<Vec<Account>> {
    let mut stmt = conn.prepare(
        "SELECT id, email, display_name, provider, imap_host, imap_port,
                smtp_host, smtp_port, auth_type, is_enabled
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

    let rows = if let Some(aid) = account_id {
        stmt.query_map([aid], map_row)?
            .collect::<Result<Vec<_>, _>>()?
    } else {
        stmt.query_map([], map_row)?
            .collect::<Result<Vec<_>, _>>()?
    };

    Ok(rows)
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
        where_clauses.push(format!("m.folder_id = ?{}", bind_values.len()));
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
                    where_clauses.push(format!("f.role = ?{}", bind_values.len()));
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
        query_ms: started.elapsed().as_millis() as u64,
    })
}

/// Step 2 of the two-step search architecture:
/// Hydrates Tantivy-matched `message_id`s from SQLite and applies live mutable filters
/// (`is_read`, `is_starred`, `has_attachments`, `folder_id`, `is_deleted = 0`).
/// If `tantivy_hits` is `None`, runs a pure SQLite filter query (e.g. `is:unread has:attachment`).
pub fn hydrate_search_results(
    conn: &Connection,
    tantivy_hits: Option<&[(i64, Option<String>)]>,
    filters: &LiveSearchFilters,
    sort: &[SortKey],
    limit: usize,
) -> AppResult<MessageListPage> {
    let started = Instant::now();

    let mut where_clauses = vec!["m.is_deleted = 0".to_string()];
    let mut bind_values: Vec<Box<dyn ToSql>> = Vec::new();

    if let Some(aid) = filters.account_id {
        bind_values.push(Box::new(aid));
        where_clauses.push(format!("m.account_id = ?{}", bind_values.len()));
    }
    if let Some(fid) = filters.folder_id {
        bind_values.push(Box::new(fid));
        where_clauses.push(format!("m.folder_id = ?{}", bind_values.len()));
    }
    if let Some(is_read) = filters.is_read {
        bind_values.push(Box::new(if is_read { 1i64 } else { 0i64 }));
        where_clauses.push(format!("m.is_read = ?{}", bind_values.len()));
    }
    if let Some(is_starred) = filters.is_starred {
        bind_values.push(Box::new(if is_starred { 1i64 } else { 0i64 }));
        where_clauses.push(format!("m.is_starred = ?{}", bind_values.len()));
    }
    if let Some(has_att) = filters.has_attachments {
        bind_values.push(Box::new(if has_att { 1i64 } else { 0i64 }));
        where_clauses.push(format!("m.has_attachments = ?{}", bind_values.len()));
    }
    if let Some(before) = filters.before_ts {
        bind_values.push(Box::new(before));
        where_clauses.push(format!("m.date <= ?{}", bind_values.len()));
    }
    if let Some(after) = filters.after_ts {
        bind_values.push(Box::new(after));
        where_clauses.push(format!("m.date >= ?{}", bind_values.len()));
    }

    let mut snippet_map: HashMap<i64, Option<String>> = HashMap::new();
    let mut rank_map: HashMap<i64, usize> = HashMap::new();

    if let Some(hits) = tantivy_hits {
        if hits.is_empty() {
            return Ok(MessageListPage {
                items: Vec::new(),
                total: 0,
                query_ms: started.elapsed().as_millis() as u64,
            });
        }
        let mut placeholders = Vec::with_capacity(hits.len());
        for (idx, (msg_id, snippet)) in hits.iter().enumerate() {
            bind_values.push(Box::new(*msg_id));
            placeholders.push(format!("?{}", bind_values.len()));
            snippet_map.insert(*msg_id, snippet.clone());
            rank_map.insert(*msg_id, idx);
        }
        where_clauses.push(format!("m.id IN ({})", placeholders.join(",")));
    }

    let where_sql = where_clauses.join(" AND ");
    let order_clause = if tantivy_hits.is_some() && sort.is_empty() {
        "m.date DESC".to_string()
    } else {
        build_order_by(sort, "m.")
    };

    let limit_i64 = (limit.clamp(1, 2000)) as i64;
    bind_values.push(Box::new(limit_i64));
    let limit_param_idx = bind_values.len();

    let sql = format!(
        "SELECT
            m.id, m.account_id, a.email AS account_email, m.folder_id, m.thread_id,
            1 AS thread_count, m.from_name, m.from_addr, m.to_addrs, m.subject,
            m.snippet, m.date, m.size_bytes, m.is_read, m.is_starred, m.has_attachments
         FROM messages m
         JOIN accounts a ON a.id = m.account_id
         WHERE {where_sql}
         ORDER BY {order_clause}
         LIMIT ?{limit_param_idx}"
    );

    let param_refs: Vec<&dyn ToSql> = bind_values.iter().map(|b| b.as_ref()).collect();
    let mut stmt = conn.prepare(&sql)?;
    let mut items = stmt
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

    // Preserve Tantivy relevance order when user has not explicitly sorted search results
    if tantivy_hits.is_some() && sort.is_empty() {
        items.sort_by_key(|item| rank_map.get(&item.id).copied().unwrap_or(usize::MAX));
    }

    let total = items.len() as i64;
    Ok(MessageListPage {
        items,
        total,
        query_ms: started.elapsed().as_millis() as u64,
    })
}

pub fn get_message_detail(conn: &Connection, message_id: i64) -> AppResult<MessageDetail> {
    let mut detail = conn
        .query_row(
            "SELECT m.id, m.account_id, a.email, m.folder_id, m.thread_id, m.message_id_header,
                    m.from_name, m.from_addr, m.to_addrs, m.cc_addrs, m.subject,
                    m.body_text, m.body_html, m.date, m.size_bytes,
                    m.is_read, m.is_starred, m.has_attachments
             FROM messages m
             JOIN accounts a ON a.id = m.account_id
             WHERE m.id = ?1",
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

pub fn get_thread_messages(
    conn: &Connection,
    account_id: i64,
    thread_id: &str,
) -> AppResult<Vec<MessageDetail>> {
    let mut stmt = conn.prepare(
        "SELECT m.id, m.account_id, a.email, m.folder_id, m.thread_id, m.message_id_header,
                m.from_name, m.from_addr, m.to_addrs, m.cc_addrs, m.subject,
                m.body_text, m.body_html, m.date, m.size_bytes,
                m.is_read, m.is_starred, m.has_attachments
         FROM messages m
         JOIN accounts a ON a.id = m.account_id
         WHERE m.account_id = ?1 AND m.thread_id = ?2 AND m.is_deleted = 0
         ORDER BY m.date ASC, m.id ASC",
    )?;

    let mut messages = stmt
        .query_map(params![account_id, thread_id], |row| {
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
        }
    }
    tx.commit()?;
    Ok(updated)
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
            updated += stmt.execute([id])?;
        }
    }
    tx.commit()?;
    Ok(updated)
}

pub fn delete_messages(conn: &mut Connection, ids: &[i64]) -> AppResult<usize> {
    if ids.is_empty() {
        return Ok(0);
    }
    let tx = conn.transaction()?;
    let mut updated = 0;
    {
        // If already in Trash, mark is_deleted = 1; otherwise move to Trash.
        let mut soft_delete = tx.prepare_cached(
            "UPDATE messages
             SET is_deleted = 1
             WHERE id = ?1
               AND folder_id IN (SELECT id FROM folders WHERE role = 'trash')",
        )?;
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
            let n = soft_delete.execute([id])?;
            if n > 0 {
                updated += n;
            } else {
                updated += move_to_trash.execute([id])?;
            }
        }
    }
    tx.commit()?;
    Ok(updated)
}

pub fn save_draft(conn: &Connection, input: &DraftInput) -> AppResult<Draft> {
    let now = chrono::Utc::now().timestamp();
    let id = if let Some(existing_id) = input.id {
        conn.execute(
            "UPDATE drafts
             SET account_id = ?1, reply_to_message_id = ?2, mode = ?3,
                 to_addrs = ?4, cc_addrs = ?5, bcc_addrs = ?6,
                 subject = ?7, body_html = ?8, body_text = ?9,
                 attachments_json = ?10, updated_at = ?11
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
                input.attachments_json,
                now,
                existing_id
            ],
        )?;
        existing_id
    } else {
        conn.execute(
            "INSERT INTO drafts (
                account_id, reply_to_message_id, mode, to_addrs, cc_addrs, bcc_addrs,
                subject, body_html, body_text, attachments_json, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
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
                input.attachments_json,
                now
            ],
        )?;
        conn.last_insert_rowid()
    };

    Ok(Draft {
        id,
        account_id: input.account_id,
        reply_to_message_id: input.reply_to_message_id,
        mode: input.mode.clone(),
        to_addrs: input.to_addrs.clone(),
        cc_addrs: input.cc_addrs.clone(),
        bcc_addrs: input.bcc_addrs.clone(),
        subject: input.subject.clone(),
        body_html: input.body_html.clone(),
        body_text: input.body_text.clone(),
        attachments_json: input.attachments_json.clone(),
        updated_at: now,
    })
}

pub fn list_drafts(conn: &Connection, account_id: Option<i64>) -> AppResult<Vec<Draft>> {
    let sql = if account_id.is_some() {
        "SELECT id, account_id, reply_to_message_id, mode, to_addrs, cc_addrs, bcc_addrs,
                subject, body_html, body_text, attachments_json, updated_at
         FROM drafts WHERE account_id = ?1 ORDER BY updated_at DESC"
    } else {
        "SELECT id, account_id, reply_to_message_id, mode, to_addrs, cc_addrs, bcc_addrs,
                subject, body_html, body_text, attachments_json, updated_at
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
            attachments_json: row.get(10)?,
            updated_at: row.get(11)?,
        })
    };
    let rows = if let Some(aid) = account_id {
        stmt.query_map([aid], map_row)?
            .collect::<Result<Vec<_>, _>>()?
    } else {
        stmt.query_map([], map_row)?
            .collect::<Result<Vec<_>, _>>()?
    };
    Ok(rows)
}

pub fn delete_draft(conn: &Connection, draft_id: i64) -> AppResult<()> {
    conn.execute("DELETE FROM drafts WHERE id = ?1", [draft_id])?;
    Ok(())
}

pub fn autocomplete_addresses(
    conn: &Connection,
    prefix: &str,
    limit: i64,
) -> AppResult<Vec<AddressSuggestion>> {
    let pattern = format!("%{}%", prefix.trim().to_lowercase());
    let mut stmt = conn.prepare(
        "SELECT MAX(from_name) AS name, LOWER(from_addr) AS email, COUNT(*) AS freq
         FROM messages
         WHERE is_deleted = 0
           AND (LOWER(from_addr) LIKE ?1 OR LOWER(from_name) LIKE ?1)
         GROUP BY LOWER(from_addr)
         ORDER BY freq DESC
         LIMIT ?2",
    )?;
    let rows = stmt
        .query_map(params![pattern, limit.clamp(1, 20)], |row| {
            Ok(AddressSuggestion {
                name: row.get(0)?,
                email: row.get(1)?,
                frequency: row.get(2)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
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
