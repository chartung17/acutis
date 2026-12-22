//! Live mail sync. One background task per account keeps its folders matching the server.
//!
//! Security and reliability rules:
//! - Secrets come from the OS keychain (`credentials`) and are never logged or stored in SQLite.
//! - Every connection is TLS or mandatory STARTTLS with full certificate verification (`net`).
//! - Stalled connections fail quickly, and every failure except a rejected sign-in is retried.
//! - New rows are stored with `needs_index = 1`, handing them to the Tantivy indexer.

pub mod compose;
pub mod engine;
pub mod folders;
pub mod imap;
pub mod mime;
pub mod net;
pub mod providers;
pub mod push;
pub mod smtp;
#[cfg(all(test, unix))]
mod test_server;

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use async_imap::extensions::idle::IdleResponse;
use serde::Serialize;
use tokio::sync::Notify;

use crate::credentials::{password_key, SecretStore};
use crate::db::accounts::{self, AccountConfig};
use crate::db::{draft_files, pending, queries, sync_store, Database};
use crate::error::{blocking, AppError, AppResult};
use crate::search::SearchEngine;
use engine::Progress;
use imap::{ImapAuth, ImapConnection};
use net::{Security, ServerConfig, TlsSettings};

/// Small first slice so every folder shows recent mail quickly, then larger ones.
const FIRST_BUDGET: usize = 200;
const BUDGET: usize = 2000;
/// How long to wait on the inbox before checking the other folders again.
const IDLE_PERIOD: Duration = Duration::from_secs(5 * 60);
const POLL_PERIOD: Duration = Duration::from_secs(60);
const FOLDER_LIST_PERIOD: Duration = Duration::from_secs(30 * 60);
const CLOCK_CHECK: Duration = Duration::from_secs(10);
const CLOCK_JUMP: Duration = Duration::from_secs(40);
const BACKOFF_MIN: Duration = Duration::from_secs(5);
const BACKOFF_MAX: Duration = Duration::from_secs(5 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SyncState {
    Connecting,
    Syncing,
    /// Up to date and watching for new mail.
    Idle,
    /// Will retry automatically.
    Offline,
    /// Needs the user: the saved sign-in was rejected or is missing.
    AuthError,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountSyncStatus {
    pub account_id: i64,
    pub state: SyncState,
    pub message: Option<String>,
    pub last_synced_at: Option<i64>,
    /// Messages still to download in the folder being synced.
    pub remaining: usize,
}

#[derive(Debug, Clone)]
pub enum SyncEvent {
    Status(AccountSyncStatus),
    MailChanged { account_id: i64 },
}

pub type EventSink = Arc<dyn Fn(SyncEvent) + Send + Sync>;

/// Interrupts an account's wait.
#[derive(Default)]
struct Wake {
    notify: Notify,
    /// Set when the user asked for a sync, rather than only making a change to be pushed.
    full: AtomicBool,
}

impl Wake {
    fn request_sync(&self) {
        self.full.store(true, Ordering::SeqCst);
        self.notify.notify_one();
    }

    /// Waits for the user to ask for a sync. Local changes alone don't end this wait.
    async fn sync_requested(&self) {
        while !self.full.swap(false, Ordering::SeqCst) {
            self.notify.notified().await;
        }
    }
}

struct Runner {
    wake: Arc<Wake>,
    task: tauri::async_runtime::JoinHandle<()>,
}

struct Inner {
    db: Database,
    search: SearchEngine,
    secrets: Arc<dyn SecretStore>,
    tls: TlsSettings,
    events: EventSink,
    /// Drafts being sent right now, so none can be sent twice.
    sending: Mutex<HashSet<i64>>,
    runners: Mutex<HashMap<i64, Runner>>,
    statuses: Mutex<HashMap<i64, AccountSyncStatus>>,
}

#[derive(Clone)]
pub struct SyncManager {
    inner: Arc<Inner>,
}

impl SyncManager {
    pub fn new(
        db: Database,
        search: SearchEngine,
        secrets: Arc<dyn SecretStore>,
        tls: TlsSettings,
        events: EventSink,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                db,
                search,
                secrets,
                tls,
                events,
                sending: Mutex::new(HashSet::new()),
                runners: Mutex::new(HashMap::new()),
                statuses: Mutex::new(HashMap::new()),
            }),
        }
    }

    /// Starts syncing every live account.
    pub fn start_all(&self) -> AppResult<()> {
        let ids = accounts::live_account_ids(&*self.inner.db.conn()?)?;
        for id in ids {
            self.start(id);
        }
        Ok(())
    }

    /// Starts, or restarts, one account.
    pub fn start(&self, account_id: i64) {
        let wake = Arc::new(Wake::default());
        let inner = self.inner.clone();
        let task_wake = wake.clone();
        let mut runners = self.inner.runners.lock().unwrap();
        if let Some(old) = runners.remove(&account_id) {
            old.task.abort();
        }
        let task = tauri::async_runtime::spawn(async move {
            run_account(inner, account_id, task_wake).await;
        });
        runners.insert(account_id, Runner { wake, task });
    }

    pub fn stop(&self, account_id: i64) {
        if let Some(runner) = self.inner.runners.lock().unwrap().remove(&account_id) {
            runner.task.abort();
        }
        self.inner.statuses.lock().unwrap().remove(&account_id);
    }

    /// Syncs now instead of waiting. `None` means every account.
    pub fn sync_now(&self, account_id: Option<i64>) {
        for (id, runner) in self.inner.runners.lock().unwrap().iter() {
            if account_id.is_none_or(|wanted| wanted == *id) {
                runner.wake.request_sync();
            }
        }
    }

    /// Sends local changes to their servers soon.
    pub async fn push_changes(&self) -> AppResult<()> {
        let db = self.inner.db.clone();
        let ids = blocking(move || pending::accounts_with_changes(&*db.conn()?)).await?;
        let runners = self.inner.runners.lock().unwrap();
        for id in ids {
            if let Some(runner) = runners.get(&id) {
                runner.wake.notify.notify_one();
            }
        }
        Ok(())
    }

    pub fn statuses(&self) -> Vec<AccountSyncStatus> {
        let mut all: Vec<_> = self
            .inner
            .statuses
            .lock()
            .unwrap()
            .values()
            .cloned()
            .collect();
        all.sort_by_key(|s| s.account_id);
        all
    }

    /// Verifies settings and a password by signing in to both servers, without saving anything.
    pub async fn test_sign_in(&self, account: &AccountConfig, password: &str) -> AppResult<()> {
        let auth = ImapAuth::Password {
            username: account.username.clone(),
            password: password.to_string(),
        };
        ImapConnection::connect(&imap_server(account)?, &self.inner.tls.config, &auth)
            .await?
            .logout()
            .await;
        smtp::test(&self.inner.smtp(account, password)?).await
    }

    pub async fn set_password(&self, email: &str, password: String) -> AppResult<()> {
        let secrets = self.inner.secrets.clone();
        let key = password_key(email);
        blocking(move || secrets.set(&key, &password)).await
    }

    /// Stops syncing an account and deletes its local mail and saved password.
    pub async fn remove_account(&self, account_id: i64) -> AppResult<()> {
        self.stop(account_id);
        let inner = self.inner.clone();
        blocking(move || {
            let email = accounts::delete_account(&*inner.db.conn()?, account_id)?
                .ok_or_else(|| AppError::NotFound(format!("Account {account_id} not found")))?;
            inner.search.notify_indexer();
            inner.secrets.delete(&password_key(&email))
        })
        .await
    }

    /// Sends a draft. On success the draft is gone and a copy is on its way to the Sent folder;
    /// on failure the draft is untouched.
    pub async fn send_draft(&self, draft_id: i64) -> AppResult<()> {
        if !self.inner.sending.lock().unwrap().insert(draft_id) {
            return Err(AppError::InvalidInput(
                "this message is already being sent".to_string(),
            ));
        }
        let result = self.send_draft_once(draft_id).await;
        self.inner.sending.lock().unwrap().remove(&draft_id);
        result
    }

    async fn send_draft_once(&self, draft_id: i64) -> AppResult<()> {
        let db = self.inner.db.clone();
        let (account, outgoing) = blocking(move || {
            let conn = db.conn()?;
            let draft = queries::get_draft(&conn, draft_id)?;
            let account = accounts::get_live_account(&conn, draft.account_id)?
                .ok_or_else(|| AppError::InvalidInput("sample accounts can't send mail".into()))?;
            let reply = match draft.reply_to_message_id {
                Some(id) if draft.mode != "forward" => queries::reply_context(&conn, id)?,
                _ => None,
            };
            let files = draft_files::load(&conn, draft_id)?;
            let outgoing = compose::build(
                &account.display_name,
                &account.email,
                &draft,
                files,
                reply.as_ref(),
            )?;
            Ok((account, outgoing))
        })
        .await?;

        let password = self.inner.password(&account).await?;
        let transport = self.inner.smtp(&account, &password)?;
        // Gmail files sent mail itself.
        let copy = (account.smtp_host != "smtp.gmail.com").then(|| outgoing.sent_copy());
        smtp::send(&transport, outgoing.message).await?;

        let db = self.inner.db.clone();
        blocking(move || {
            let copy = copy.as_deref().map(|raw| (outgoing.message_id.as_str(), raw));
            pending::record_sent(&mut *db.conn()?, account.id, draft_id, copy)
        })
        .await?;
        self.push_changes().await
    }

    /// Downloads a complete message from the server over a separate short-lived connection.
    pub async fn fetch_raw(&self, message_id: i64) -> AppResult<Vec<u8>> {
        let db = self.inner.db.clone();
        let (location, account) = blocking(move || {
            let conn = db.conn()?;
            let location = sync_store::remote_location(&conn, message_id)?;
            let account = accounts::get_live_account(&conn, location.account_id)?
                .ok_or_else(|| AppError::NotFound("Account not found".to_string()))?;
            Ok((location, account))
        })
        .await?;

        let mut conn = self.inner.connect(&account).await?;
        let mailbox = conn.examine(&location.folder_path).await?;
        if mailbox.uid_validity != location.uid_validity {
            return Err(AppError::NotFound(
                "This folder changed on the server. Sync and try again".to_string(),
            ));
        }
        let body = conn
            .uid_fetch(&location.uid.to_string(), "(UID BODY.PEEK[])")
            .await?
            .into_iter()
            .find_map(|m| m.body);
        conn.logout().await;
        body.ok_or_else(|| {
            AppError::NotFound("This message is no longer on the server".to_string())
        })
    }

    /// Downloads the rest of a large message and stores it.
    pub async fn complete_message(&self, message_id: i64) -> AppResult<()> {
        let raw = self.fetch_raw(message_id).await?;
        let inner = self.inner.clone();
        blocking(move || {
            let parsed = mime::parse_message(&raw, None);
            sync_store::complete_message(&mut *inner.db.conn()?, message_id, &parsed)?;
            inner.search.notify_indexer();
            Ok(())
        })
        .await
    }
}

pub fn imap_server(account: &AccountConfig) -> AppResult<ServerConfig> {
    Ok(ServerConfig {
        host: account.imap_host.clone(),
        port: account.imap_port,
        security: Security::parse(&account.imap_security)?,
    })
}

impl Inner {
    async fn password(&self, account: &AccountConfig) -> AppResult<String> {
        let secrets = self.secrets.clone();
        let key = password_key(&account.email);
        blocking(move || secrets.get(&key)).await?.ok_or_else(|| {
            AppError::Auth("no password is saved for this account. Enter it again".to_string())
        })
    }

    fn smtp(&self, account: &AccountConfig, password: &str) -> AppResult<smtp::Transport> {
        let server = ServerConfig {
            host: account.smtp_host.clone(),
            port: account.smtp_port,
            security: Security::parse(&account.smtp_security)?,
        };
        smtp::transport(&server, &self.tls.extra_roots, &account.username, password)
    }

    async fn connect(&self, account: &AccountConfig) -> AppResult<ImapConnection> {
        let password = self.password(account).await?;
        let auth = ImapAuth::Password {
            username: account.username.clone(),
            password,
        };
        ImapConnection::connect(&imap_server(account)?, &self.tls.config, &auth).await
    }

    fn set_status(&self, account_id: i64, update: impl FnOnce(&mut AccountSyncStatus)) {
        let status = {
            let mut statuses = self.statuses.lock().unwrap();
            let status = statuses.entry(account_id).or_insert(AccountSyncStatus {
                account_id,
                state: SyncState::Connecting,
                message: None,
                last_synced_at: None,
                remaining: 0,
            });
            update(status);
            status.clone()
        };
        (self.events)(SyncEvent::Status(status));
    }

    fn set_state(&self, account_id: i64, state: SyncState, message: Option<String>) {
        self.set_status(account_id, |s| {
            s.state = state;
            s.message = message;
            s.remaining = 0;
        });
    }
}

struct AccountProgress<'a> {
    inner: &'a Inner,
    account_id: i64,
}

impl Progress for AccountProgress<'_> {
    fn mail_changed(&self, remaining: usize) {
        self.inner.search.notify_indexer();
        self.inner
            .set_status(self.account_id, |s| s.remaining = remaining);
        (self.inner.events)(SyncEvent::MailChanged {
            account_id: self.account_id,
        });
    }
}

/// Doubles from `BACKOFF_MIN` to `BACKOFF_MAX`, jittered so accounts don't reconnect in lockstep.
fn backoff(failures: u32) -> Duration {
    let base = BACKOFF_MIN
        .saturating_mul(1 << failures.saturating_sub(1).min(10))
        .min(BACKOFF_MAX);
    base.mul_f64(0.75 + rand::random::<f64>() * 0.5)
}

async fn run_account(inner: Arc<Inner>, account_id: i64, wake: Arc<Wake>) {
    let mut failures = 0u32;
    loop {
        let err = match run_session(&inner, account_id, &wake, &mut failures).await {
            Ok(SessionEnd::AccountGone) => return,
            Ok(SessionEnd::Woke) => {
                failures = 0;
                continue;
            }
            Err(e) => e,
        };
        failures += 1;
        match err {
            // Repeating a rejected sign-in can lock the account, so wait for the user.
            AppError::Auth(_) | AppError::Keychain(_) => {
                inner.set_state(account_id, SyncState::AuthError, Some(err.to_string()));
                wake.sync_requested().await;
            }
            err => {
                tracing::warn!(account_id, failures, error = %err, "sync interrupted");
                inner.set_state(account_id, SyncState::Offline, Some(err.to_string()));
                let _ = tokio::time::timeout(backoff(failures), wake.sync_requested()).await;
            }
        }
    }
}

enum SessionEnd {
    AccountGone,
    /// The computer slept, so the connection can't be trusted: reconnect at once.
    Woke,
}

/// Runs one connection until it fails.
async fn run_session(
    inner: &Inner,
    account_id: i64,
    wake: &Wake,
    failures: &mut u32,
) -> AppResult<SessionEnd> {
    let db = inner.db.clone();
    let account = blocking(move || accounts::get_live_account(&*db.conn()?, account_id)).await?;
    let Some(account) = account else {
        return Ok(SessionEnd::AccountGone);
    };

    inner.set_state(account_id, SyncState::Connecting, None);
    let mut conn = inner.connect(&account).await?;
    let progress = AccountProgress { inner, account_id };
    let mut folders_listed: Option<tokio::time::Instant> = None;
    let mut skipped_wait = false;

    loop {
        wake.full.store(false, Ordering::SeqCst);
        inner.set_state(account_id, SyncState::Syncing, None);
        if folders_listed.is_none_or(|t| t.elapsed() >= FOLDER_LIST_PERIOD) {
            engine::sync_folder_list(&mut conn, &inner.db, account_id).await?;
            folders_listed = Some(tokio::time::Instant::now());
        }
        let mut budget = FIRST_BUDGET;
        while engine::sync_round(&mut conn, &inner.db, account_id, budget, &progress).await? {
            budget = BUDGET;
        }
        *failures = 0;
        inner.set_status(account_id, |s| {
            s.state = SyncState::Idle;
            s.remaining = 0;
            s.last_synced_at = Some(chrono::Utc::now().timestamp());
        });
        (inner.events)(SyncEvent::MailChanged { account_id });

        loop {
            match wait_for_changes(&mut conn, &inner.db, account_id, wake, skipped_wait).await? {
                Wait::Woke => return Ok(SessionEnd::Woke),
                Wait::AlreadyChanged => {
                    skipped_wait = true;
                    break;
                }
                Wait::Changed => {
                    skipped_wait = false;
                    break;
                }
                Wait::Requested if wake.full.load(Ordering::SeqCst) => {
                    skipped_wait = false;
                    break;
                }
                // The user changed something: push it and only refresh the folders involved.
                Wait::Requested => {
                    let touched = push::push_changes(&mut conn, &inner.db, account_id, false).await?;
                    engine::sync_only(
                        &mut conn, &inner.db, account_id, &touched, BUDGET, &progress,
                    )
                    .await?;
                }
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Wait {
    Changed,
    /// Something in the app asked for attention.
    Requested,
    /// The inbox changed between the sync and this wait.
    AlreadyChanged,
    Woke,
}

/// Waits for new mail, a user request, or the next periodic check.
async fn wait_for_changes(
    conn: &mut ImapConnection,
    db: &Database,
    account_id: i64,
    wake: &Wake,
    skipped_last_wait: bool,
) -> AppResult<Wait> {
    let db = db.clone();
    let inbox = blocking(move || {
        Ok(sync_store::syncable_folders(&*db.conn()?, account_id)?
            .into_iter()
            .find(|f| f.role == "inbox"))
    })
    .await?
    .ok_or_else(|| AppError::Protocol("the account has no inbox".to_string()))?;

    // IDLE only reports what happens after it starts, so check for mail that slipped in since.
    let mailbox = conn.select(&inbox.path).await?;
    let changed = inbox.remote_exists != Some(mailbox.exists)
        || mailbox.uid_next.is_some_and(|n| n != inbox.last_uid + 1);
    // Never skip twice in a row, in case a server reports inconsistent numbers.
    if changed && !skipped_last_wait {
        return Ok(Wait::AlreadyChanged);
    }

    if !conn.caps.idle {
        return Ok(tokio::select! {
            _ = tokio::time::sleep(POLL_PERIOD) => Wait::Changed,
            _ = wake.notify.notified() => Wait::Requested,
            _ = clock_jump() => Wait::Woke,
        });
    }

    let mut idle = conn.take_session()?.idle();
    idle.init().await?;
    idle.as_mut().set_timeout(None);
    let outcome = {
        let (server_event, _stop) = idle.wait_with_timeout(IDLE_PERIOD);
        tokio::select! {
            event = server_event => match event? {
                IdleResponse::NewData(_) | IdleResponse::Timeout => Wait::Changed,
                // Nothing interrupts the wait on our side, so the server hung up.
                IdleResponse::ManualInterrupt => {
                    return Err(AppError::Network("the server closed the connection".to_string()))
                }
            },
            // Keepalives reset the timeout above, so bound the total wait too.
            _ = tokio::time::sleep(IDLE_PERIOD) => Wait::Changed,
            _ = wake.notify.notified() => Wait::Requested,
            _ = clock_jump() => Wait::Woke,
        }
    };
    if outcome == Wait::Woke {
        return Ok(outcome);
    }
    // A dead connection shows up here; don't let it hold things up.
    idle.as_mut().set_timeout(Some(Duration::from_secs(15)));
    conn.restore_session(idle.done().await?);
    conn.session()?
        .get_mut()
        .set_timeout(Some(net::STALL_TIMEOUT));
    Ok(outcome)
}

/// Resolves once the wall clock moves much further than the time spent waiting, which means the
/// computer was asleep.
async fn clock_jump() {
    let mut last = SystemTime::now();
    loop {
        tokio::time::sleep(CLOCK_CHECK).await;
        let now = SystemTime::now();
        if now.duration_since(last).unwrap_or_default() > CLOCK_JUMP {
            return;
        }
        last = now;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_grows_and_is_capped() {
        assert!(backoff(1) >= BACKOFF_MIN.mul_f64(0.75));
        assert!(backoff(1) <= BACKOFF_MIN.mul_f64(1.25));
        assert!(backoff(3) >= Duration::from_secs(15));
        for n in [10, 50, u32::MAX] {
            assert!(backoff(n) <= BACKOFF_MAX.mul_f64(1.25));
        }
    }
}
