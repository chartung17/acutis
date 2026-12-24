//! Live mail sync. One background task per account keeps its folders matching the server.
//!
//! Security and reliability rules:
//! - Secrets come from the OS keychain (`credentials`) and are never logged or stored in SQLite.
//! - Every connection is TLS or mandatory STARTTLS with full certificate verification (`net`).
//! - Stalled connections fail quickly, and every failure except a rejected sign-in is retried.
//! - New rows are stored with `needs_index = 1`, handing them to the Tantivy indexer.

pub mod compose;
pub mod drafts;
pub mod engine;
pub mod folders;
pub mod imap;
pub mod mime;
mod mime_guard;
pub mod net;
pub mod oauth;
pub mod providers;
pub mod push;
mod response_guard;
pub mod smtp;
#[cfg(all(test, unix))]
mod gmail_tests;
#[cfg(all(test, unix))]
mod test_server;

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use async_imap::extensions::idle::IdleResponse;
use serde::Serialize;
use tokio::sync::Notify;

use crate::credentials::{oauth_key, password_key, SecretStore};
use crate::db::accounts::{self, AccountConfig};
use crate::db::{draft_files, draft_sync, pending, queries, sync_store, Database};
use crate::error::{blocking, AppError, AppResult};
use crate::search::SearchEngine;
use drafts::DraftUse;
use engine::Progress;
use imap::{ImapConnection, MailAuth};
use net::{Security, ServerConfig, TlsSettings};
use oauth::GoogleClient;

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
/// Access tokens are renewed this long before they expire.
const TOKEN_MARGIN: Duration = Duration::from_secs(5 * 60);
pub const OAUTH: &str = "oauth2";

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SendOutcome {
    Sent,
    /// The message may have been sent, now or in an earlier attempt. The draft is kept.
    Unknown,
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
    /// Unread messages arrived since the last sync. They may not be in the inbox.
    MailArrived { message_ids: Vec<i64> },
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

/// Keeps messages from being sent until it is dropped.
pub struct SendingBlock(Arc<Inner>);

impl SendingBlock {
    /// Whether it has kept a message from being sent.
    pub fn was_needed(&self) -> bool {
        self.0.in_use.lock().unwrap().was_refused
    }
}

impl Drop for SendingBlock {
    fn drop(&mut self) {
        self.0.in_use.lock().unwrap().is_blocked = false;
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
    /// Held while an account row and its keychain entry are read or changed together, so a
    /// password is never paired with another account's server.
    accounts_lock: Mutex<()>,
    tls: TlsSettings,
    google: Option<GoogleClient>,
    /// OAuth access tokens and when to stop using them, by account. Never stored. Written with
    /// `accounts_lock` held, so that a token of an earlier sign-in can't be added late.
    access_tokens: Mutex<HashMap<i64, (String, tokio::time::Instant)>>,
    /// Ends a Google sign-in that is waiting for the browser.
    cancel_sign_in: Notify,
    events: EventSink,
    /// Serializes sign-ins made outside the background tasks.
    foreground: tokio::sync::Mutex<()>,
    in_use: Arc<Mutex<DraftUse>>,
    /// Uploads drafts once they haven't been changed for a while.
    draft_timer: Mutex<Option<tauri::async_runtime::JoinHandle<()>>>,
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
        google: Option<GoogleClient>,
        events: EventSink,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                db,
                search,
                secrets,
                accounts_lock: Mutex::new(()),
                tls,
                google,
                access_tokens: Default::default(),
                cancel_sign_in: Notify::new(),
                events,
                in_use: Default::default(),
                draft_timer: Mutex::new(None),
                foreground: tokio::sync::Mutex::new(()),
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
        // Drafts changed shortly before the app was closed aren't due yet.
        self.drafts_changed();
        Ok(())
    }

    /// Starts, or restarts, one account.
    pub fn start(&self, account_id: i64) {
        self.spawn_runner(account_id, None);
    }

    /// With `rejected`, the account waits for the user instead of signing in.
    fn spawn_runner(&self, account_id: i64, rejected: Option<AppError>) {
        let wake = Arc::new(Wake::default());
        let inner = self.inner.clone();
        let task_wake = wake.clone();
        let mut runners = self.inner.runners.lock().unwrap();
        if let Some(old) = runners.remove(&account_id) {
            old.task.abort();
        }
        let paused = rejected.is_some();
        if let Some(err) = rejected {
            let message = Some(err.to_string());
            self.inner
                .set_state(account_id, SyncState::AuthError, message);
        }
        let task = tauri::async_runtime::spawn(async move {
            if paused {
                task_wake.sync_requested().await;
            }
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
        let ids = blocking(move || {
            let conn = db.conn()?;
            let mut ids: HashSet<i64> = pending::accounts_with_changes(&conn)?.into_iter().collect();
            ids.extend(draft_sync::accounts_with_uploads(&conn)?);
            Ok(ids)
        })
        .await?;
        self.wake(ids);
        Ok(())
    }

    fn wake(&self, account_ids: impl IntoIterator<Item = i64>) {
        let runners = self.inner.runners.lock().unwrap();
        for id in account_ids {
            if let Some(runner) = runners.get(&id) {
                runner.wake.notify.notify_one();
            }
        }
    }

    /// Call when drafts were changed. They are uploaded once they are left alone for a while.
    pub fn drafts_changed(&self) {
        let mut timer = self.inner.draft_timer.lock().unwrap();
        if let Some(running) = timer.take() {
            running.abort();
        }
        let manager = self.clone();
        *timer = Some(tauri::async_runtime::spawn(async move {
            if let Err(e) = manager.upload_when_due().await {
                // The next sync uploads them.
                tracing::warn!(error = %e, "could not schedule uploading drafts");
            }
        }));
    }

    async fn upload_when_due(&self) -> AppResult<()> {
        loop {
            let db = self.inner.db.clone();
            let (due, next) = blocking(move || {
                let conn = db.conn()?;
                // In this order, a draft that becomes due in between is in both, not in neither.
                let next = draft_sync::next_due(&conn)?;
                Ok((draft_sync::accounts_with_uploads(&conn)?, next))
            })
            .await?;
            // First, as the timer this one replaced may not have got to it.
            self.wake(due);
            let Some(wait) = next else { return Ok(()) };
            tokio::time::sleep(wait).await;
        }
    }

    pub fn set_open_drafts(&self, ids: HashSet<i64>) {
        self.inner.in_use.lock().unwrap().open = ids;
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
        let auth = MailAuth::Password {
            username: account.username.clone(),
            password: password.to_string(),
        };
        self.test_auth(account, &auth).await
    }

    async fn test_auth(&self, account: &AccountConfig, auth: &MailAuth) -> AppResult<()> {
        ImapConnection::connect(&imap_server(account)?, &self.inner.tls.config, auth)
            .await?
            .logout()
            .await;
        smtp::test(&self.inner.smtp(account, auth)?).await
    }

    pub fn can_sign_in_with_google(&self) -> bool {
        self.inner.google.is_some()
    }

    /// Gives up on a Google sign-in, for example because the user closed the dialog.
    pub fn cancel_google_sign_in(&self) {
        self.inner.cancel_sign_in.notify_waiters();
    }

    /// Signs in with Google in the system browser, then adds the account or, if `existing` is
    /// set, updates how that account signs in. A new account must have the address `email`.
    pub async fn sign_in_with_google(
        &self,
        existing: Option<i64>,
        email: String,
        display_name: String,
        servers: providers::ServerSettings,
        open: impl FnOnce(&str) -> AppResult<()> + Send + 'static,
    ) -> AppResult<i64> {
        let client = self.inner.google()?;
        // Only one can wait for the browser at a time.
        self.cancel_google_sign_in();
        // Before anything is awaited, so that cancelling is never missed.
        let cancelled = self.inner.cancel_sign_in.notified();
        let expected = match existing {
            Some(id) => {
                let db = self.inner.db.clone();
                let account = blocking(move || accounts::get_live_account(&*db.conn()?, id)).await?;
                Some(account.ok_or_else(|| AppError::NotFound(format!("Account {id} not found")))?)
            }
            None => None,
        };
        // Changes and mail waiting to be sent to one server must never reach another.
        if expected.as_ref().is_some_and(|a| {
            !a.imap_host.eq_ignore_ascii_case(&servers.imap_host)
                || !a.smtp_host.eq_ignore_ascii_case(&servers.smtp_host)
        }) {
            return Err(AppError::InvalidInput(
                "this account uses a different mail server. Remove it and add it again to sign in \
                 with Google"
                    .to_string(),
            ));
        }
        let prepare = async {
            let email = expected.as_ref().map_or(email.trim(), |a| a.email.as_str());
            let signed_in = oauth::sign_in(client, &self.inner.tls, Some(email), open).await?;
            // The browser may be signed in to someone else's account.
            if !email.eq_ignore_ascii_case(&signed_in.email) {
                return Err(AppError::InvalidInput(format!(
                    "that is a different Google account ({}). Sign in with {email}, or enter the \
                     other address first to add that account",
                    signed_in.email
                )));
            }
            let account = self
                .test_google_account(&signed_in, &display_name, servers)
                .await?;
            // As in `replace_password`.
            let turn = self.inner.foreground.lock().await;
            Ok((account, signed_in, turn))
        };
        let (account, signed_in, _turn) = tokio::select! {
            // In this order, so cancelling wins if both are ready.
            biased;
            _ = cancelled => {
                return Err(AppError::InvalidInput("sign-in was cancelled".to_string()));
            }
            result = prepare => result?,
        };
        self.save_google_account(expected, account, signed_in).await
    }

    async fn test_google_account(
        &self,
        signed_in: &oauth::SignIn,
        display_name: &str,
        servers: providers::ServerSettings,
    ) -> AppResult<AccountConfig> {
        let email = signed_in.email.clone();
        let account = AccountConfig {
            id: 0,
            username: email.clone(),
            display_name: display_name.trim().to_string(),
            provider: servers.provider,
            imap_host: servers.imap_host,
            imap_port: servers.imap_port,
            imap_security: servers.imap_security,
            smtp_host: servers.smtp_host,
            smtp_port: servers.smtp_port,
            smtp_security: servers.smtp_security,
            auth_type: OAUTH.to_string(),
            email: email.clone(),
        };
        let auth = MailAuth::OAuth {
            username: email,
            access_token: signed_in.access.token.clone(),
        };
        self.test_auth(&account, &auth).await?;
        Ok(account)
    }

    /// Saves a tested sign-in for the `expected` account, which must not have been changed or
    /// removed since. Without one, it adds an account and never changes an existing one.
    async fn save_google_account(
        &self,
        expected: Option<AccountConfig>,
        account: AccountConfig,
        signed_in: oauth::SignIn,
    ) -> AppResult<i64> {
        let inner = self.inner.clone();
        let refresh_token = signed_in.refresh_token;
        let id = blocking(move || {
            let _guard = inner.accounts_lock.lock().unwrap();
            if let Some(expected) = &expected {
                inner.check_unchanged(expected)?;
            }
            let conn = inner.db.conn()?;
            let (new_key, old_key) = (oauth_key(&account.email), password_key(&account.email));
            let id = inner.replace_secret(&new_key, &refresh_token, &old_key, || match &expected {
                Some(expected) => {
                    accounts::update_connection(&conn, expected.id, &account).map(|()| expected.id)
                }
                None => accounts::insert_account(&conn, &account),
            })?;
            inner.remember_token(id, signed_in.access);
            Ok(id)
        })
        .await?;
        self.start(id);
        Ok(id)
    }

    #[cfg(test)]
    pub async fn set_password(&self, email: &str, password: String) -> AppResult<()> {
        self.inner.secrets.set(&password_key(email), &password)
    }

    /// Saves an account whose sign-in has been tested, and starts syncing it.
    pub async fn add_account(&self, account: AccountConfig, password: String) -> AppResult<i64> {
        let inner = self.inner.clone();
        let id = blocking(move || {
            let _guard = inner.accounts_lock.lock().unwrap();
            let conn = inner.db.conn()?;
            let id = accounts::insert_account(&conn, &account)?;
            if let Err(e) = inner.secrets.set(&password_key(&account.email), &password) {
                accounts::delete_account(&conn, id)?;
                return Err(e);
            }
            Ok(id)
        })
        .await?;
        self.start(id);
        Ok(id)
    }

    /// Saves a new password that has been tested against exactly this account. An account that
    /// used Google sign-in switches to the password.
    pub async fn replace_password(
        &self,
        account: AccountConfig,
        password: String,
    ) -> AppResult<()> {
        let id = account.id;
        let inner = self.inner.clone();
        // A sign-in still using the old password must not report its rejection after this.
        let _turn = self.inner.foreground.lock().await;
        blocking(move || {
            let _guard = inner.accounts_lock.lock().unwrap();
            inner.check_unchanged(&account)?;
            let conn = inner.db.conn()?;
            let (new_key, old_key) = (password_key(&account.email), oauth_key(&account.email));
            inner.replace_secret(&new_key, &password, &old_key, || {
                if account.auth_type != OAUTH {
                    return Ok(());
                }
                let mut switched = account.clone();
                switched.auth_type = "password".to_string();
                accounts::update_connection(&conn, account.id, &switched)
            })?;
            inner.forget_token(id);
            Ok(())
        })
        .await?;
        self.start(id);
        Ok(())
    }

    /// Stops syncing an account and deletes its local mail and saved sign-in.
    pub async fn remove_account(&self, account_id: i64) -> AppResult<()> {
        self.stop(account_id);
        let inner = self.inner.clone();
        let result = blocking(move || {
            let _guard = inner.accounts_lock.lock().unwrap();
            let conn = inner.db.conn()?;
            let account = accounts::get_live_account(&conn, account_id)?
                .ok_or_else(|| AppError::NotFound(format!("Account {account_id} not found")))?;
            inner.forget_token(account_id);
            // Secrets go first: if the keychain fails, removal can be tried again. The one in use
            // goes last, so that the account still works until then.
            let (password, oauth) = (password_key(&account.email), oauth_key(&account.email));
            let (unused, used) = match account.auth_type.as_str() {
                OAUTH => (password, oauth),
                _ => (oauth, password),
            };
            let secret = inner.secrets.get(&used)?;
            inner.secrets.delete(&unused)?;
            inner.secrets.delete(&used)?;
            if let Err(e) = accounts::delete_account(&conn, account_id) {
                if let Some(secret) = secret {
                    inner.secrets.set(&used, &secret)?;
                }
                return Err(e);
            }
            drop((conn, _guard));
            if let Err(e) = inner.db.clear_log() {
                tracing::warn!(error = %e, "could not clear the database's log; will retry");
            }
            inner.search.notify_indexer();
            Ok(())
        })
        .await;
        if result.is_err() {
            self.start(account_id);
        }
        result
    }

    /// Drafts being sent right now.
    pub fn sending(&self) -> HashSet<i64> {
        self.inner.in_use.lock().unwrap().sending.clone()
    }

    /// For quitting and installing an update. Messages that are being sent already carry on, see
    /// `sending`. `None` if sending is blocked already.
    pub fn block_sending(&self) -> Option<SendingBlock> {
        let mut in_use = self.inner.in_use.lock().unwrap();
        if in_use.is_blocked {
            return None;
        }
        in_use.is_blocked = true;
        in_use.was_refused = false;
        Some(SendingBlock(self.inner.clone()))
    }

    /// Sends a draft. If it was sent, the draft is gone and a copy is on its way to the Sent
    /// folder. An error means it was not sent. A draft that may have been sent before is only sent
    /// again with `resend`.
    pub async fn send_draft(&self, draft_id: i64, resend: bool) -> AppResult<SendOutcome> {
        {
            let mut in_use = self.inner.in_use.lock().unwrap();
            if in_use.is_blocked {
                in_use.was_refused = true;
                return Err(AppError::App("Acutis Mail is closing".to_string()));
            }
            if !in_use.sending.insert(draft_id) {
                return Err(AppError::InvalidInput(
                    "this message is already being sent".to_string(),
                ));
            }
        }
        let result = self.send_draft_once(draft_id, resend).await;
        self.inner.in_use.lock().unwrap().sending.remove(&draft_id);
        result
    }

    async fn send_draft_once(&self, draft_id: i64, resend: bool) -> AppResult<SendOutcome> {
        let db = self.inner.db.clone();
        let prepared = blocking(move || {
            let conn = db.conn()?;
            let draft = queries::get_draft(&conn, draft_id)?;
            if !resend && pending::send_attempted(&conn, draft_id)? {
                return Ok(None);
            }
            let account = accounts::get_live_account(&conn, draft.account_id)?
                .ok_or_else(|| AppError::InvalidInput("sample accounts can't send mail".into()))?;
            let reply = queries::reply_context(&conn, draft_id)?;
            let files = draft_files::load(&conn, draft_id)?;
            let outgoing = compose::build(
                &account.display_name,
                &account.email,
                &draft,
                files,
                reply.as_ref(),
            )?;
            Ok(Some((account, outgoing)))
        })
        .await?;
        let Some((account, outgoing)) = prepared else {
            return Ok(SendOutcome::Unknown);
        };

        self.inner.check_sign_in(account.id)?;
        let auth = self.inner.auth(&account).await?;
        let transport = self.inner.smtp(&account, &auth)?;
        // Gmail files sent mail itself.
        let is_gmail = account.auth_type == OAUTH || account.smtp_host == "smtp.gmail.com";
        let copy = (!is_gmail).then(|| outgoing.sent_copy());
        // Most problems show up here, where it is certain that nothing has been sent.
        if let Err(e) = smtp::test(&transport).await {
            return Err(self.not_sent(account.id, &auth, e).await);
        }

        // Saved first, so that a crash can't make a sent message look unsent.
        self.set_send_attempted(draft_id, true).await?;
        match smtp::send(&transport, outgoing.message).await {
            Ok(true) => {}
            Ok(false) => return Ok(SendOutcome::Unknown),
            Err(e) => {
                if let Err(e) = self.set_send_attempted(draft_id, false).await {
                    tracing::warn!(error = %e, "could not record that a message was not sent");
                }
                return Err(self.not_sent(account.id, &auth, e).await);
            }
        }

        let db = self.inner.db.clone();
        let recorded = blocking(move || {
            let copy = copy.as_deref().map(|raw| (outgoing.message_id.as_str(), raw));
            pending::record_sent(&mut *db.conn()?, account.id, draft_id, copy)
        })
        .await;
        if let Err(e) = recorded {
            tracing::error!(error = %e, "a message was sent, but could not be recorded");
            return Ok(SendOutcome::Unknown);
        }
        if let Err(e) = self.push_changes().await {
            // The copy stays queued for the next sync.
            tracing::warn!(error = %e, "could not start filing a sent message");
        }
        Ok(SendOutcome::Sent)
    }

    async fn not_sent(&self, account_id: i64, auth: &MailAuth, error: AppError) -> AppError {
        if matches!(error, AppError::Auth(_)) {
            // Trying again then gets a new token.
            self.inner.forget_rejected(account_id, auth);
        }
        error
    }

    async fn set_send_attempted(&self, draft_id: i64, attempted: bool) -> AppResult<()> {
        let db = self.inner.db.clone();
        blocking(move || pending::set_send_attempted(&*db.conn()?, draft_id, attempted)).await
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

        let mut conn = {
            // One at a time, so a rejected password isn't tried again by the next in line.
            let _turn = self.inner.foreground.lock().await;
            self.inner.check_sign_in(account.id)?;
            match self.inner.connect(&account).await {
                Err(AppError::Auth(e)) => {
                    self.spawn_runner(account.id, Some(AppError::Auth(e.clone())));
                    return Err(AppError::Auth(e));
                }
                other => other?,
            }
        };
        let mailbox = conn.examine(&location.folder_path).await?;
        if mailbox.uid_validity != location.uid_validity {
            return Err(AppError::NotFound(
                "This folder changed on the server. Sync and try again".to_string(),
            ));
        }
        let body = conn
            .uid_fetch_large(location.uid, "(UID BODY.PEEK[])")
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
    /// Saves a sign-in, runs `save` to make the account use it, and deletes the one it replaces.
    /// In this order the account can sign in even if the app is stopped halfway.
    fn replace_secret<T>(
        &self,
        new_key: &str,
        secret: &str,
        old_key: &str,
        save: impl FnOnce() -> AppResult<T>,
    ) -> AppResult<T> {
        let previous = self.secrets.get(new_key)?;
        let result = self.secrets.set(new_key, secret).and_then(|()| save());
        let cleaned_up = match (&result, previous) {
            // Removing the account tries this again.
            (Ok(_), _) => self.secrets.delete(old_key),
            (Err(_), Some(previous)) => self.secrets.set(new_key, &previous),
            (Err(_), None) => self.secrets.delete(new_key),
        };
        if let Err(e) = cleaned_up {
            tracing::warn!(error = %e, "could not clean up after changing a saved sign-in");
        }
        result
    }

    /// Fails if the account was removed or replaced since `account` was loaded. Call with
    /// `accounts_lock` held.
    fn check_unchanged(&self, account: &AccountConfig) -> AppResult<()> {
        let current = accounts::get_live_account(&*self.db.conn()?, account.id)?;
        if current.as_ref() == Some(account) {
            Ok(())
        } else {
            Err(AppError::NotFound("this account was changed or removed".to_string()))
        }
    }

    /// Reads a secret of exactly this account.
    async fn secret(
        self: &Arc<Self>,
        account: &AccountConfig,
        key: String,
    ) -> AppResult<Option<String>> {
        let (inner, account) = (self.clone(), account.clone());
        blocking(move || {
            let _guard = inner.accounts_lock.lock().unwrap();
            inner.check_unchanged(&account)?;
            inner.secrets.get(&key)
        })
        .await
    }

    fn google(&self) -> AppResult<&GoogleClient> {
        self.google.as_ref().ok_or_else(|| {
            AppError::Auth("this build of Acutis Mail can't sign in with Google".to_string())
        })
    }

    async fn auth(self: &Arc<Self>, account: &AccountConfig) -> AppResult<MailAuth> {
        let username = account.username.clone();
        if account.auth_type != OAUTH {
            let password = self
                .secret(account, password_key(&account.email))
                .await?
                .ok_or_else(|| {
                    AppError::Auth(
                        "no password is saved for this account. Enter it again".to_string(),
                    )
                })?;
            return Ok(MailAuth::Password { username, password });
        }
        let cached = self.access_tokens.lock().unwrap().get(&account.id).cloned();
        if let Some((access_token, expires)) = cached {
            if tokio::time::Instant::now() < expires {
                // The token outlives the account's removal.
                let (inner, account) = (self.clone(), account.clone());
                blocking(move || inner.check_unchanged(&account)).await?;
                return Ok(MailAuth::OAuth {
                    username,
                    access_token,
                });
            }
        }
        let client = self.google()?;
        let refresh_token = self
            .secret(account, oauth_key(&account.email))
            .await?
            .ok_or_else(|| AppError::Auth("sign in with Google again".to_string()))?;
        let access = oauth::refresh(client, &self.tls, &refresh_token).await?;
        let access_token = access.token.clone();
        // The account may have been removed or signed in again while Google answered.
        let (inner, account) = (self.clone(), account.clone());
        blocking(move || {
            let _guard = inner.accounts_lock.lock().unwrap();
            inner.check_unchanged(&account)?;
            let current = inner.secrets.get(&oauth_key(&account.email))?;
            if current.as_deref() == Some(refresh_token.as_str()) {
                inner.remember_token(account.id, access);
            }
            Ok(())
        })
        .await?;
        Ok(MailAuth::OAuth {
            username,
            access_token,
        })
    }

    /// Call with `accounts_lock` held.
    fn remember_token(&self, account_id: i64, access: oauth::AccessToken) {
        let expires =
            tokio::time::Instant::now() + access.expires_in.saturating_sub(TOKEN_MARGIN);
        self.access_tokens
            .lock()
            .unwrap()
            .insert(account_id, (access.token, expires));
    }

    fn forget_token(&self, account_id: i64) {
        self.access_tokens.lock().unwrap().remove(&account_id);
    }

    /// Forgets a token the server rejected, unless a newer one has replaced it.
    fn forget_rejected(&self, account_id: i64, auth: &MailAuth) {
        let mut tokens = self.access_tokens.lock().unwrap();
        if let (MailAuth::OAuth { access_token, .. }, Some((cached, _))) =
            (auth, tokens.get(&account_id))
        {
            if cached == access_token {
                tokens.remove(&account_id);
            }
        }
    }

    fn smtp(&self, account: &AccountConfig, auth: &MailAuth) -> AppResult<smtp::Transport> {
        let server = ServerConfig {
            host: account.smtp_host.clone(),
            port: account.smtp_port,
            security: Security::parse(&account.smtp_security)?,
        };
        smtp::transport(&server, &self.tls.extra_roots, auth)
    }

    /// Fails if the account's last sign-in was rejected: repeating it could lock the account.
    fn check_sign_in(&self, account_id: i64) -> AppResult<()> {
        let statuses = self.statuses.lock().unwrap();
        match statuses.get(&account_id) {
            Some(s) if s.state == SyncState::AuthError => Err(AppError::Auth(
                "signing in failed earlier. Check the account's settings".to_string(),
            )),
            _ => Ok(()),
        }
    }

    async fn connect(self: &Arc<Self>, account: &AccountConfig) -> AppResult<ImapConnection> {
        let server = imap_server(account)?;
        let auth = self.auth(account).await?;
        let result = ImapConnection::connect(&server, &self.tls.config, &auth).await;
        if account.auth_type != OAUTH || !matches!(result, Err(AppError::Auth(_))) {
            return result;
        }
        // The token may have been withdrawn early, so try once with a new one.
        self.forget_rejected(account.id, &auth);
        let auth = self.auth(account).await?;
        ImapConnection::connect(&server, &self.tls.config, &auth).await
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

    fn drafts_in_use(&self) -> Arc<Mutex<DraftUse>> {
        self.inner.in_use.clone()
    }

    fn mail_arrived(&self, message_ids: Vec<i64>) {
        (self.inner.events)(SyncEvent::MailArrived { message_ids });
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
    inner: &Arc<Inner>,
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
                    engine::push_local(&mut conn, &inner.db, account_id, BUDGET, &progress).await?;
                    // Finishing a folder can remove messages without reporting progress.
                    (inner.events)(SyncEvent::MailChanged { account_id });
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
    /// The folder changed between the sync and this wait.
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
    let watched = blocking(move || {
        Ok(sync_store::syncable_folders(&*db.conn()?, account_id)?
            .into_iter()
            .find(|f| f.is_primary))
    })
    .await?
    .ok_or_else(|| AppError::Protocol("the account has no inbox".to_string()))?;

    // IDLE only reports what happens after it starts, so check for mail that slipped in since.
    let mailbox = conn.select(&watched.path).await?;
    let changed = watched
        .remote_exists
        .is_some_and(|known| known != mailbox.exists)
        || mailbox.uid_next.is_some_and(|n| n != watched.last_uid + 1);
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
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;
    use crate::credentials::MemoryStore;

    #[test]
    fn backoff_grows_and_is_capped() {
        assert!(backoff(1) >= BACKOFF_MIN.mul_f64(0.75));
        assert!(backoff(1) <= BACKOFF_MIN.mul_f64(1.25));
        assert!(backoff(3) >= Duration::from_secs(15));
        for n in [10, 50, u32::MAX] {
            assert!(backoff(n) <= BACKOFF_MAX.mul_f64(1.25));
        }
    }

    /// A keychain that can be made to fail at deleting Google sign-ins.
    #[derive(Default)]
    struct LockableStore {
        store: MemoryStore,
        locked: AtomicBool,
    }

    impl SecretStore for LockableStore {
        fn set(&self, key: &str, secret: &str) -> AppResult<()> {
            self.store.set(key, secret)
        }
        fn get(&self, key: &str) -> AppResult<Option<String>> {
            self.store.get(key)
        }
        fn delete(&self, key: &str) -> AppResult<()> {
            if self.locked.load(Ordering::Relaxed) && key == oauth_key("me@example.com") {
                return Err(AppError::Keychain("locked".to_string()));
            }
            self.store.delete(key)
        }
    }

    #[tokio::test]
    async fn removal_can_be_retried_when_the_keychain_fails() {
        let dir = tempfile::TempDir::new().unwrap();
        let db = Database::open(&dir.path().join("t.db")).unwrap();
        let secrets = Arc::new(LockableStore::default());
        let manager = SyncManager::new(
            db.clone(),
            SearchEngine::open(&dir.path().join("index")).unwrap(),
            secrets.clone(),
            net::TlsSettings::new(Vec::new()).unwrap(),
            None,
            Arc::new(|_| {}),
        );
        let account = AccountConfig {
            id: 0,
            email: "me@example.com".to_string(),
            display_name: "Me".to_string(),
            provider: "imap".to_string(),
            username: "me".to_string(),
            imap_host: "127.0.0.1".to_string(),
            imap_port: 1,
            imap_security: "tls".to_string(),
            smtp_host: "127.0.0.1".to_string(),
            smtp_port: 1,
            smtp_security: "tls".to_string(),
            auth_type: "password".to_string(),
        };
        let id = manager
            .add_account(account, "secret".to_string())
            .await
            .unwrap();
        let exists = || {
            accounts::get_live_account(&db.conn().unwrap(), id)
                .unwrap()
                .is_some()
        };

        secrets.locked.store(true, Ordering::Relaxed);
        assert!(manager.remove_account(id).await.is_err());
        // The account still works.
        assert!(exists());
        let password = secrets.get(&password_key("me@example.com")).unwrap();
        assert_eq!(password.unwrap(), "secret");
        secrets.locked.store(false, Ordering::Relaxed);

        // Nor does a failing database cost the account its password.
        let trigger = "CREATE TRIGGER fail BEFORE DELETE ON accounts
                       BEGIN SELECT RAISE(ABORT, 'disk full'); END";
        db.conn().unwrap().execute_batch(trigger).unwrap();
        assert!(manager.remove_account(id).await.is_err());
        assert!(exists());
        let password = secrets.get(&password_key("me@example.com")).unwrap();
        assert_eq!(password.unwrap(), "secret");
        db.conn().unwrap().execute_batch("DROP TRIGGER fail").unwrap();

        manager.remove_account(id).await.unwrap();
        assert!(!exists());
        assert_eq!(secrets.get(&password_key("me@example.com")).unwrap(), None);
    }
}
