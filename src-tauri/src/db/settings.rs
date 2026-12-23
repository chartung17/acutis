//! App settings. A missing row means the default.

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::error::AppResult;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    /// Closing the window keeps the app running in the system tray.
    pub close_to_tray: bool,
    pub notify_new_mail: bool,
    /// Look for updates in the background.
    pub check_for_updates: bool,
}

impl Settings {
    pub fn with(mut self, setting: Setting, on: bool) -> Self {
        *match setting {
            Setting::CloseToTray => &mut self.close_to_tray,
            Setting::NotifyNewMail => &mut self.notify_new_mail,
            Setting::CheckForUpdates => &mut self.check_for_updates,
        } = on;
        self
    }
}

const CLOSE_TO_TRAY: &str = "close_to_tray";
const NOTIFY_NEW_MAIL: &str = "notify_new_mail";
const CHECK_FOR_UPDATES: &str = "check_for_updates";
/// The user has been told that closing the window keeps the app running.
pub const TRAY_EXPLAINED: &str = "tray_explained";
/// Show the window at the next start, even if it would normally stay hidden.
pub const SHOW_NEXT_START: &str = "show_next_start";

pub fn flag(conn: &Connection, key: &str, default: bool) -> AppResult<bool> {
    let value: Option<String> = conn
        .query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| r.get(0))
        .optional()?;
    Ok(value.map_or(default, |v| v == "1"))
}

pub fn set_flag(conn: &Connection, key: &str, on: bool) -> AppResult<()> {
    conn.execute(
        "INSERT INTO settings (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, if on { "1" } else { "0" }],
    )?;
    Ok(())
}

pub fn load(conn: &Connection) -> AppResult<Settings> {
    Ok(Settings {
        close_to_tray: flag(conn, CLOSE_TO_TRAY, true)?,
        notify_new_mail: flag(conn, NOTIFY_NEW_MAIL, true)?,
        check_for_updates: flag(conn, CHECK_FOR_UPDATES, true)?,
    })
}

/// One setting to change. Changes are never sent as a whole set, which could undo others.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Setting {
    CloseToTray,
    NotifyNewMail,
    CheckForUpdates,
}

pub fn save(conn: &Connection, setting: Setting, on: bool) -> AppResult<()> {
    let key = match setting {
        Setting::CloseToTray => CLOSE_TO_TRAY,
        Setting::NotifyNewMail => NOTIFY_NEW_MAIL,
        Setting::CheckForUpdates => CHECK_FOR_UPDATES,
    };
    set_flag(conn, key, on)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Database;

    #[test]
    fn everything_is_on_until_changed() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("test.db")).unwrap();
        let conn = db.conn().unwrap();
        let defaults = load(&conn).unwrap();
        assert!(defaults.close_to_tray && defaults.notify_new_mail && defaults.check_for_updates);

        let mut expected = defaults;
        for setting in [Setting::NotifyNewMail, Setting::CloseToTray, Setting::CheckForUpdates] {
            save(&conn, setting, false).unwrap();
            expected = expected.with(setting, false);
            assert_eq!(load(&conn).unwrap(), expected);
        }
        assert_ne!(expected, defaults);
    }
}
