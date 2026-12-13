use crate::error::AppResult;
use crate::security;

#[tauri::command]
pub fn open_external_url(url: String) -> AppResult<()> {
    security::open_in_system_browser(&url)
}
