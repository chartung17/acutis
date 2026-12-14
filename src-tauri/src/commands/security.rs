use crate::error::{AppError, AppResult};
use crate::security;

#[tauri::command]
pub async fn open_external_url(url: String) -> AppResult<()> {
    tauri::async_runtime::spawn_blocking(move || security::open_in_system_browser(&url))
        .await
        .map_err(|e| AppError::InvalidInput(e.to_string()))?
}
