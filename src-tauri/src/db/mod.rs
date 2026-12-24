pub mod accounts;
pub mod draft_files;
pub mod draft_sync;
pub mod migrations;
pub mod pending;
pub mod queries;
pub mod seed;
pub mod settings;
pub mod sync_store;

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use r2d2::Pool;
use r2d2_sqlite::SqliteConnectionManager;
use rusqlite::Connection;

use crate::error::{AppError, AppResult};
use crate::security;

pub type DbPool = Pool<SqliteConnectionManager>;

const SCHEMA_SQL: &str = include_str!("schema.sql");

#[derive(Clone)]
pub struct Database {
    pool: DbPool,
    /// Whether the log may still contain text that should be gone. Shared by all clones, and locked
    /// while clearing it: otherwise an earlier success could hide a later failure.
    is_log_unclean: Arc<Mutex<bool>>,
}

impl Database {
    pub fn open(path: &Path) -> AppResult<Self> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                security::create_private_dir(parent)?;
            }
        }

        let manager = SqliteConnectionManager::file(path).with_init(|conn| {
            configure_connection(conn)?;
            Ok(())
        });

        let pool = Pool::builder()
            .max_size(12)
            .connection_timeout(Duration::from_secs(10))
            .build(manager)?;

        {
            let mut conn = pool.get()?;
            conn.execute_batch(SCHEMA_SQL)?;
            migrations::run(&mut conn)?;
        }

        // Restrict SQLite DB + WAL/SHM files to owner-only (0600 on Unix)
        security::restrict_file_permissions(path)?;
        let wal_path = path.with_file_name(format!(
            "{}-wal",
            path.file_name().and_then(|n| n.to_str()).unwrap_or("acutis.db")
        ));
        let shm_path = path.with_file_name(format!(
            "{}-shm",
            path.file_name().and_then(|n| n.to_str()).unwrap_or("acutis.db")
        ));
        security::restrict_file_permissions(&wal_path)?;
        security::restrict_file_permissions(&shm_path)?;

        Ok(Self {
            pool,
            // Text may be left from before the start.
            is_log_unclean: Arc::new(Mutex::new(true)),
        })
    }

    /// Empties the write-ahead log, which can still contain deleted text. Fails if another
    /// connection keeps using it: then the indexer tries again.
    pub fn clear_log(&self) -> AppResult<()> {
        let mut is_unclean = self.is_log_unclean.lock().unwrap();
        *is_unclean = true;
        let conn = self.conn()?;
        let is_busy: bool =
            conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))?;
        if is_busy {
            return Err(AppError::App("the database's log is in use".to_string()));
        }
        *is_unclean = false;
        Ok(())
    }

    pub fn is_log_unclean(&self) -> bool {
        *self.is_log_unclean.lock().unwrap()
    }

    pub fn conn(&self) -> AppResult<r2d2::PooledConnection<SqliteConnectionManager>> {
        Ok(self.pool.get()?)
    }
}

fn configure_connection(conn: &mut Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "
        PRAGMA journal_mode = WAL;
        PRAGMA synchronous = NORMAL;
        PRAGMA foreign_keys = ON;
        PRAGMA busy_timeout = 5000;
        PRAGMA secure_delete = ON;
        PRAGMA temp_store = MEMORY;
        PRAGMA cache_size = -64000;
        ",
    )?;
    Ok(())
}
