//! The app around the window: the tray icon, running in the background, and quitting.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::oneshot;
use tracing::warn;

use crate::db::queries;
use crate::db::settings::{self, Settings};
use crate::error::{blocking, AppResult};
use crate::sync::SendingBlock;
use crate::{notifier, AppState};

const MAIN_WINDOW: &str = "main";
/// Passed when the app starts at login, so that it starts hidden.
pub const HIDDEN_FLAG: &str = "--hidden";
/// Asks the window to save open drafts and then call `drafts_saved`.
const QUIT_REQUESTED: &str = "quit-requested";
/// Longer than saving can wait for the database.
const SAVE_TIMEOUT: Duration = Duration::from_secs(15);
/// Longer than sending can take.
const SEND_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// Quitting again this soon after it was refused quits without saving.
const FORCE_PERIOD: Duration = Duration::from_secs(60);

pub struct Shell {
    settings: Mutex<Settings>,
    /// Without a tray icon the app couldn't be reached once its window is hidden.
    has_tray: bool,
    is_quitting: AtomicBool,
    /// Waits for the window to say whether every draft is saved.
    saved: Mutex<Option<oneshot::Sender<bool>>>,
    refused_at: Mutex<Option<Instant>>,
}

impl Shell {
    pub fn new(settings: Settings, has_tray: bool) -> Self {
        Self {
            settings: Mutex::new(settings),
            has_tray,
            is_quitting: AtomicBool::new(false),
            saved: Mutex::new(None),
            refused_at: Mutex::new(None),
        }
    }

    pub fn settings(&self) -> Settings {
        *self.settings.lock().unwrap()
    }

    /// Runs `save`, which returns the new settings. One at a time, so that what applies now and
    /// what is stored stay the same.
    pub fn change_settings(&self, save: impl FnOnce() -> AppResult<Settings>) -> AppResult<()> {
        let mut settings = self.settings.lock().unwrap();
        *settings = save()?;
        Ok(())
    }

    pub fn has_tray(&self) -> bool {
        self.has_tray
    }

    pub fn drafts_saved(&self, saved: bool) -> bool {
        let waiting = self.saved.lock().unwrap().take();
        // Fails if the answer came too late.
        waiting.is_some_and(|w| w.send(saved).is_ok()) && saved
    }
}

pub fn show_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window(MAIN_WINDOW) {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

/// Returns whether there is a tray icon now.
pub fn build_tray(app: &AppHandle) -> bool {
    let build = || -> tauri::Result<()> {
        let open = MenuItem::with_id(app, "open", "Open Acutis Mail", true, None::<&str>)?;
        let quit = MenuItem::with_id(app, "quit", "Quit Acutis Mail", true, None::<&str>)?;
        let icon = if cfg!(windows) {
            tauri::include_image!("icons/32x32.png")
        } else {
            tauri::include_image!("icons/128x128.png")
        };
        TrayIconBuilder::with_id("main")
            .tooltip("Acutis Mail")
            .icon(icon)
            .menu(&Menu::with_items(app, &[&open, &quit])?)
            .show_menu_on_left_click(false)
            .on_menu_event(|app, event| match event.id().as_ref() {
                "open" => show_window(app),
                "quit" => request_quit(app),
                _ => {}
            })
            .on_tray_icon_event(|tray, event| {
                if let TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                } = event
                {
                    show_window(tray.app_handle());
                }
            })
            .build(app)?;
        Ok(())
    };
    // On Linux this panics if the system's tray library is missing.
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(build)) {
        Ok(Ok(())) => true,
        Ok(Err(e)) => {
            warn!(error = %e, "no tray icon");
            false
        }
        Err(_) => {
            warn!("no tray icon: the system's tray library is missing");
            false
        }
    }
}

/// The user closed the window: hide it or quit, depending on the settings.
pub fn close_window(app: &AppHandle) {
    let shell = app.state::<Shell>();
    if !(shell.has_tray && shell.settings().close_to_tray) {
        request_quit(app);
        return;
    }
    if let Some(window) = app.get_webview_window(MAIN_WINDOW) {
        let _ = window.hide();
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        match first_time_hidden(&app).await {
            Ok(true) => notifier::show(
                &app,
                "Acutis Mail is still running",
                "It keeps checking for new mail. You can change this in Settings.",
                None,
            ),
            Ok(false) => {}
            Err(e) => warn!(error = %e, "could not read a setting"),
        }
    });
}

async fn first_time_hidden(app: &AppHandle) -> AppResult<bool> {
    let db = app.state::<AppState>().db.clone();
    blocking(move || {
        let conn = db.conn()?;
        let explained = settings::flag(&conn, settings::TRAY_EXPLAINED, false)?;
        if !explained {
            settings::set_flag(&conn, settings::TRAY_EXPLAINED, true)?;
        }
        Ok(!explained)
    })
    .await
}

/// Quits once messages being sent are gone and open drafts are saved. If that fails, the window is
/// shown again, and quitting once more soon quits anyway.
pub fn request_quit(app: &AppHandle) {
    let shell = app.state::<Shell>();
    let refused = shell.refused_at.lock().unwrap().take();
    if refused.is_some_and(|at| at.elapsed() < FORCE_PERIOD) {
        app.exit(0);
        return;
    }
    if shell.is_quitting.swap(true, Ordering::SeqCst) {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        match prepare_to_quit(&app).await {
            Ok(block) => {
                // Nothing may be sent any more.
                std::mem::forget(block);
                app.exit(0);
            }
            Err(problem) => {
                warn!(problem, "did not quit");
                let shell = app.state::<Shell>();
                *shell.refused_at.lock().unwrap() = Some(Instant::now());
                shell.is_quitting.store(false, Ordering::SeqCst);
                show_window(&app);
                let body = format!("{problem} To quit anyway, choose Quit again within a minute.");
                notifier::show(&app, "Acutis Mail is still open", &body, None);
            }
        }
    });
}

async fn prepare_to_quit(app: &AppHandle) -> Result<Option<SendingBlock>, &'static str> {
    let mut block = None;
    if let Ok(sync) = app.state::<AppState>().sync() {
        let sending = sync.sending();
        if !sending.is_empty() {
            if let Some(window) = app.get_webview_window(MAIN_WINDOW) {
                let _ = window.hide();
            }
        }
        let started = Instant::now();
        // Also waits for an update being installed, which restarts the app.
        while block.is_none() {
            if started.elapsed() > SEND_TIMEOUT {
                return Err("A message is still being sent, or an update is being installed.");
            }
            block = sync.block_sending();
            if block.is_none() {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
        let db = app.state::<AppState>().db.clone();
        let is_left = blocking(move || queries::any_draft_exists(&*db.conn()?, &sending)).await;
        if is_left.unwrap_or(true) {
            return Err("A message wasn't sent.");
        }
    }

    let (saved, answer) = oneshot::channel();
    *app.state::<Shell>().saved.lock().unwrap() = Some(saved);
    if app.emit(QUIT_REQUESTED, ()).is_err() {
        return Err("Open drafts couldn't be saved.");
    }
    match tokio::time::timeout(SAVE_TIMEOUT, answer).await {
        Ok(Ok(true)) => Ok(block),
        _ => Err("Open drafts couldn't be saved."),
    }
}
