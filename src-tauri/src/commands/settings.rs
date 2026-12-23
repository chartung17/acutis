use serde::Serialize;
use tauri::{AppHandle, State};
use tauri_plugin_autostart::ManagerExt;

use crate::db::settings::{self, Settings};
use crate::error::{blocking, AppError, AppResult};
use crate::shell::Shell;
use crate::AppState;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsView {
    pub settings: Settings,
    /// `None` if the operating system can't tell.
    pub start_at_login: Option<bool>,
    pub has_tray: bool,
}

#[tauri::command]
pub async fn get_settings(app: AppHandle, shell: State<'_, Shell>) -> AppResult<SettingsView> {
    let start_at_login = blocking(move || Ok(app.autolaunch().is_enabled().ok())).await?;
    Ok(SettingsView {
        settings: shell.settings(),
        start_at_login,
        has_tray: shell.has_tray(),
    })
}

#[tauri::command]
pub async fn save_settings(
    state: State<'_, AppState>,
    shell: State<'_, Shell>,
    settings: Settings,
) -> AppResult<()> {
    let db = state.db.clone();
    blocking(move || settings::save(&mut *db.conn()?, settings)).await?;
    shell.set_settings(settings);
    Ok(())
}

#[tauri::command]
pub async fn set_start_at_login(app: AppHandle, enabled: bool) -> AppResult<()> {
    blocking(move || {
        let autolaunch = app.autolaunch();
        let result = if enabled {
            autolaunch.enable()
        } else {
            autolaunch.disable()
        };
        result.map_err(|e| AppError::App(format!("Couldn't change this setting: {e}")))
    })
    .await
}

/// The window's answer to a request to quit.
#[tauri::command]
pub fn drafts_saved(shell: State<'_, Shell>) {
    shell.drafts_saved();
}
