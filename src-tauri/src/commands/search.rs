use tauri::State;

use crate::error::AppResult;
use crate::models::{MessageListPage, SearchQueryRequest};
use crate::search::query::execute_search;
use crate::AppState;

#[tauri::command]
pub fn search_messages(
    state: State<'_, AppState>,
    request: SearchQueryRequest,
) -> AppResult<MessageListPage> {
    execute_search(&state.db, &state.search, &request)
}
