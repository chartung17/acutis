//! App updates from GitHub Releases.
//!
//! Release builds contain a public key (`ACUTIS_UPDATER_PUBKEY`), and only updates signed with the
//! matching private key are installed. Builds without a key never look for updates.

use std::sync::Mutex;
use std::time::Duration;

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, Url};
use tauri_plugin_updater::{Update, Updater, UpdaterExt};
use tokio::sync::Notify;
use tracing::warn;

use crate::db::settings;
use crate::error::{blocking, AppError, AppResult};
use crate::shell::Shell;
use crate::AppState;

const ENDPOINT: &str =
    "https://github.com/chartung17/acutis/releases/latest/download/latest.json";
const PUBLIC_KEY: Option<&str> = option_env!("ACUTIS_UPDATER_PUBKEY");
const STATUS_CHANGED: &str = "update-status";
const FIRST_CHECK: Duration = Duration::from_secs(30);
const CHECK_PERIOD: Duration = Duration::from_secs(12 * 60 * 60);
/// A download that makes no progress for this long has failed.
const STALL_TIMEOUT: Duration = Duration::from_secs(60);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Phase {
    Idle,
    Checking,
    Downloading,
    /// Downloaded and verified.
    Ready,
    Installing,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateStatus {
    /// Whether this build can update itself.
    pub is_supported: bool,
    pub current_version: String,
    pub phase: Phase,
    /// The newer version, if one was found.
    pub new_version: Option<String>,
    /// A check has finished since the app started.
    pub has_checked: bool,
    pub error: Option<String>,
}

struct State {
    status: UpdateStatus,
    found: Option<Update>,
    downloaded: Option<Vec<u8>>,
}

pub struct Updates(Mutex<State>);

impl Default for Updates {
    fn default() -> Self {
        Self(Mutex::new(State {
            status: UpdateStatus {
                is_supported: public_key().is_some(),
                current_version: env!("CARGO_PKG_VERSION").to_string(),
                phase: Phase::Idle,
                new_version: None,
                has_checked: false,
                error: None,
            },
            found: None,
            downloaded: None,
        }))
    }
}

/// Without whitespace, like in the release workflow.
fn public_key() -> Option<String> {
    PUBLIC_KEY.map(|key| key.split_whitespace().collect()).filter(|key: &String| !key.is_empty())
}

fn failed(what: &str, error: impl std::fmt::Display) -> AppError {
    AppError::App(format!("Couldn't {what}: {error}"))
}

pub fn status(app: &AppHandle) -> UpdateStatus {
    app.state::<Updates>().0.lock().unwrap().status.clone()
}

fn change<T>(app: &AppHandle, f: impl FnOnce(&mut State) -> T) -> T {
    let updates = app.state::<Updates>();
    // Locked until the event is sent, so that events arrive in order.
    let mut state = updates.0.lock().unwrap();
    let result = f(&mut state);
    if let Err(e) = app.emit(STATUS_CHANGED, &state.status) {
        warn!(error = %e, "could not notify the window");
    }
    result
}

/// Moves on to `next`, or returns `false` if something else is going on.
fn begin(app: &AppHandle, from: &[Phase], next: Phase) -> bool {
    change(app, |s| {
        let can = from.contains(&s.status.phase);
        if can {
            s.status.phase = next;
            s.status.error = None;
        }
        can
    })
}

/// Goes back to `phase` and keeps the error for the user to see.
fn give_up(app: &AppHandle, phase: Phase, error: AppError) -> AppError {
    change(app, |s| {
        s.status.phase = phase;
        s.status.error = Some(error.to_string());
    });
    error
}

fn updater(app: &AppHandle) -> AppResult<Updater> {
    let key = public_key()
        .ok_or_else(|| AppError::App("This build can't update itself".to_string()))?;
    let endpoint = Url::parse(ENDPOINT).map_err(|e| failed("check for updates", e))?;
    app.updater_builder()
        .pubkey(key)
        .endpoints(vec![endpoint])
        .and_then(|b| b.timeout(REQUEST_TIMEOUT).build())
        .map_err(|e| failed("check for updates", e))
}

pub async fn check(app: &AppHandle) -> AppResult<()> {
    if !begin(app, &[Phase::Idle], Phase::Checking) {
        return Ok(());
    }
    let found = async {
        updater(app)?
            .check()
            .await
            .map_err(|e| failed("check for updates", e))
    };
    match found.await {
        Ok(found) => {
            change(app, |s| {
                s.status.phase = Phase::Idle;
                s.status.has_checked = true;
                s.status.new_version = found.as_ref().map(|u| u.version.clone());
                s.found = found;
            });
            Ok(())
        }
        Err(e) => Err(give_up(app, Phase::Idle, e)),
    }
}

/// Downloads the update that was found and verifies its signature.
pub async fn download(app: &AppHandle) -> AppResult<()> {
    if status(app).phase == Phase::Ready {
        return Ok(());
    }
    if !begin(app, &[Phase::Idle], Phase::Downloading) {
        return Err(AppError::App(
            "An update is already in progress".to_string(),
        ));
    }
    let found = app.state::<Updates>().0.lock().unwrap().found.clone();
    let bytes = match found {
        Some(update) => {
            let progress = Notify::new();
            tokio::select! {
                result = update.download(|_, _| progress.notify_one(), || {}) => {
                    result.map_err(|e| failed("download the update", e))
                }
                _ = stalled(&progress) => {
                    Err(failed("download the update", "the server stopped responding"))
                }
            }
        }
        None => Err(AppError::App("There is no update".to_string())),
    };
    match bytes {
        Ok(bytes) => {
            change(app, |s| {
                s.status.phase = Phase::Ready;
                s.downloaded = Some(bytes);
            });
            Ok(())
        }
        Err(e) => Err(give_up(app, Phase::Idle, e)),
    }
}

/// Resolves once nothing has been reported for `STALL_TIMEOUT`.
async fn stalled(progress: &Notify) {
    while tokio::time::timeout(STALL_TIMEOUT, progress.notified()).await.is_ok() {}
}

/// Installs the downloaded update and restarts the app. Open drafts must be saved first.
pub async fn install(app: &AppHandle) -> AppResult<()> {
    if !begin(app, &[Phase::Ready], Phase::Installing) {
        return Err(AppError::App(
            "The update isn't downloaded yet".to_string(),
        ));
    }
    let Some(leaving) = app.state::<Shell>().leave() else {
        let error = AppError::App("Acutis Mail is closing".to_string());
        return Err(give_up(app, Phase::Ready, error));
    };
    // Nothing new may be sent until the app has restarted.
    let block = match app.state::<AppState>().sync() {
        Ok(sync) => match sync.block_sending() {
            Some(block) if sync.sending().is_empty() => Some(block),
            _ => {
                let error =
                    AppError::App("A message is still being sent. Try again soon".to_string());
                return Err(give_up(app, Phase::Ready, error));
            }
        },
        // Without sync nothing can be sent.
        Err(_) => None,
    };
    let db = app.state::<AppState>().db.clone();
    let handle = app.clone();
    let result = blocking(move || {
        let (update, bytes) = {
            let updates = handle.state::<Updates>();
            let state = updates.0.lock().unwrap();
            (state.found.clone(), state.downloaded.clone())
        };
        let (Some(update), Some(bytes)) = (update, bytes) else {
            return Err(AppError::App("There is no update".to_string()));
        };
        // The app restarts with the same arguments, which can include the one that hides it.
        settings::set_flag(&*db.conn()?, settings::SHOW_NEXT_START, true)?;
        // On Windows this ends the app.
        let result = update.install(bytes);
        if result.is_err() {
            let reset = db
                .conn()
                .and_then(|conn| settings::set_flag(&conn, settings::SHOW_NEXT_START, false));
            if let Err(e) = reset {
                warn!(error = %e, "could not reset a setting");
            }
        }
        result.map_err(|e| failed("install the update", e))
    })
    .await;
    match result {
        Ok(()) => app.restart(),
        Err(e) => {
            drop((block, leaving));
            Err(give_up(app, Phase::Ready, e))
        }
    }
}

/// Looks for updates now and then, if the user allows it.
pub fn start(app: &AppHandle) {
    if public_key().is_none() {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(FIRST_CHECK).await;
        loop {
            if app.state::<Shell>().settings().check_for_updates {
                if let Err(e) = check(&app).await {
                    warn!(error = %e, "background update check failed");
                    // Often just offline, which isn't worth telling the user about.
                    change(&app, |s| s.status.error = None);
                }
            }
            tokio::time::sleep(CHECK_PERIOD).await;
        }
    });
}
