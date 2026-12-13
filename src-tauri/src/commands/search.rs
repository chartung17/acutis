use tauri::State;

use crate::error::{AppError, AppResult};
use crate::models::{MessageListPage, SearchQueryRequest};
use crate::search::query::execute_search;
use crate::AppState;

#[tauri::command]
pub async fn search_messages(
    state: State<'_, AppState>,
    request: SearchQueryRequest,
) -> AppResult<MessageListPage> {
    let db = state.db.clone();
    let search = state.search.clone();
    tauri::async_runtime::spawn_blocking(move || execute_search(&db, &search, &request))
        .await
        .map_err(|e| AppError::InvalidInput(e.to_string()))?
}
