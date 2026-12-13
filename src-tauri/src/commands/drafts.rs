use tauri::State;

use crate::db::queries;
use crate::error::AppResult;
use crate::models::{AddressSuggestion, Draft, DraftInput};
use crate::AppState;

#[tauri::command]
pub fn save_draft(state: State<'_, AppState>, input: DraftInput) -> AppResult<Draft> {
    let conn = state.db.conn()?;
    queries::save_draft(&conn, &input)
}

#[tauri::command]
pub fn list_drafts(state: State<'_, AppState>, account_id: Option<i64>) -> AppResult<Vec<Draft>> {
    let conn = state.db.conn()?;
    queries::list_drafts(&conn, account_id)
}

#[tauri::command]
pub fn delete_draft(state: State<'_, AppState>, draft_id: i64) -> AppResult<()> {
    let conn = state.db.conn()?;
    queries::delete_draft(&conn, draft_id)
}

#[tauri::command]
pub fn autocomplete_addresses(
    state: State<'_, AppState>,
    prefix: String,
    limit: Option<i64>,
) -> AppResult<Vec<AddressSuggestion>> {
    let conn = state.db.conn()?;
    queries::autocomplete_addresses(&conn, &prefix, limit.unwrap_or(8))
}
