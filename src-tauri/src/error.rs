use serde::Serialize;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum AppError {
    #[error("Database error: {0}")]
    Db(#[from] rusqlite::Error),

    #[error("Database pool error: {0}")]
    Pool(#[from] r2d2::Error),

    #[error("Search engine error: {0}")]
    Search(#[from] tantivy::TantivyError),

    #[error("Search directory error: {0}")]
    SearchDir(#[from] tantivy::directory::error::OpenDirectoryError),

    #[error("Search query parse error: {0}")]
    QueryParse(String),

    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),

    #[error("Sign-in failed: {0}")]
    Auth(String),

    #[error("Connection problem: {0}")]
    Network(String),

    #[error("Mail server error: {0}")]
    Protocol(String),

    #[error("System keychain error: {0}")]
    Keychain(String),

    #[error("Not found: {0}")]
    NotFound(String),

    #[error("{0}")]
    App(String),

    #[error("Invalid input: {0}")]
    InvalidInput(String),
}

impl Serialize for AppError {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(&self.to_string())
    }
}

/// Runs blocking work (SQLite, keychain, filesystem) off the async runtime.
pub async fn blocking<T, F>(f: F) -> AppResult<T>
where
    T: Send + 'static,
    F: FnOnce() -> AppResult<T> + Send + 'static,
{
    tauri::async_runtime::spawn_blocking(f)
        .await
        .map_err(|e| AppError::InvalidInput(e.to_string()))?
}

pub type AppResult<T> = Result<T, AppError>;
