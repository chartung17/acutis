//! The app around the window: the tray icon, running in the background, and quitting.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::Notify;
use tracing::warn;

use crate::db::settings::{self, Settings};
use crate::error::{blocking, AppResult};
use crate::{notifier, AppState};

const MAIN_WINDOW: &str = "main";
/// Passed when the app starts at login, so that it starts hidden.
pub const HIDDEN_FLAG: &str = "--hidden";
/// Asks the window to save open drafts and then call `drafts_saved`.
const QUIT_REQUESTED: &str = "quit-requested";
const SAVE_TIMEOUT: Duration = Duration::from_secs(5);
const SEND_TIMEOUT: Duration = Duration::from_secs(20);

pub struct Shell {
    settings: Mutex<Settings>,
    /// Without a tray icon the app couldn't be reached once its window is hidden.
    has_tray: bool,
    is_quitting: AtomicBool,
    drafts_saved: Notify,
}

impl Shell {
    pub fn new(settings: Settings, has_tray: bool) -> Self {
        Self {
            settings: Mutex::new(settings),
            has_tray,
            is_quitting: AtomicBool::new(false),
            drafts_saved: Notify::new(),
        }
    }

    pub fn settings(&self) -> Settings {
        *self.settings.lock().unwrap()
    }

    pub fn set_settings(&self, settings: Settings) {
        *self.settings.lock().unwrap() = settings;
    }

    pub fn has_tray(&self) -> bool {
        self.has_tray
    }

    pub fn drafts_saved(&self) {
        self.drafts_saved.notify_one();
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

/// Quits once open drafts are saved and messages being sent are gone.
pub fn request_quit(app: &AppHandle) {
    if app.state::<Shell>().is_quitting.swap(true, Ordering::SeqCst) {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let shell = app.state::<Shell>();
        if app.emit(QUIT_REQUESTED, ()).is_ok() {
            let _ = tokio::time::timeout(SAVE_TIMEOUT, shell.drafts_saved.notified()).await;
        }
        if let Some(window) = app.get_webview_window(MAIN_WINDOW) {
            let _ = window.hide();
        }
        let _ = tokio::time::timeout(SEND_TIMEOUT, async {
            while is_sending(&app) {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await;
        app.exit(0);
    });
}

pub fn is_sending(app: &AppHandle) -> bool {
    app.state::<AppState>().sync().is_ok_and(|s| s.is_sending())
}
