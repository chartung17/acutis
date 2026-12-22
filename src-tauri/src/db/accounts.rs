//! Account rows and their connection settings.

use rusqlite::{params, Connection, OptionalExtension};

use crate::credentials::password_key;
use crate::error::{AppError, AppResult};

/// Everything needed to connect, except the secret, which lives in the keychain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountConfig {
    pub id: i64,
    pub email: String,
    pub display_name: String,
    pub provider: String,
    pub username: String,
    pub imap_host: String,
    pub imap_port: u16,
    pub imap_security: String,
    pub smtp_host: String,
    pub smtp_port: u16,
    pub smtp_security: String,
    pub auth_type: String,
}

const COLUMNS: &str = "id, email, display_name, provider, username, imap_host, imap_port,
    imap_security, smtp_host, smtp_port, smtp_security, auth_type";

fn map_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<AccountConfig> {
    Ok(AccountConfig {
        id: r.get(0)?,
        email: r.get(1)?,
        display_name: r.get(2)?,
        provider: r.get(3)?,
        username: r.get(4)?,
        imap_host: r.get(5)?,
        imap_port: r.get(6)?,
        imap_security: r.get(7)?,
        smtp_host: r.get(8)?,
        smtp_port: r.get(9)?,
        smtp_security: r.get(10)?,
        auth_type: r.get(11)?,
    })
}

/// Loads an enabled, non-demo account.
pub fn get_live_account(conn: &Connection, id: i64) -> AppResult<Option<AccountConfig>> {
    Ok(conn
        .query_row(
            &format!(
                "SELECT {COLUMNS} FROM accounts WHERE id = ?1 AND is_demo = 0 AND is_enabled = 1"
            ),
            [id],
            map_row,
        )
        .optional()?)
}

pub fn live_account_ids(conn: &Connection) -> AppResult<Vec<i64>> {
    let mut stmt =
        conn.prepare("SELECT id FROM accounts WHERE is_demo = 0 AND is_enabled = 1 ORDER BY id")?;
    let ids = stmt
        .query_map([], |r| r.get(0))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(ids)
}

/// Finds a real account by address, ignoring case.
pub fn find_live_account(conn: &Connection, email: &str) -> AppResult<Option<AccountConfig>> {
    Ok(conn
        .query_row(
            &format!("SELECT {COLUMNS} FROM accounts WHERE LOWER(email) = LOWER(?1) AND is_demo = 0"),
            [email],
            map_row,
        )
        .optional()?)
}

/// Replaces how an existing account connects. Its mail is kept.
pub fn update_connection(conn: &Connection, id: i64, account: &AccountConfig) -> AppResult<()> {
    conn.execute(
        "UPDATE accounts SET provider = ?2, username = ?3, imap_host = ?4, imap_port = ?5,
                imap_security = ?6, smtp_host = ?7, smtp_port = ?8, smtp_security = ?9,
                auth_type = ?10, updated_at = ?11
         WHERE id = ?1",
        params![
            id,
            account.provider,
            account.username,
            account.imap_host,
            account.imap_port,
            account.imap_security,
            account.smtp_host,
            account.smtp_port,
            account.smtp_security,
            account.auth_type,
            chrono::Utc::now().timestamp()
        ],
    )?;
    Ok(())
}

/// The lowest id a new account or folder may get. Work still running for a deleted one must never
/// match its replacement, but SQLite reuses the ids of deleted rows. Time in microseconds doesn't
/// repeat, and fits in a JavaScript number.
pub fn min_new_id() -> i64 {
    chrono::Utc::now().timestamp_micros()
}

/// Inserts an account and returns its id. `account.id` is ignored.
pub fn insert_account(conn: &Connection, account: &AccountConfig) -> AppResult<i64> {
    let now = chrono::Utc::now().timestamp();
    // Accounts must not share a keychain entry. SQLite's LOWER only knows ASCII.
    let key = password_key(&account.email);
    let emails = conn
        .prepare("SELECT email FROM accounts")?
        .query_map([], |r| r.get(0))?
        .collect::<Result<Vec<String>, _>>()?;
    if emails.iter().any(|email| password_key(email) == key) {
        return Err(AppError::InvalidInput(format!(
            "{} has already been added",
            account.email
        )));
    }
    conn.execute(
        "INSERT INTO accounts (
            email, display_name, provider, username, imap_host, imap_port, imap_security,
            smtp_host, smtp_port, smtp_security, auth_type, is_enabled, is_demo,
            created_at, updated_at, id
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 1, 0, ?12, ?12,
            MAX(?13, (SELECT COALESCE(MAX(id), 0) + 1 FROM accounts)))",
        params![
            account.email,
            account.display_name,
            account.provider,
            account.username,
            account.imap_host,
            account.imap_port,
            account.imap_security,
            account.smtp_host,
            account.smtp_port,
            account.smtp_security,
            account.auth_type,
            now,
            min_new_id()
        ],
    )?;
    Ok(conn.last_insert_rowid())
}

/// Deletes an account with all of its local mail. Returns its email address.
pub fn delete_account(conn: &Connection, id: i64) -> AppResult<Option<String>> {
    Ok(conn
        .query_row(
            "DELETE FROM accounts WHERE id = ?1 RETURNING email",
            [id],
            |r| r.get(0),
        )
        .optional()?)
}

pub fn delete_demo_accounts(conn: &Connection) -> AppResult<usize> {
    Ok(conn.execute("DELETE FROM accounts WHERE is_demo = 1", [])?)
}
