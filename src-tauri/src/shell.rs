//! The app around the window: the tray icon, running in the background, and quitting.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tauri::menu::{Menu, MenuEvent, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::{oneshot, OwnedMutexGuard};
use tracing::warn;

use crate::db::queries;
use crate::db::settings::{self, Setting, Settings};
use crate::error::{blocking, AppResult};
use crate::sync::SendingBlock;
use crate::{notifier, AppState};

const MAIN_WINDOW: &str = "main";
/// Passed when the app starts at login, so that it starts hidden.
pub const HIDDEN_FLAG: &str = "--hidden";
/// Asks the window to save open drafts and then call `drafts_saved` with the number of the request.
const QUIT_REQUESTED: &str = "quit-requested";
/// The app no longer waits for the answer to a request.
const QUIT_CANCELLED: &str = "quit-cancelled";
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
    /// Held while quitting or installing an update, so that one doesn't interrupt the other.
    leaving: Arc<tokio::sync::Mutex<()>>,
    last_request: AtomicU64,
    /// Waits for the window to say whether every draft is saved, in answer to this request.
    saved: Mutex<Option<(u64, oneshot::Sender<bool>)>>,
    refused: Mutex<Option<Refused>>,
}

/// Quitting was refused, and may be forced.
struct Refused {
    at: Instant,
    /// Drafts that were being sent. Sending others isn't interrupted.
    sending: HashSet<i64>,
    /// Whether an update was being installed. One started later isn't interrupted.
    installing: bool,
}

impl Refused {
    fn can_force(&self, sending: &HashSet<i64>, installing: bool) -> bool {
        self.at.elapsed() < FORCE_PERIOD
            && sending.is_subset(&self.sending)
            && (self.installing || !installing)
    }
}

impl Shell {
    pub fn new(settings: Settings, has_tray: bool) -> Self {
        Self {
            settings: Mutex::new(settings),
            has_tray,
            is_quitting: AtomicBool::new(false),
            leaving: Default::default(),
            last_request: AtomicU64::new(0),
            saved: Mutex::new(None),
            refused: Mutex::new(None),
        }
    }

    pub fn settings(&self) -> Settings {
        *self.settings.lock().unwrap()
    }

    /// Applies the setting if `save` works. One at a time, so that what applies now and what is
    /// stored stay the same.
    pub fn change_setting(
        &self,
        setting: Setting,
        on: bool,
        save: impl FnOnce() -> AppResult<()>,
    ) -> AppResult<()> {
        let mut settings = self.settings.lock().unwrap();
        save()?;
        *settings = settings.with(setting, on);
        Ok(())
    }

    pub fn has_tray(&self) -> bool {
        self.has_tray
    }

    /// `None` if the app is already quitting or installing an update.
    pub fn leave(&self) -> Option<OwnedMutexGuard<()>> {
        self.leaving.clone().try_lock_owned().ok()
    }

    /// Asks for an answer to a new request.
    fn expect_answer(&self) -> (u64, oneshot::Receiver<bool>) {
        let request = self.last_request.fetch_add(1, Ordering::SeqCst) + 1;
        let (sender, answer) = oneshot::channel();
        *self.saved.lock().unwrap() = Some((request, sender));
        (request, answer)
    }

    pub fn drafts_saved(&self, request: u64, saved: bool) -> bool {
        let waiting = self.saved.lock().unwrap().take_if(|(current, _)| *current == request);
        // Fails if the answer came too late.
        waiting.is_some_and(|(_, sender)| sender.send(saved).is_ok()) && saved
    }
}

pub fn show_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window(MAIN_WINDOW) {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

/// Clicks in the tray icon's menu and the macOS menu bar.
pub fn on_menu_event(app: &AppHandle, event: MenuEvent) {
    match event.id().as_ref() {
        "open" => show_window(app),
        "quit" => request_quit(app),
        _ => {}
    }
}

/// The default menu, except that its Quit item (Cmd+Q) ends the app without saving anything.
#[cfg(target_os = "macos")]
pub fn menu_bar(app: &AppHandle) -> tauri::Result<Menu<tauri::Wry>> {
    let menu = Menu::default(app)?;
    if let Some(app_menu) = menu.items()?.first().and_then(|item| item.as_submenu()) {
        let last = app_menu.items()?.len().saturating_sub(1);
        app_menu.remove_at(last)?;
        app_menu.append(&MenuItem::with_id(
            app,
            "quit",
            "Quit Acutis Mail",
            true,
            Some("Cmd+Q"),
        )?)?;
    }
    Ok(menu)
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
    let refused = shell.refused.lock().unwrap().take();
    if let Some(refused) = refused {
        let leaving = shell.leave();
        if refused.can_force(&drafts_being_sent(app), leaving.is_none()) {
            // No update may be installed any more.
            std::mem::forget(leaving);
            app.exit(0);
            return;
        }
    }
    if shell.is_quitting.swap(true, Ordering::SeqCst) {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        match prepare_to_quit(&app).await {
            Ok(locks) => {
                // Nothing may be sent or installed any more.
                std::mem::forget(locks);
                app.exit(0);
            }
            Err(problem) => {
                warn!(problem, "did not quit");
                let shell = app.state::<Shell>();
                *shell.refused.lock().unwrap() = Some(Refused {
                    at: Instant::now(),
                    sending: drafts_being_sent(&app),
                    installing: shell.leave().is_none(),
                });
                shell.is_quitting.store(false, Ordering::SeqCst);
                show_window(&app);
                let body = format!("{problem} To quit anyway, choose Quit again within a minute.");
                notifier::show(&app, "Acutis Mail is still open", &body, None);
            }
        }
    });
}

fn drafts_being_sent(app: &AppHandle) -> HashSet<i64> {
    let state = app.state::<AppState>();
    state.sync().map(|sync| sync.sending()).unwrap_or_default()
}

type QuitLocks = (OwnedMutexGuard<()>, Option<SendingBlock>);

async fn prepare_to_quit(app: &AppHandle) -> Result<QuitLocks, &'static str> {
    let started = Instant::now();
    // An update being installed restarts the app.
    let leaving = loop {
        if let Some(leaving) = app.state::<Shell>().leave() {
            break leaving;
        }
        if started.elapsed() > SEND_TIMEOUT {
            return Err("An update is being installed.");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    let mut block = None;
    if let Ok(sync) = app.state::<AppState>().sync() {
        let sending = sync.sending();
        if !sending.is_empty() {
            if let Some(window) = app.get_webview_window(MAIN_WINDOW) {
                let _ = window.hide();
            }
        }
        while block.is_none() {
            if started.elapsed() > SEND_TIMEOUT {
                return Err("A message is still being sent.");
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

    let (request, answer) = app.state::<Shell>().expect_answer();
    if app.emit(QUIT_REQUESTED, request).is_ok() {
        if let Ok(Ok(true)) = tokio::time::timeout(SAVE_TIMEOUT, answer).await {
            return Ok((leaving, block));
        }
    }
    // The window can be used again, even if it is still saving.
    let _ = app.emit(QUIT_CANCELLED, request);
    Err("Open drafts couldn't be saved.")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shell() -> Shell {
        let settings = Settings {
            close_to_tray: true,
            notify_new_mail: true,
            check_for_updates: true,
        };
        Shell::new(settings, true)
    }

    #[test]
    fn only_the_answer_to_the_current_request_counts() {
        let shell = shell();
        let (first, answer) = shell.expect_answer();
        drop(answer);
        assert!(!shell.drafts_saved(first, true));

        let (first, _) = shell.expect_answer();
        let (second, mut answer) = shell.expect_answer();
        assert!(!shell.drafts_saved(first, true));
        assert!(answer.try_recv().is_err());
        assert!(shell.drafts_saved(second, true));
        assert!(answer.try_recv().unwrap());
    }

    #[test]
    fn quitting_and_installing_exclude_each_other() {
        let shell = shell();
        let leaving = shell.leave();
        assert!(leaving.is_some());
        assert!(shell.leave().is_none());
        drop(leaving);
        assert!(shell.leave().is_some());
    }

    #[test]
    fn quitting_is_not_forced_once_something_else_is_sent_or_installed() {
        let mut refused = Refused {
            at: Instant::now(),
            sending: HashSet::from([1]),
            installing: false,
        };
        assert!(refused.can_force(&HashSet::new(), false));
        assert!(refused.can_force(&HashSet::from([1]), false));
        assert!(!refused.can_force(&HashSet::from([1, 2]), false));
        assert!(!refused.can_force(&HashSet::new(), true));
        refused.installing = true;
        assert!(refused.can_force(&HashSet::new(), true));
        refused.at -= FORCE_PERIOD;
        assert!(!refused.can_force(&HashSet::new(), false));
    }

    #[test]
    fn a_setting_that_was_not_saved_does_not_apply() {
        let shell = shell();
        let fail = || Err(crate::error::AppError::App("disk full".to_string()));
        assert!(shell.change_setting(Setting::NotifyNewMail, false, fail).is_err());
        assert!(shell.settings().notify_new_mail);
        shell.change_setting(Setting::NotifyNewMail, false, || Ok(())).unwrap();
        assert!(!shell.settings().notify_new_mail);
    }
}
