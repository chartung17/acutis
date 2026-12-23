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

/// Why the app did not quit.
#[derive(Debug, PartialEq)]
enum Problem {
    Installing,
    /// These drafts are still being sent.
    Sending(HashSet<i64>),
    NotSent,
    Unsaved,
}

impl Problem {
    fn text(&self) -> &'static str {
        match self {
            Self::Installing => "An update is being installed.",
            Self::Sending(_) => {
                "A message is still being sent. To quit anyway, choose Quit again within a minute."
            }
            Self::NotSent => "A message wasn't sent.",
            Self::Unsaved => {
                "Open drafts couldn't be saved. To quit anyway, choose Quit again within a minute."
            }
        }
    }
}

struct Refused {
    at: Instant,
    /// Applies if the user quits again.
    accepted: Accepted,
}

/// Problems that don't keep the app open, because the user was told about them and quit again.
#[derive(Clone, Debug, Default, PartialEq)]
struct Accepted {
    sending: HashSet<i64>,
    unsaved: bool,
}

impl Accepted {
    fn after(refused: Option<Refused>) -> Self {
        let recent = refused.filter(|r| r.at.elapsed() < FORCE_PERIOD);
        recent.map(|r| r.accepted).unwrap_or_default()
    }

    /// Keeps what was accepted before, or two problems could take turns.
    fn and(mut self, problem: &Problem) -> Self {
        match problem {
            Problem::Sending(sending) => self.sending.extend(sending),
            Problem::Unsaved => self.unsaved = true,
            Problem::Installing | Problem::NotSent => {}
        }
        self
    }
}

/// Payload of `QUIT_REQUESTED`.
#[derive(Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct QuitRequest {
    request: u64,
    /// Drafts that needn't be saved even if the window is still sending them.
    ignored_sends: HashSet<i64>,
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
/// shown again. Quitting once more soon does the same, but accepts the problem the user was told.
pub fn request_quit(app: &AppHandle) {
    let shell = app.state::<Shell>();
    if shell.is_quitting.swap(true, Ordering::SeqCst) {
        return;
    }
    let accepted = Accepted::after(shell.refused.lock().unwrap().take());
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        match prepare_to_quit(&app, &accepted).await {
            Ok(locks) => {
                // Nothing may be sent or installed any more.
                std::mem::forget(locks);
                app.exit(0);
            }
            Err(problem) => {
                warn!(?problem, "did not quit");
                let text = problem.text();
                let shell = app.state::<Shell>();
                let accepted = accepted.and(&problem);
                *shell.refused.lock().unwrap() = Some(Refused { at: Instant::now(), accepted });
                shell.is_quitting.store(false, Ordering::SeqCst);
                show_window(&app);
                notifier::show(&app, "Acutis Mail is still open", text, None);
            }
        }
    });
}

type QuitLocks = (OwnedMutexGuard<()>, Option<SendingBlock>);

async fn prepare_to_quit(app: &AppHandle, accepted: &Accepted) -> Result<QuitLocks, Problem> {
    let deadline = Instant::now() + SEND_TIMEOUT;
    let shell = app.state::<Shell>();
    // An update being installed restarts the app.
    let leaving = wait_until(deadline, || shell.leave()).await.ok_or(Problem::Installing)?;
    let mut block = None;
    let mut ignored_sends = HashSet::new();
    if let Ok(sync) = app.state::<AppState>().sync() {
        // First of all, so that the messages below are all there are.
        block = Some(sync.block_sending().ok_or(Problem::Installing)?);
        // The window may not have heard yet when they are sent. Only these: anything else the
        // window wants to send isn't saved yet.
        ignored_sends = sync.sending();
        let sending: HashSet<i64> =
            ignored_sends.difference(&accepted.sending).copied().collect();
        let left = || -> HashSet<i64> {
            sync.sending().difference(&accepted.sending).copied().collect()
        };
        if !sending.is_empty() {
            if let Some(window) = app.get_webview_window(MAIN_WINDOW) {
                let _ = window.hide();
            }
        }
        if wait_until(deadline, || left().is_empty().then_some(())).await.is_none() {
            return Err(Problem::Sending(left()));
        }
        let db = app.state::<AppState>().db.clone();
        let is_left = blocking(move || queries::any_draft_exists(&*db.conn()?, &sending)).await;
        if is_left.unwrap_or(true) {
            return Err(Problem::NotSent);
        }
    }

    let (request, answer) = shell.expect_answer();
    let is_saved = app.emit(QUIT_REQUESTED, QuitRequest { request, ignored_sends }).is_ok()
        && matches!(tokio::time::timeout(SAVE_TIMEOUT, answer).await, Ok(Ok(true)));
    let problem = if !is_saved && !accepted.unsaved {
        Problem::Unsaved
    } else if block.as_ref().is_some_and(SendingBlock::was_needed) {
        Problem::NotSent
    } else {
        return Ok((leaving, block));
    };
    // The window can be used again, even if it is still saving.
    let _ = app.emit(QUIT_CANCELLED, request);
    Err(problem)
}

/// Tries at least once.
async fn wait_until<T>(deadline: Instant, mut get: impl FnMut() -> Option<T>) -> Option<T> {
    loop {
        let found = get();
        if found.is_some() || Instant::now() >= deadline {
            return found;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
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
    fn quitting_again_accepts_only_the_problems_the_user_was_told() {
        let after = |accepted: &Accepted, at| {
            Accepted::after(Some(Refused { at, accepted: accepted.clone() }))
        };
        let now = Instant::now();
        let none = Accepted::default();
        assert_eq!(none.clone().and(&Problem::Installing), none);
        assert_eq!(none.clone().and(&Problem::NotSent), none);
        let sending = none.clone().and(&Problem::Sending(HashSet::from([1])));
        assert_eq!(sending, Accepted { sending: HashSet::from([1]), unsaved: false });
        // A second problem doesn't bring the first one back.
        let both = after(&sending, now).and(&Problem::Unsaved);
        assert_eq!(both, Accepted { sending: HashSet::from([1]), unsaved: true });
        assert_eq!(after(&both, now), both);
        assert_eq!(after(&both, now - FORCE_PERIOD), none);
        assert_eq!(Accepted::after(None), none);
    }

    #[tokio::test]
    async fn waiting_tries_once_even_after_the_deadline() {
        assert_eq!(wait_until(Instant::now(), || Some(1)).await, Some(1));
        assert_eq!(wait_until(Instant::now(), || None::<i32>).await, None);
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
