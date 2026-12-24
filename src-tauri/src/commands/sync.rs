use std::io::Write;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use tauri::{Manager, State};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};

use crate::db::accounts::{self, AccountConfig};
use crate::db::{queries, sync_store};
use crate::error::{blocking, AppError, AppResult};
use crate::models::MessageDetail;
use crate::security;
use crate::sync::providers::{self, ServerSettings};
use crate::sync::{mime, AccountSyncStatus};
use crate::AppState;

/// Deliberately has no `Debug`: it carries a password.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewAccount {
    pub email: String,
    pub display_name: String,
    pub provider: String,
    pub username: String,
    pub password: String,
    pub imap_host: String,
    pub imap_port: u16,
    pub imap_security: String,
    pub smtp_host: String,
    pub smtp_port: u16,
    pub smtp_security: String,
}

impl NewAccount {
    fn into_config(self) -> AppResult<(AccountConfig, String)> {
        let email = self.email.trim().to_string();
        if providers::suggest(&email).is_none() {
            return Err(AppError::InvalidInput(
                "Enter a valid email address".to_string(),
            ));
        }
        let required = |label: &str, value: &str| {
            let value = value.trim().to_string();
            if value.is_empty() {
                Err(AppError::InvalidInput(format!("{label} is required")))
            } else {
                Ok(value)
            }
        };
        let username = self.username.trim();
        let config = AccountConfig {
            id: 0,
            display_name: self.display_name.trim().to_string(),
            username: if username.is_empty() {
                email.clone()
            } else {
                username.to_string()
            },
            imap_host: required("Incoming server", &self.imap_host)?,
            imap_port: self.imap_port,
            imap_security: self.imap_security,
            smtp_host: required("Outgoing server", &self.smtp_host)?,
            smtp_port: self.smtp_port,
            smtp_security: self.smtp_security,
            auth_type: "password".to_string(),
            provider: self.provider,
            email,
        };
        let password = normalize_password(&config.provider, &self.password);
        if password.is_empty() {
            return Err(AppError::InvalidInput("Password is required".to_string()));
        }
        Ok((config, password))
    }
}

/// Google displays app passwords in groups of four, but the spaces are not part of them.
fn normalize_password(provider: &str, password: &str) -> String {
    if provider == "gmail" {
        password.split_whitespace().collect()
    } else {
        password.to_string()
    }
}

#[tauri::command]
pub fn suggest_server_settings(email: String) -> Option<ServerSettings> {
    providers::suggest(&email)
}

/// Signs in to verify the settings, then saves the account and starts syncing it.
#[tauri::command]
pub async fn add_account(state: State<'_, AppState>, account: NewAccount) -> AppResult<i64> {
    let (config, password) = account.into_config()?;
    let sync = state.sync()?;
    sync.test_sign_in(&config, &password).await?;

    sync.add_account(config, password).await
}

/// Whether this build can offer "Sign in with Google".
#[tauri::command]
pub fn google_sign_in_available(state: State<'_, AppState>) -> bool {
    state.sync().is_ok_and(|s| s.can_sign_in_with_google())
}

/// Opens Google's sign-in page in the system browser and waits for the user to finish. Adds the
/// account, or renews the sign-in of `account_id`.
#[tauri::command]
pub async fn sign_in_with_google(
    state: State<'_, AppState>,
    account_id: Option<i64>,
    email: String,
    display_name: String,
) -> AppResult<i64> {
    state
        .sync()?
        .sign_in_with_google(
            account_id,
            email,
            display_name,
            providers::gmail(),
            security::open_in_system_browser,
        )
        .await
}

#[tauri::command]
pub fn cancel_google_sign_in(state: State<'_, AppState>) -> AppResult<()> {
    state.sync()?.cancel_google_sign_in();
    Ok(())
}

/// Replaces a rejected or changed password.
#[tauri::command]
pub async fn update_account_password(
    state: State<'_, AppState>,
    account_id: i64,
    password: String,
) -> AppResult<()> {
    let sync = state.sync()?;
    let db = state.db.clone();
    let account = blocking(move || accounts::get_live_account(&*db.conn()?, account_id))
        .await?
        .ok_or_else(|| AppError::NotFound(format!("Account {account_id} not found")))?;
    let password = normalize_password(&account.provider, &password);
    sync.test_sign_in(&account, &password).await?;
    sync.replace_password(account, password).await
}

#[tauri::command]
pub async fn remove_account(state: State<'_, AppState>, account_id: i64) -> AppResult<()> {
    state.sync()?.remove_account(account_id).await
}

#[tauri::command]
pub async fn remove_demo_data(state: State<'_, AppState>) -> AppResult<usize> {
    let _guard = state.mutation_lock.lock().await;
    let db = state.db.clone();
    let removed = blocking(move || accounts::delete_demo_accounts(&*db.conn()?)).await?;
    state.search.notify_indexer();
    Ok(removed)
}

#[tauri::command]
pub fn sync_now(state: State<'_, AppState>, account_id: Option<i64>) -> AppResult<()> {
    state.sync()?.sync_now(account_id);
    Ok(())
}

#[tauri::command]
pub fn get_sync_statuses(state: State<'_, AppState>) -> AppResult<Vec<AccountSyncStatus>> {
    Ok(state.sync()?.statuses())
}

/// Downloads the rest of a large message and returns it complete.
#[tauri::command]
pub async fn load_full_message(
    state: State<'_, AppState>,
    message_id: i64,
) -> AppResult<MessageDetail> {
    state.sync()?.complete_message(message_id).await?;
    let db = state.db.clone();
    blocking(move || queries::get_message_detail(&*db.conn()?, message_id)).await
}

/// Saves an attachment to the Downloads folder without opening it. Returns the file's path, or
/// `None` if the user declined to save a risky file.
#[tauri::command]
pub async fn save_attachment(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    message_id: i64,
    attachment_id: i64,
    filename: String,
) -> AppResult<Option<String>> {
    let dir = app
        .path()
        .download_dir()
        .map_err(|e| AppError::NotFound(format!("Downloads folder: {e}")))?;
    let db = state.db.clone();
    let (part_index, filename) = blocking(move || {
        sync_store::attachment_source(&*db.conn()?, attachment_id, message_id, &filename)
    })
    .await?;
    let name = filename.clone();
    let allowed = blocking(move || {
        Ok(may_save(&name, |shown| {
            app.dialog()
                .message(risk_warning(shown))
                .title("Save risky attachment?")
                .kind(MessageDialogKind::Warning)
                .buttons(MessageDialogButtons::OkCancelCustom(
                    "Save anyway".to_string(),
                    "Cancel".to_string(),
                ))
                .parent(&window)
                .blocking_show()
        }))
    })
    .await?;
    if !allowed {
        return Ok(None);
    }
    let raw = state.sync()?.fetch_raw(message_id).await?;
    blocking(move || {
        let bytes = mime::attachment_bytes(&raw, part_index).ok_or_else(|| {
            AppError::NotFound("The attachment is missing from this message".to_string())
        })?;
        let path = write_download(&dir, &filename, &bytes)?;
        Ok(Some(path.display().to_string()))
    })
    .await
}

/// Risky files need the user's approval in a native dialog, which the web view can't answer.
fn may_save(untrusted_name: &str, ask: impl FnOnce(&str) -> bool) -> bool {
    !security::is_high_risk_attachment(untrusted_name)
        || ask(&security::sanitize_attachment_filename(untrusted_name))
}

fn risk_warning(name: &str) -> String {
    format!(
        "{name}\n\nThis type of file can contain programs or scripts that harm your computer. \
         Save it only if you trust the sender and expected it."
    )
}

/// Writes a file under a sanitized name, never overwriting an existing one.
fn write_download(dir: &Path, untrusted_name: &str, bytes: &[u8]) -> AppResult<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let name = security::sanitize_attachment_filename(untrusted_name);
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s.to_string(), format!(".{e}")),
        _ => (name.clone(), String::new()),
    };
    for n in 0..1000 {
        let candidate = if n == 0 {
            dir.join(&name)
        } else {
            dir.join(format!("{stem} ({n}){ext}"))
        };
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(mut file) => {
                if let Err(e) = file.write_all(bytes) {
                    drop(file);
                    let _ = std::fs::remove_file(&candidate);
                    return Err(e.into());
                }
                security::mark_as_downloaded(&candidate);
                return Ok(candidate);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        }
    }
    Err(AppError::InvalidInput(format!(
        "Too many files named {name} in Downloads"
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn risky_attachments_are_saved_only_with_approval() {
        assert!(may_save("statement.pdf", |_| panic!("asked about a safe file")));
        assert!(!may_save("../invoice.exe", |_| false));
        assert!(may_save("../invoice.exe", |shown| shown == "invoice.exe"));
        // A direction override would display this as "invoiceexe.pdf".
        assert!(!may_save("invoice\u{202E}fdp.exe", |shown| {
            assert_eq!(shown, "invoicefdp.exe");
            false
        }));
    }

    #[test]
    fn downloads_stay_in_the_folder_and_never_overwrite() {
        let dir = tempfile::TempDir::new().unwrap();
        let first = write_download(dir.path(), "../../report.pdf", b"one").unwrap();
        let second = write_download(dir.path(), "report.pdf", b"two").unwrap();
        assert_eq!(first, dir.path().join("report.pdf"));
        assert_eq!(second, dir.path().join("report (1).pdf"));
        assert_eq!(std::fs::read(first).unwrap(), b"one");
        assert_eq!(std::fs::read(second).unwrap(), b"two");
    }

    #[test]
    fn only_gmail_app_passwords_lose_their_spaces() {
        assert_eq!(normalize_password("gmail", "abcd efgh "), "abcdefgh");
        assert_eq!(normalize_password("imap", "two words"), "two words");
    }
}
