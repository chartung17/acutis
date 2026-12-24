use tauri::State;

use crate::db::{queries, seed};
use crate::error::{AppError, AppResult};
use crate::models::{IndexStatus, MessageDetail, MessageListPage, MessageListQuery};
use crate::AppState;

/// Queues are already saved, so failing to wake the sync task only delays the push.
async fn push_soon(state: &AppState) {
    if let Ok(sync) = state.sync() {
        if let Err(e) = sync.push_changes().await {
            tracing::warn!(error = %e, "could not start sending changes");
        }
    }
}

#[tauri::command]
pub async fn list_messages(
    state: State<'_, AppState>,
    query: MessageListQuery,
) -> AppResult<MessageListPage> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let conn = db.conn()?;
        queries::list_messages(&conn, &query)
    })
    .await
    .map_err(|e| AppError::InvalidInput(e.to_string()))?
}

#[tauri::command]
pub async fn get_message_detail(
    state: State<'_, AppState>,
    message_id: i64,
) -> AppResult<MessageDetail> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let conn = db.conn()?;
        queries::get_message_detail(&conn, message_id)
    })
    .await
    .map_err(|e| AppError::InvalidInput(e.to_string()))?
}

#[tauri::command]
pub async fn get_thread_messages(
    state: State<'_, AppState>,
    account_id: i64,
    thread_id: String,
    message_id: i64,
) -> AppResult<Vec<MessageDetail>> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let conn = db.conn()?;
        queries::get_thread_messages(&conn, account_id, &thread_id, message_id)
    })
    .await
    .map_err(|e| AppError::InvalidInput(e.to_string()))?
}

#[tauri::command]
pub async fn set_messages_read(
    state: State<'_, AppState>,
    ids: Vec<i64>,
    is_read: bool,
) -> AppResult<usize> {
    let _guard = state.mutation_lock.lock().await;
    let db = state.db.clone();
    let updated = tauri::async_runtime::spawn_blocking(move || {
        let mut conn = db.conn()?;
        queries::set_messages_read(&mut conn, &ids, is_read)
    })
    .await
    .map_err(|e| AppError::InvalidInput(e.to_string()))??;
    push_soon(&state).await;
    Ok(updated)
}

#[tauri::command]
pub async fn set_thread_read(
    state: State<'_, AppState>,
    account_id: i64,
    thread_id: String,
    is_read: bool,
    folder_id: Option<i64>,
    folder_role: Option<String>,
) -> AppResult<usize> {
    let _guard = state.mutation_lock.lock().await;
    let db = state.db.clone();
    let updated = tauri::async_runtime::spawn_blocking(move || {
        let mut conn = db.conn()?;
        queries::set_thread_read(
            &mut conn,
            account_id,
            &thread_id,
            is_read,
            folder_id,
            folder_role.as_deref(),
        )
    })
    .await
    .map_err(|e| AppError::InvalidInput(e.to_string()))??;
    push_soon(&state).await;
    Ok(updated)
}

#[tauri::command]
pub async fn set_messages_starred(
    state: State<'_, AppState>,
    ids: Vec<i64>,
    is_starred: bool,
) -> AppResult<usize> {
    let _guard = state.mutation_lock.lock().await;
    let db = state.db.clone();
    let updated = tauri::async_runtime::spawn_blocking(move || {
        let mut conn = db.conn()?;
        queries::set_messages_starred(&mut conn, &ids, is_starred)
    })
    .await
    .map_err(|e| AppError::InvalidInput(e.to_string()))??;
    push_soon(&state).await;
    Ok(updated)
}

#[tauri::command]
pub async fn archive_messages(state: State<'_, AppState>, ids: Vec<i64>) -> AppResult<usize> {
    let _guard = state.mutation_lock.lock().await;
    let db = state.db.clone();
    let updated = tauri::async_runtime::spawn_blocking(move || {
        let mut conn = db.conn()?;
        queries::archive_messages(&mut conn, &ids)
    })
    .await
    .map_err(|e| AppError::InvalidInput(e.to_string()))??;
    push_soon(&state).await;
    Ok(updated)
}

#[tauri::command]
pub async fn delete_messages(
    state: State<'_, AppState>,
    ids: Vec<i64>,
    from_trash: Option<bool>,
) -> AppResult<usize> {
    let _guard = state.mutation_lock.lock().await;
    let db = state.db.clone();
    let delete_from_trash = from_trash.unwrap_or(false);
    let updated = tauri::async_runtime::spawn_blocking(move || {
        let mut conn = db.conn()?;
        queries::delete_messages(&mut conn, &ids, delete_from_trash)
    })
    .await
    .map_err(|e| AppError::InvalidInput(e.to_string()))??;
    push_soon(&state).await;
    Ok(updated)
}

#[tauri::command]
pub async fn seed_mock_messages(state: State<'_, AppState>, count: usize) -> AppResult<usize> {
    let db = state.db.clone();
    let search = state.search.clone();
    let clamped = count.clamp(1, 200_000);

    let inserted = tauri::async_runtime::spawn_blocking(move || {
        let mut conn = db.conn()?;
        seed::seed_messages(&mut conn, clamped)
    })
    .await
    .map_err(|e| AppError::InvalidInput(e.to_string()))??;

    // Wake background Tantivy indexer immediately
    search.notify_indexer();
    Ok(inserted)
}

#[tauri::command]
pub async fn get_index_status(state: State<'_, AppState>) -> AppResult<IndexStatus> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let conn = db.conn()?;
        queries::get_index_status(&conn)
    })
    .await
    .map_err(|e| AppError::InvalidInput(e.to_string()))?
}
