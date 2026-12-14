use tauri::State;

use crate::db::queries;
use crate::error::{AppError, AppResult};
use crate::models::{AddressSuggestion, Draft, DraftInput};
use crate::AppState;

#[tauri::command]
pub async fn save_draft(state: State<'_, AppState>, input: DraftInput) -> AppResult<Draft> {
    let _guard = state.mutation_lock.lock().await;
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let conn = db.conn()?;
        queries::save_draft(&conn, &input)
    })
    .await
    .map_err(|e| AppError::InvalidInput(e.to_string()))?
}

#[tauri::command]
pub async fn list_drafts(
    state: State<'_, AppState>,
    account_id: Option<i64>,
) -> AppResult<Vec<Draft>> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let conn = db.conn()?;
        queries::list_drafts(&conn, account_id)
    })
    .await
    .map_err(|e| AppError::InvalidInput(e.to_string()))?
}

#[tauri::command]
pub async fn delete_draft(state: State<'_, AppState>, draft_id: i64) -> AppResult<()> {
    let _guard = state.mutation_lock.lock().await;
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let conn = db.conn()?;
        queries::delete_draft(&conn, draft_id)
    })
    .await
    .map_err(|e| AppError::InvalidInput(e.to_string()))?
}

#[tauri::command]
pub async fn autocomplete_addresses(
    state: State<'_, AppState>,
    prefix: String,
    limit: Option<i64>,
) -> AppResult<Vec<AddressSuggestion>> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let conn = db.conn()?;
        queries::autocomplete_addresses(&conn, &prefix, limit.unwrap_or(8))
    })
    .await
    .map_err(|e| AppError::InvalidInput(e.to_string()))?
}
