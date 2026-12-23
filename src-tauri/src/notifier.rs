//! Desktop notifications for new mail. Messages that arrive together share one notification, and
//! clicking it opens the message or the inbox.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_notification::NotificationExt;
use tracing::warn;

use crate::db::sync_store::{self, NewMail};
use crate::error::{blocking, AppResult};
use crate::shell::{self, Shell};
use crate::AppState;

/// Announce new mail once none has arrived for this long.
const QUIET: Duration = Duration::from_secs(2);
/// A steady stream of mail is announced at least this often.
const MAX_CHECKS: u32 = 10;
const MAX_LISTED: usize = 3;
const MAX_CHARS: usize = 120;
const MESSAGE_ID: &str = "messageId";
/// Asks the window to open a message, or the inbox if it holds `null`.
const OPEN_MAIL: &str = "open-mail";

#[derive(Default)]
struct Pending {
    ids: Vec<i64>,
    is_waiting: bool,
}

#[derive(Clone)]
pub struct Notifier {
    app: AppHandle,
    pending: Arc<Mutex<Pending>>,
}

impl Notifier {
    pub fn new(app: AppHandle) -> Self {
        Self {
            app,
            pending: Default::default(),
        }
    }

    pub fn mail_arrived(&self, ids: Vec<i64>) {
        let mut pending = self.pending.lock().unwrap();
        pending.ids.extend(ids);
        if !std::mem::replace(&mut pending.is_waiting, true) {
            tauri::async_runtime::spawn(self.clone().announce_when_quiet());
        }
    }

    async fn announce_when_quiet(self) {
        let mut seen = 0;
        for _ in 0..MAX_CHECKS {
            tokio::time::sleep(QUIET).await;
            let count = self.pending.lock().unwrap().ids.len();
            if count == seen {
                break;
            }
            seen = count;
        }
        let ids = std::mem::take(&mut *self.pending.lock().unwrap()).ids;
        if let Err(e) = self.announce(ids).await {
            warn!(error = %e, "could not show a notification");
        }
    }

    async fn announce(&self, ids: Vec<i64>) -> AppResult<()> {
        if !self.app.state::<Shell>().settings().notify_new_mail {
            return Ok(());
        }
        let db = self.app.state::<AppState>().db.clone();
        // Checked only now: a message may have been read or moved elsewhere already.
        let mail = blocking(move || sync_store::unread_in_inbox(&*db.conn()?, &ids)).await?;
        let Some((title, body)) = describe(&mail) else {
            return Ok(());
        };
        let single = (mail.len() == 1).then(|| mail[0].id);
        // They may have been turned off since.
        if self.app.state::<Shell>().settings().notify_new_mail {
            show(&self.app, &title, &body, single);
        }
        Ok(())
    }
}

/// Clicking the notification opens this message, or else the inbox.
pub fn show(app: &AppHandle, title: &str, body: &str, message_id: Option<i64>) {
    let body = if cfg!(target_os = "linux") {
        escape_markup(body)
    } else {
        body.to_string()
    };
    let result = app
        .notification()
        .builder()
        .title(title)
        .body(body)
        .extra(MESSAGE_ID, message_id)
        .show();
    if let Err(e) = result {
        warn!(error = %e, "could not show a notification");
    }
}

pub fn open_on_click(app: &AppHandle) {
    let handle = app.clone();
    let result = app.notification().on_action(move |action| {
        let message_id = action
            .notification()
            .and_then(|n| n.extra().get(MESSAGE_ID))
            .and_then(|id| id.as_i64());
        shell::show_window(&handle);
        if let Err(e) = handle.emit(OPEN_MAIL, message_id) {
            warn!(error = %e, "could not open a message from a notification");
        }
    });
    if let Err(e) = result {
        warn!(error = %e, "notifications can't be clicked");
    }
}

/// The title and text of a notification for `mail`, newest first.
fn describe(mail: &[NewMail]) -> Option<(String, String)> {
    let sender = |m: &NewMail| {
        let name = clean(&m.from_name);
        if name.is_empty() {
            clean(&m.from_addr)
        } else {
            name
        }
    };
    let subject = |m: &NewMail| {
        let subject = clean(&m.subject);
        if subject.is_empty() {
            "(No subject)".to_string()
        } else {
            subject
        }
    };
    match mail {
        [] => None,
        [one] => Some((sender(one), subject(one))),
        many => {
            let mut lines: Vec<String> = many
                .iter()
                .take(MAX_LISTED)
                .map(|m| format!("{}: {}", sender(m), subject(m)))
                .collect();
            if many.len() > MAX_LISTED {
                lines.push(format!("and {} more", many.len() - MAX_LISTED));
            }
            Some((format!("{} new messages", many.len()), lines.join("\n")))
        }
    }
}

/// Senders control this text: keep it on one line, short, and without characters that reorder it.
fn clean(text: &str) -> String {
    let visible: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .filter(|c| !matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        .collect();
    let line = visible.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(MAX_CHARS) {
        Some((end, _)) => format!("{}…", line[..end].trim_end()),
        None => line,
    }
}

/// Linux notification servers read the body as markup, which could contain links and pictures.
fn escape_markup(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mail(id: i64, name: &str, subject: &str) -> NewMail {
        NewMail {
            id,
            from_name: name.to_string(),
            from_addr: "sender@example.com".to_string(),
            subject: subject.to_string(),
        }
    }

    #[test]
    fn describes_one_or_several_messages() {
        assert_eq!(describe(&[]), None);
        assert_eq!(
            describe(&[mail(1, "Ada", "Lunch?")]),
            Some(("Ada".into(), "Lunch?".into()))
        );
        assert_eq!(
            describe(&[mail(1, " ", "")]),
            Some(("sender@example.com".into(), "(No subject)".into()))
        );
        let five: Vec<_> = (1..=5).map(|n| mail(n, "Ada", &format!("No. {n}"))).collect();
        assert_eq!(
            describe(&five),
            Some((
                "5 new messages".into(),
                "Ada: No. 1\nAda: No. 2\nAda: No. 3\nand 2 more".into()
            ))
        );
    }

    #[test]
    fn senders_cannot_format_the_notification() {
        assert_eq!(clean("a\r\n\tb\u{202e}c\u{0007}"), "a bc");
        assert_eq!(clean(&"é".repeat(500)), format!("{}…", "é".repeat(MAX_CHARS)));
        assert_eq!(
            escape_markup("<img src='http://x'/> & <a>"),
            "&lt;img src='http://x'/&gt; &amp; &lt;a&gt;"
        );
    }
}
