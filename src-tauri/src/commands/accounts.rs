use tauri::State;

use crate::db::queries;
use crate::error::AppResult;
use crate::models::{Account, Folder};
use crate::AppState;

#[tauri::command]
pub fn list_accounts(state: State<'_, AppState>) -> AppResult<Vec<Account>> {
    let conn = state.db.conn()?;
    queries::list_accounts(&conn)
}

#[tauri::command]
pub fn list_folders(
    state: State<'_, AppState>,
    account_id: Option<i64>,
) -> AppResult<Vec<Folder>> {
    let conn = state.db.conn()?;
    queries::list_folders(&conn, account_id)
}
