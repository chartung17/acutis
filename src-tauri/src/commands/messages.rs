use tauri::State;

use crate::db::{queries, seed};
use crate::error::AppResult;
use crate::models::{IndexStatus, MessageDetail, MessageListPage, MessageListQuery};
use crate::AppState;

#[tauri::command]
pub fn list_messages(
    state: State<'_, AppState>,
    query: MessageListQuery,
) -> AppResult<MessageListPage> {
    let conn = state.db.conn()?;
    queries::list_messages(&conn, &query)
}

#[tauri::command]
pub fn get_message_detail(
    state: State<'_, AppState>,
    message_id: i64,
) -> AppResult<MessageDetail> {
    let conn = state.db.conn()?;
    queries::get_message_detail(&conn, message_id)
}

#[tauri::command]
pub fn get_thread_messages(
    state: State<'_, AppState>,
    account_id: i64,
    thread_id: String,
) -> AppResult<Vec<MessageDetail>> {
    let conn = state.db.conn()?;
    queries::get_thread_messages(&conn, account_id, &thread_id)
}

#[tauri::command]
pub fn set_messages_read(
    state: State<'_, AppState>,
    ids: Vec<i64>,
    is_read: bool,
) -> AppResult<usize> {
    let mut conn = state.db.conn()?;
    queries::set_messages_read(&mut conn, &ids, is_read)
}

#[tauri::command]
pub fn set_messages_starred(
    state: State<'_, AppState>,
    ids: Vec<i64>,
    is_starred: bool,
) -> AppResult<usize> {
    let mut conn = state.db.conn()?;
    queries::set_messages_starred(&mut conn, &ids, is_starred)
}

#[tauri::command]
pub fn archive_messages(state: State<'_, AppState>, ids: Vec<i64>) -> AppResult<usize> {
    let mut conn = state.db.conn()?;
    queries::archive_messages(&mut conn, &ids)
}

#[tauri::command]
pub fn delete_messages(state: State<'_, AppState>, ids: Vec<i64>) -> AppResult<usize> {
    let mut conn = state.db.conn()?;
    queries::delete_messages(&mut conn, &ids)
}

#[tauri::command]
pub async fn seed_mock_messages(state: State<'_, AppState>, count: usize) -> AppResult<usize> {
    let db = state.db.clone();
    let search = state.search.clone();
    let clamped = count.clamp(1, 200_000);

    let inserted = tokio::task::spawn_blocking(move || {
        let mut conn = db.conn()?;
        seed::seed_messages(&mut conn, clamped)
    })
    .await
    .map_err(|e| crate::error::AppError::InvalidInput(e.to_string()))??;

    // Wake background Tantivy indexer immediately
    search.notify_indexer();
    Ok(inserted)
}

#[tauri::command]
pub fn get_index_status(state: State<'_, AppState>) -> AppResult<IndexStatus> {
    let conn = state.db.conn()?;
    queries::get_index_status(&conn)
}
