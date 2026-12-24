use std::collections::HashSet;

use tauri::ipc::{InvokeBody, Request};
use tauri::State;

use crate::db::draft_files::{self, DraftFile};
use crate::db::queries;
use crate::error::{blocking, AppError, AppResult};
use crate::models::{AddressSuggestion, Draft, DraftAttachment, DraftInput};
use crate::sync::{mime, SendOutcome};
use crate::AppState;

#[tauri::command]
pub async fn save_draft(state: State<'_, AppState>, input: DraftInput) -> AppResult<Draft> {
    let _guard = state.mutation_lock.lock().await;
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let conn = db.conn()?;
        queries::save_draft(&conn, &input)
    })
    .await
    .map_err(|e| AppError::InvalidInput(e.to_string()))?
    .inspect(|_| drafts_changed(&state))
}

fn drafts_changed(state: &AppState) {
    if let Ok(sync) = state.sync() {
        sync.drafts_changed();
    }
}

/// Tells the backend which drafts are open, so that syncing doesn't remove them. A draft must be
/// included before it is loaded for editing.
#[tauri::command]
pub async fn set_open_drafts(state: State<'_, AppState>, draft_ids: HashSet<i64>) -> AppResult<()> {
    // Without syncing, nothing would remove them.
    if let Ok(sync) = state.sync() {
        let sync = sync.clone();
        // This may have to wait for the database.
        blocking(move || {
            sync.set_open_drafts(draft_ids);
            Ok(())
        })
        .await?;
    }
    Ok(())
}

#[tauri::command]
pub async fn list_drafts(
    state: State<'_, AppState>,
    account_id: Option<i64>,
) -> AppResult<Vec<Draft>> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let conn = db.conn()?;
        queries::list_drafts(&conn, account_id)
    })
    .await
    .map_err(|e| AppError::InvalidInput(e.to_string()))?
}

#[tauri::command]
pub async fn delete_draft(state: State<'_, AppState>, draft_id: i64) -> AppResult<()> {
    let _guard = state.mutation_lock.lock().await;
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let conn = db.conn()?;
        queries::delete_draft(&conn, draft_id)
    })
    .await
    .map_err(|e| AppError::InvalidInput(e.to_string()))??;
    // It stays queued for the next sync if this fails.
    if let Ok(sync) = state.sync() {
        if let Err(e) = sync.push_changes().await {
            tracing::warn!(error = %e, "could not start deleting a draft from the server");
        }
    }
    Ok(())
}

#[tauri::command]
pub async fn autocomplete_addresses(
    state: State<'_, AppState>,
    prefix: String,
    limit: Option<i64>,
) -> AppResult<Vec<AddressSuggestion>> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let conn = db.conn()?;
        queries::autocomplete_addresses(&conn, &prefix, limit.unwrap_or(8))
    })
    .await
    .map_err(|e| AppError::InvalidInput(e.to_string()))?
}

/// Sends a saved draft. The draft is kept unless it is certain that it was sent.
#[tauri::command]
pub async fn send_draft(
    state: State<'_, AppState>,
    draft_id: i64,
    resend: bool,
) -> AppResult<SendOutcome> {
    state.sync()?.send_draft(draft_id, resend).await
}

/// Attaches one file. The body is the file's bytes; its details are in the headers, because raw
/// bodies avoid encoding megabytes as JSON.
#[tauri::command]
pub async fn add_draft_attachment(
    state: State<'_, AppState>,
    request: Request<'_>,
) -> AppResult<Vec<DraftAttachment>> {
    let header = |name: &str| {
        request
            .headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(percent_decode)
            .ok_or_else(|| AppError::InvalidInput(format!("missing {name}")))
    };
    let draft_id: i64 = header("draft-id")?
        .parse()
        .map_err(|_| AppError::InvalidInput("invalid draft-id".to_string()))?;
    let file = DraftFile {
        filename: header("file-name")?,
        content_type: header("file-type")?,
        data: match request.body() {
            InvokeBody::Raw(bytes) => bytes.clone(),
            // Tauri falls back to an array of numbers where the webview can't send raw bytes.
            InvokeBody::Json(value) => serde_json::from_value(value.clone())
                .map_err(|_| AppError::InvalidInput("expected file contents".to_string()))?,
        },
    };
    let db = state.db.clone();
    blocking(move || draft_files::add(&mut *db.conn()?, draft_id, &[file]))
        .await
        .inspect(|_| drafts_changed(&state))
}

#[tauri::command]
pub async fn remove_draft_attachment(
    state: State<'_, AppState>,
    attachment_id: i64,
) -> AppResult<()> {
    let db = state.db.clone();
    blocking(move || draft_files::remove(&*db.conn()?, attachment_id))
        .await
        .inspect(|_| drafts_changed(&state))
}

/// Attaches the files of a message being forwarded.
#[tauri::command]
pub async fn attach_from_message(
    state: State<'_, AppState>,
    draft_id: i64,
    message_id: i64,
) -> AppResult<Vec<DraftAttachment>> {
    let raw = state.sync()?.fetch_raw(message_id).await?;
    let db = state.db.clone();
    blocking(move || {
        let files = mime::attached_files(&raw)?;
        draft_files::add_forwarded(&mut *db.conn()?, draft_id, message_id, &files)
    })
    .await
    .inspect(|_| drafts_changed(&state))
}

fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let escaped = (bytes[i] == b'%')
            .then(|| raw.get(i + 1..i + 3))
            .flatten()
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        out.push(escaped.unwrap_or(bytes[i]));
        i += if escaped.is_some() { 3 } else { 1 };
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::percent_decode;

    #[test]
    fn decodes_file_names_from_headers() {
        assert_eq!(percent_decode("r%C3%A9sum%C3%A9%20100%25.pdf"), "résumé 100%.pdf");
        assert_eq!(percent_decode("50% off%"), "50% off%");
    }
}
