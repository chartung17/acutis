//! App settings. A missing row means the default.

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::error::AppResult;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Settings {
    /// Closing the window keeps the app running in the system tray.
    pub close_to_tray: bool,
    pub notify_new_mail: bool,
    /// Look for updates in the background.
    pub check_for_updates: bool,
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

pub fn save(conn: &mut Connection, settings: Settings) -> AppResult<()> {
    let tx = conn.transaction()?;
    set_flag(&tx, CLOSE_TO_TRAY, settings.close_to_tray)?;
    set_flag(&tx, NOTIFY_NEW_MAIL, settings.notify_new_mail)?;
    set_flag(&tx, CHECK_FOR_UPDATES, settings.check_for_updates)?;
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Database;

    #[test]
    fn everything_is_on_until_changed() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("test.db")).unwrap();
        let mut conn = db.conn().unwrap();
        let defaults = load(&conn).unwrap();
        assert!(defaults.close_to_tray && defaults.notify_new_mail && defaults.check_for_updates);

        let changed = Settings {
            notify_new_mail: false,
            ..defaults
        };
        save(&mut conn, changed).unwrap();
        assert_eq!(load(&conn).unwrap(), changed);
    }
}
