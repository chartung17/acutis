use tauri::State;

use crate::db::queries;
use crate::error::{AppError, AppResult};
use crate::models::{Account, Folder};
use crate::AppState;

#[tauri::command]
pub async fn list_accounts(state: State<'_, AppState>) -> AppResult<Vec<Account>> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let conn = db.conn()?;
        queries::list_accounts(&conn)
    })
    .await
    .map_err(|e| AppError::InvalidInput(e.to_string()))?
}

#[tauri::command]
pub async fn list_folders(
    state: State<'_, AppState>,
    account_id: Option<i64>,
) -> AppResult<Vec<Folder>> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let conn = db.conn()?;
        queries::list_folders(&conn, account_id)
    })
    .await
    .map_err(|e| AppError::InvalidInput(e.to_string()))?
}
