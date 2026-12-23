use tauri::AppHandle;

use crate::error::AppResult;
use crate::updates::{self, UpdateStatus};

#[tauri::command]
pub fn get_update_status(app: AppHandle) -> UpdateStatus {
    updates::status(&app)
}

#[tauri::command]
pub async fn check_for_update(app: AppHandle) -> AppResult<()> {
    updates::check(&app).await
}

#[tauri::command]
pub async fn download_update(app: AppHandle) -> AppResult<()> {
    updates::download(&app).await
}

/// Call after `download_update` and after saving open drafts. The app restarts if this works.
#[tauri::command]
pub async fn install_update(app: AppHandle) -> AppResult<()> {
    updates::install(&app).await
}
