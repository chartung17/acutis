//! Integration tests against a real Dovecot server. They need the `dovecot` binary and are
//! skipped without it, unless `ACUTIS_REQUIRE_DOVECOT=1` (set in CI on Linux).

use std::io::Write;
use std::net::TcpListener;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rustls::pki_types::pem::PemObject;
use rustls::pki_types::CertificateDer;
use tempfile::TempDir;

use super::engine::{self, Progress};
use super::imap::{MailAuth, ImapConnection};
use super::net::{tls_config, Security, ServerConfig, TlsSettings};
use super::*;
use crate::credentials::MemoryStore;
use crate::db::sync_store::tests::account;
use crate::db::draft_files::DraftFile;
use crate::models::DraftInput;
use crate::search::indexer::{drain_all_pending, purge_deleted};

const USER: &str = "tester@example.com";
const PASSWORD: &str = "p\"a\\ss wörd";

pub struct Dovecot {
    dir: TempDir,
    process: Child,
    pub tls_port: u16,
    pub starttls_port: u16,
    pub tls: TlsSettings,
}

impl Drop for Dovecot {
    fn drop(&mut self) {
        let _ = Command::new("kill")
            .arg(self.process.id().to_string())
            .status();
        let _ = self.process.wait();
    }
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn output(cmd: &str, args: &[&str]) -> String {
    let out = Command::new(cmd).args(args).output().unwrap();
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

fn run_openssl(dir: &Path, args: &[&str]) {
    let out = Command::new("openssl")
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
}

/// Writes a private CA (`ca.pem`) and a certificate for `localhost` (`tls.pem`, `tls.key`).
pub fn make_certificate(base: &Path) {
    // A private CA proves that certificates really are verified.
    run_openssl(base, &["req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256",
        "-nodes", "-keyout", "ca.key", "-out", "ca.pem", "-days", "2", "-subj", "/CN=Test CA"]);
    run_openssl(base, &["req", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256", "-nodes",
        "-keyout", "tls.key", "-out", "tls.csr", "-subj", "/CN=localhost"]);
    std::fs::write(base.join("san"), "subjectAltName=DNS:localhost\n").unwrap();
    run_openssl(base, &["x509", "-req", "-in", "tls.csr", "-CA", "ca.pem", "-CAkey", "ca.key",
        "-CAcreateserial", "-out", "tls.pem", "-days", "2", "-extfile", "san"]);
}

impl Dovecot {
    /// Returns `None` if Dovecot isn't installed.
    pub fn start(extra_config: &str) -> Option<Self> {
        if Command::new("dovecot").arg("--version").output().is_err() {
            assert!(
                !std::env::var("ACUTIS_REQUIRE_DOVECOT").is_ok_and(|v| v == "1"),
                "dovecot is required but not installed"
            );
            eprintln!("skipped: dovecot is not installed");
            return None;
        }

        let dir = TempDir::new().unwrap();
        let base = dir.path();
        for d in ["run", "mail"] {
            std::fs::create_dir(base.join(d)).unwrap();
        }
        make_certificate(base);
        let (user, group) = (output("id", &["-un"]), output("id", &["-gn"]));
        let (mut uid, mut gid) = (output("id", &["-u"]), output("id", &["-g"]));
        // Dovecot refuses to handle logins or mail as root, so use its own users in root
        // containers.
        let is_root = uid == "0";
        let (internal_user, internal_group, login_user) = if is_root {
            ("dovecot", "dovecot", "dovenull")
        } else {
            (user.as_str(), group.as_str(), user.as_str())
        };
        if is_root {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(base, std::fs::Permissions::from_mode(0o755)).unwrap();
            uid = output("id", &["-u", "dovecot"]);
            gid = output("id", &["-g", "dovecot"]);
            let owner = format!("{uid}:{gid}");
            let mail = base.join("mail");
            assert!(Command::new("chown").arg(owner).arg(mail).status().unwrap().success());
        }
        let (tls_port, starttls_port) = (free_port(), free_port());
        std::fs::write(
            base.join("users"),
            format!("{USER}:{{PLAIN}}{PASSWORD}:{uid}:{gid}::{}::\n", base.join("mail").display()),
        )
        .unwrap();
        let base_str = base.display();
        // Dovecot 2.4 renamed many settings and requires stating the config version first.
        let is_2_3 = output("dovecot", &["--version"]).starts_with("2.3");
        let (version, settings) = if is_2_3 {
            (
                "",
                format!(
                    r#"
protocols = imap
ssl_cert = <{base_str}/tls.pem
ssl_key = <{base_str}/tls.key
mail_location = mdbox:~/mdbox
passdb {{
  driver = passwd-file
  args = {base_str}/users
}}
userdb {{
  driver = passwd-file
  args = {base_str}/users
}}
"#
                ),
            )
        } else {
            (
                "dovecot_config_version = 2.4.0\ndovecot_storage_version = 2.4.0\n",
                format!(
                    r#"
protocols {{
  imap = yes
}}
ssl_server_cert_file = {base_str}/tls.pem
ssl_server_key_file = {base_str}/tls.key
mail_driver = mdbox
mail_path = ~/mdbox
passdb passwd-file {{
  passwd_file_path = {base_str}/users
}}
userdb passwd-file {{
  passwd_file_path = {base_str}/users
}}
"#
                ),
            )
        };
        std::fs::write(
            base.join("dovecot.conf"),
            format!(
                r#"{version}
base_dir = {base_str}/run
log_path = {base_str}/dovecot.log
listen = 127.0.0.1
default_internal_user = {internal_user}
default_internal_group = {internal_group}
default_login_user = {login_user}
first_valid_uid = 1
first_valid_gid = 1
ssl = required
mailbox_idle_check_interval = 1s
{settings}
service imap-login {{
  chroot =
  inet_listener imap {{
    port = {starttls_port}
  }}
  inet_listener imaps {{
    port = {tls_port}
    ssl = yes
  }}
}}
service anvil {{
  chroot =
}}
service stats {{
  chroot =
}}
namespace inbox {{
  inbox = yes
  separator = /
  mailbox Trash {{
    auto = create
    special_use = \Trash
  }}
  mailbox "Sent Items" {{
    auto = create
    special_use = \Sent
  }}
}}
{extra_config}
"#
            ),
        )
        .unwrap();
        let log = std::fs::File::create(base.join("stderr.log")).unwrap();
        let process = Command::new("dovecot")
            .arg("-F")
            .arg("-c")
            .arg(base.join("dovecot.conf"))
            .stdout(Stdio::null())
            .stderr(log)
            .spawn()
            .unwrap();

        let ca = CertificateDer::from_pem_file(base.join("ca.pem")).unwrap();
        let server = Self {
            tls: TlsSettings::new(vec![ca]).unwrap(),
            dir,
            process,
            tls_port,
            starttls_port,
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        while std::net::TcpStream::connect(("127.0.0.1", tls_port)).is_err() {
            assert!(Instant::now() < deadline, "dovecot did not start: {}", server.logs());
            std::thread::sleep(Duration::from_millis(50));
        }
        Some(server)
    }

    pub fn logs(&self) -> String {
        ["stderr.log", "dovecot.log"]
            .iter()
            .map(|f| std::fs::read_to_string(self.dir.path().join(f)).unwrap_or_default())
            .collect()
    }

    pub fn server(&self, security: Security) -> ServerConfig {
        ServerConfig {
            host: "localhost".to_string(),
            port: match security {
                Security::Tls => self.tls_port,
                Security::StartTls => self.starttls_port,
            },
            security,
        }
    }

    fn doveadm(&self, args: &[&str], stdin: &[u8]) -> String {
        let mut child = Command::new("doveadm")
            .arg("-c")
            .arg(self.dir.path().join("dovecot.conf"))
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(stdin).unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "doveadm {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    /// Delivers a message as another mail client or the server itself would.
    pub fn deliver(&self, folder: &str, raw: &str) {
        self.doveadm(&["save", "-u", USER, "-m", folder], raw.as_bytes());
    }

    /// Runs `doveadm <command> -u USER <rest>`.
    pub fn admin(&self, command: &[&str], rest: &[&str]) -> String {
        let args = [command, &["-u", USER], rest].concat();
        self.doveadm(&args, b"")
    }

    pub async fn connect(&self) -> ImapConnection {
        ImapConnection::connect(&self.server(Security::Tls), &self.tls.config, &auth(PASSWORD))
            .await
            .unwrap_or_else(|e| panic!("{e}\n{}", self.logs()))
    }
}

fn auth(password: &str) -> MailAuth {
    MailAuth::Password {
        username: USER.to_string(),
        password: password.to_string(),
    }
}

pub fn mail(id: &str, subject: &str, extra_headers: &str, body: &str) -> String {
    format!(
        "From: Sam <sam@example.com>\r\nTo: {USER}\r\nSubject: {subject}\r\n\
         Date: Tue, 03 Mar 2026 10:00:00 +0000\r\nMessage-ID: <{id}@example.com>\r\n\
         {extra_headers}\r\n{body}\r\n"
    )
}

pub struct Env {
    pub _dir: TempDir,
    pub db: Database,
    pub search: SearchEngine,
    pub account_id: i64,
}

pub fn env(server: &Dovecot) -> Env {
    let dir = TempDir::new().unwrap();
    let db = Database::open(&dir.path().join("t.db")).unwrap();
    let search = SearchEngine::open(&dir.path().join("index")).unwrap();
    let mut config = account(USER);
    config.imap_port = server.tls_port;
    let account_id = accounts::insert_account(&db.conn().unwrap(), &config).unwrap();
    Env {
        _dir: dir,
        db,
        search,
        account_id,
    }
}

impl Env {
    pub fn text(&self, sql: &str) -> String {
        self.db
            .conn()
            .unwrap()
            .query_row(sql, [], |r| r.get::<_, Option<String>>(0))
            .unwrap()
            .unwrap_or_default()
    }

    /// Subjects in a folder, newest server message last.
    pub fn subjects(&self, folder: &str) -> String {
        self.text(&format!(
            "SELECT group_concat(subject, ',') FROM (
                SELECT m.subject FROM messages m JOIN folders f ON f.id = m.folder_id
                WHERE f.name = '{folder}' AND m.is_deleted = 0 ORDER BY m.imap_uid)"
        ))
    }
}

struct Quiet;
impl Progress for Quiet {
    fn mail_changed(&self, _remaining: usize) {}
}

pub async fn sync(conn: &mut ImapConnection, env: &Env) {
    sync_with_budget(conn, env, 3).await;
}

pub async fn sync_with_budget(conn: &mut ImapConnection, env: &Env, budget: usize) {
    engine::sync_folder_list(conn, &env.db, env.account_id)
        .await
        .unwrap();
    while engine::sync_round(conn, &env.db, env.account_id, budget, &Quiet)
        .await
        .unwrap()
    {}
}

#[tokio::test]
async fn connects_only_with_verified_encryption_and_the_right_password() {
    let Some(server) = Dovecot::start("") else { return };

    for security in [Security::Tls, Security::StartTls] {
        ImapConnection::connect(&server.server(security), &server.tls.config, &auth(PASSWORD))
            .await
            .unwrap_or_else(|e| panic!("{security:?}: {e}\n{}", server.logs()))
            .logout()
            .await;
    }

    let wrong = ImapConnection::connect(&server.server(Security::Tls), &server.tls.config, &auth("nope"))
        .await
        .err()
        .unwrap();
    assert!(matches!(wrong, AppError::Auth(_)), "{wrong}");

    // Without the test CA the certificate is untrusted.
    if let Ok(system_only) = tls_config(&[]) {
        for security in [Security::Tls, Security::StartTls] {
            let err =
                ImapConnection::connect(&server.server(security), &system_only, &auth(PASSWORD))
                    .await
                    .err()
                    .unwrap();
            assert!(matches!(err, AppError::Network(_)), "{err}");
        }
    }

    // A valid certificate for a different host is refused as well.
    let mut other_host = server.server(Security::Tls);
    other_host.host = "127.0.0.1".to_string();
    let err = ImapConnection::connect(&other_host, &server.tls.config, &auth(PASSWORD))
        .await
        .err()
        .unwrap();
    assert!(matches!(err, AppError::Network(_)), "{err}");
}

#[tokio::test]
async fn mirrors_folders_messages_flags_and_deletions() {
    let Some(server) = Dovecot::start("") else { return };
    let env = env(&server);
    server.admin(&["mailbox", "create"], &["Projekte & Entwürfe"]);
    for n in 1..=8 {
        server.deliver("INBOX", &mail(&format!("m{n}"), &format!("s{n}"), "", "hello"));
    }
    server.deliver(
        "Sent Items",
        &mail("re", "Re: s1", "In-Reply-To: <m1@example.com>\r\n", "reply"),
    );

    let mut conn = server.connect().await;
    assert!(conn.caps.idle && conn.caps.condstore);
    sync(&mut conn, &env).await;

    // Backlog larger than the per-round budget still arrives completely.
    assert_eq!(env.subjects("Inbox"), "s1,s2,s3,s4,s5,s6,s7,s8");
    assert_eq!(env.subjects("Sent Items"), "Re: s1");
    assert_eq!(
        env.text("SELECT group_concat(name || ':' || role, ',') FROM (SELECT * FROM folders ORDER BY role, name)"),
        "Archive:archive,Projekte & Entwürfe:custom,Drafts:drafts,Inbox:inbox,Sent Items:sent,Trash:trash"
    );
    // A reply in another folder joins the original's thread.
    assert_eq!(
        env.text("SELECT CAST(COUNT(DISTINCT thread_id) AS TEXT) FROM messages WHERE subject IN ('s1', 'Re: s1')"),
        "1"
    );

    // Changes made by another client.
    server.admin(&["flags", "add"], &["\\Seen \\Flagged", "mailbox", "INBOX", "subject", "s2"]);
    server.admin(&["expunge"], &["mailbox", "INBOX", "subject", "s3"]);
    server.admin(&["flags", "add"], &["\\Deleted", "mailbox", "INBOX", "subject", "s4"]);
    server.admin(&["move"], &["Trash", "mailbox", "INBOX", "subject", "s5"]);
    server.admin(&["mailbox", "delete"], &["Projekte & Entwürfe"]);
    server.deliver("INBOX", &mail("m9", "s9", "", "new"));
    sync(&mut conn, &env).await;

    assert_eq!(env.subjects("Inbox"), "s1,s2,s6,s7,s8,s9");
    assert_eq!(env.subjects("Trash"), "s5");
    assert_eq!(
        env.text("SELECT group_concat(subject) FROM messages WHERE is_read = 1 AND is_starred = 1"),
        "s2"
    );
    assert_eq!(env.text("SELECT name FROM folders WHERE role = 'custom' UNION ALL SELECT '' LIMIT 1"), "");

    // Unread again, with nothing else changed.
    server.admin(&["flags", "remove"], &["\\Seen", "mailbox", "INBOX", "subject", "s2"]);
    sync(&mut conn, &env).await;
    assert_eq!(env.text("SELECT CAST(is_read AS TEXT) FROM messages WHERE subject = 's2'"), "0");
}

#[tokio::test]
async fn starts_over_when_the_server_renumbers_a_folder() {
    let Some(server) = Dovecot::start("") else { return };
    let env = env(&server);
    server.admin(&["mailbox", "create"], &["Work"]);
    server.deliver("Work", &mail("a", "old", "", "x"));
    let mut conn = server.connect().await;
    sync(&mut conn, &env).await;
    assert_eq!(env.subjects("Work"), "old");

    server.admin(&["mailbox", "delete"], &["Work"]);
    // UIDVALIDITY is a timestamp in seconds.
    std::thread::sleep(Duration::from_millis(1100));
    server.admin(&["mailbox", "create"], &["Work"]);
    server.deliver("Work", &mail("b", "new", "", "x"));
    sync(&mut conn, &env).await;
    assert_eq!(env.subjects("Work"), "new");
}

/// Collects announced messages.
#[derive(Default)]
struct Arrivals(Mutex<Vec<i64>>);

impl Progress for Arrivals {
    fn mail_changed(&self, _remaining: usize) {}
    fn mail_arrived(&self, message_ids: Vec<i64>) {
        self.0.lock().unwrap().extend(message_ids);
    }
}

/// Syncs, and returns the sorted subjects of the messages a notification would mention.
pub async fn announced(conn: &mut ImapConnection, env: &Env) -> String {
    let arrivals = Arrivals::default();
    engine::sync_folder_list(conn, &env.db, env.account_id).await.unwrap();
    while engine::sync_round(conn, &env.db, env.account_id, 3, &arrivals).await.unwrap() {}
    let ids = arrivals.0.into_inner().unwrap();
    let mail = sync_store::unread_in_inbox(&env.db.conn().unwrap(), &ids).unwrap();
    let mut subjects: Vec<String> = mail.into_iter().map(|m| m.subject).collect();
    subjects.sort();
    subjects.join(",")
}

#[tokio::test]
async fn only_new_unread_inbox_mail_is_announced() {
    let Some(server) = Dovecot::start("") else { return };
    let env = env(&server);
    server.admin(&["mailbox", "create"], &["Work"]);
    let mut conn = server.connect().await;
    for n in 0..5 {
        server.deliver("INBOX", &mail(&format!("o{n}"), "old", "", "x"));
    }
    // The first download isn't news, even though it takes several rounds.
    assert_eq!(announced(&mut conn, &env).await, "");

    server.deliver("INBOX", &mail("n1", "new", "", "x"));
    server.deliver("INBOX", &mail("n2", "newer", "", "x"));
    server.deliver("Work", &mail("w", "filed", "", "x"));
    assert_eq!(announced(&mut conn, &env).await, "new,newer");
    assert_eq!(announced(&mut conn, &env).await, "");

    // Read elsewhere before this computer saw it.
    server.deliver("INBOX", &mail("r", "read", "", "x"));
    server.admin(&["flags", "add"], &["\\Seen", "mailbox", "INBOX", "subject", "read"]);
    assert_eq!(announced(&mut conn, &env).await, "");

    // The server renumbered the inbox, so everything is downloaded again.
    env.mutate(|c| c.execute("UPDATE folders SET uid_validity = 1", []).map_err(Into::into));
    assert_eq!(announced(&mut conn, &env).await, "");
    assert!(env.subjects("Inbox").contains("newer"));
}

#[tokio::test]
async fn the_first_message_in_an_empty_inbox_is_announced() {
    let Some(server) = Dovecot::start("") else { return };
    let env = env(&server);
    let mut conn = server.connect().await;
    assert_eq!(announced(&mut conn, &env).await, "");
    server.deliver("INBOX", &mail("a", "hello", "", "x"));
    assert_eq!(announced(&mut conn, &env).await, "hello");
}

struct Harness {
    manager: SyncManager,
    changes: Arc<Mutex<usize>>,
}

fn manager(server: &Dovecot, env: &Env) -> Harness {
    let changes = Arc::new(Mutex::new(0));
    let counter = changes.clone();
    let manager = SyncManager::new(
        env.db.clone(),
        env.search.clone(),
        Arc::new(MemoryStore::default()),
        server.tls.clone(),
        None,
        Arc::new(move |e| {
            if matches!(e, SyncEvent::MailChanged { .. }) {
                *counter.lock().unwrap() += 1;
            }
        }),
    );
    Harness { manager, changes }
}

/// Polls until `check` passes.
pub async fn eventually(what: &str, limit: Duration, mut check: impl FnMut() -> bool) {
    let deadline = Instant::now() + limit;
    while !check() {
        assert!(Instant::now() < deadline, "timed out waiting for: {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn background_sync_pushes_new_mail_and_recovers_from_disconnects() {
    let Some(server) = Dovecot::start("") else { return };
    let env = env(&server);
    server.deliver("INBOX", &mail("m1", "first", "", "searchable zebra"));
    let h = manager(&server, &env);
    let state = || h.manager.statuses().first().map(|s| s.state);
    let limit = Duration::from_secs(15);

    // No saved password: ask the user instead of retrying.
    h.manager.start(env.account_id);
    eventually("auth error", limit, || state() == Some(SyncState::AuthError)).await;

    h.manager
        .set_password(USER, PASSWORD.to_string())
        .await
        .unwrap();
    h.manager.start(env.account_id);
    eventually("first sync", limit, || {
        state() == Some(SyncState::Idle) && env.subjects("Inbox") == "first"
    })
    .await;
    assert!(*h.changes.lock().unwrap() > 0);

    // IDLE delivers new mail long before the next periodic check.
    tokio::time::sleep(Duration::from_millis(300)).await;
    server.deliver("INBOX", &mail("m2", "second", "", "x"));
    eventually("pushed mail", limit, || env.subjects("Inbox") == "first,second").await;
    eventually("idle again", limit, || state() == Some(SyncState::Idle)).await;

    // A dropped connection is noticed and re-established without help.
    tokio::time::sleep(Duration::from_millis(300)).await;
    server.doveadm(&["kick", USER], b"");
    eventually("offline", limit, || state() == Some(SyncState::Offline)).await;
    server.deliver("INBOX", &mail("m3", "third", "", "x"));
    eventually("reconnected", limit, || {
        env.subjects("Inbox") == "first,second,third"
    })
    .await;

    // A rejected password isn't tried again behind the user's back.
    h.manager
        .set_password(USER, "outdated".to_string())
        .await
        .unwrap();
    let id: i64 = env
        .text("SELECT CAST(id AS TEXT) FROM messages WHERE subject = 'first'")
        .parse()
        .unwrap();
    let error = h.manager.fetch_raw(id).await.unwrap_err();
    assert!(matches!(error, AppError::Auth(_)), "{error}");
    assert_eq!(state(), Some(SyncState::AuthError));
    let current = accounts::get_live_account(&env.db.conn().unwrap(), env.account_id);
    let current = current.unwrap().unwrap();
    let mut replaced = current.clone();
    replaced.imap_host = "elsewhere.example.com".to_string();
    let error = h.manager.replace_password(replaced, PASSWORD.to_string()).await;
    assert!(matches!(error, Err(AppError::NotFound(_))));
    let error = h.manager.fetch_raw(id).await.unwrap_err().to_string();
    assert!(error.contains("account's settings"), "{error}");
    h.manager
        .replace_password(current, PASSWORD.to_string())
        .await
        .unwrap();
    eventually("signed in again", limit, || state() == Some(SyncState::Idle)).await;

    // Removing the account removes its mail from SQLite and from the search index.
    drain_all_pending(&env.db, &env.search).unwrap();
    assert_eq!(env.search.reader.searcher().num_docs(), 3);
    h.manager.remove_account(env.account_id).await.unwrap();
    assert_eq!(env.text("SELECT CAST(COUNT(*) AS TEXT) FROM messages"), "0");
    purge_deleted(&env.db, &env.search).unwrap();
    assert_eq!(env.search.reader.searcher().num_docs(), 0);
    assert!(h.manager.statuses().is_empty());
}

#[tokio::test]
async fn large_messages_are_completed_on_demand() {
    let Some(server) = Dovecot::start("") else { return };
    let env = env(&server);
    let filler = format!("{}\r\n", "QUJD".repeat(19)).repeat(12_000);
    let raw = format!(
        "From: sam@example.com\r\nSubject: big\r\nMessage-ID: <big@example.com>\r\nMIME-Version: 1.0\r\n\
         Content-Type: multipart/mixed; boundary=b\r\n\r\n\
         --b\r\nContent-Type: text/plain\r\n\r\nsee attached\r\n\
         --b\r\nContent-Type: application/pdf\r\nContent-Transfer-Encoding: base64\r\n\
         Content-Disposition: attachment; filename=one.pdf\r\n\r\n{filler}\
         --b\r\nContent-Type: application/pdf\r\nContent-Transfer-Encoding: base64\r\n\
         Content-Disposition: attachment; filename=two.pdf\r\n\r\naGVsbG8=\r\n--b--\r\n"
    );
    server.deliver("INBOX", &raw);
    let mut conn = server.connect().await;
    sync(&mut conn, &env).await;
    assert_eq!(
        env.text("SELECT snippet || ':' || is_partial || ':' || has_attachments FROM messages"),
        "see attached:1:1"
    );

    let h = manager(&server, &env);
    h.manager
        .set_password(USER, PASSWORD.to_string())
        .await
        .unwrap();
    let id: i64 = env.text("SELECT CAST(id AS TEXT) FROM messages").parse().unwrap();
    h.manager.complete_message(id).await.unwrap();
    assert_eq!(
        env.text("SELECT group_concat(filename || ':' || size_bytes, ',') FROM attachments"),
        format!("one.pdf:{},two.pdf:5", 57 * 12_000)
    );
    assert_eq!(env.text("SELECT CAST(is_partial AS TEXT) FROM messages"), "0");

    let raw = h.manager.fetch_raw(id).await.unwrap();
    assert_eq!(mime::attachment_bytes(&raw, 1).unwrap(), b"hello");
}

impl Dovecot {
    /// Subjects and flags of a folder as the server sees them.
    fn on_server(&self, folder: &str) -> String {
        let out = self.admin(
            &["-f", "tab", "fetch"],
            &["hdr.subject flags", "mailbox", folder],
        );
        let mut lines: Vec<String> = out
            .lines()
            .skip(1)
            .map(|l| l.replace('\t', " ").replace("\\Recent", "").trim().to_string())
            .collect();
        lines.sort();
        lines.join(",")
    }
}

impl Env {
    pub fn id(&self, subject: &str) -> i64 {
        self.text(&format!(
            "SELECT CAST(id AS TEXT) FROM messages WHERE subject = '{subject}'"
        ))
        .parse()
        .unwrap()
    }

    pub fn mutate(&self, f: impl FnOnce(&mut rusqlite::Connection) -> AppResult<usize>) {
        assert!(f(&mut self.db.conn().unwrap()).unwrap() > 0);
    }

    pub fn pending(&self) -> String {
        self.text("SELECT CAST(COUNT(*) AS TEXT) FROM pending_changes")
    }
}

#[tokio::test]
async fn local_changes_reach_the_server() {
    // Once with MOVE and once without, as on older servers.
    let no_move = "imap_capability = IMAP4rev1 SASL-IR LITERAL+ UIDPLUS CONDSTORE IDLE LIST-EXTENDED SPECIAL-USE";
    for config in ["", no_move] {
        let Some(server) = Dovecot::start(config) else { return };
        let env = env(&server);
        for n in 1..=6 {
            server.deliver("INBOX", &mail(&format!("m{n}"), &format!("s{n}"), "", "x"));
        }
        let mut conn = server.connect().await;
        assert_eq!(conn.caps.uid_move, config.is_empty());
        sync(&mut conn, &env).await;
        let ids: Vec<i64> = (1..=6).map(|n| env.id(&format!("s{n}"))).collect();

        env.mutate(|c| queries::set_messages_read(c, &[ids[0], ids[1]], true));
        env.mutate(|c| queries::set_messages_starred(c, &[ids[1]], true));
        env.mutate(|c| queries::archive_messages(c, &[ids[1], ids[2]]));
        env.mutate(|c| queries::delete_messages(c, &[ids[3], ids[4]], false));
        env.mutate(|c| queries::delete_messages(c, &[ids[4]], true));
        // Another client's change to a different flag must survive.
        server.admin(&["flags", "add"], &["\\Flagged", "mailbox", "INBOX", "subject", "s1"]);
        sync(&mut conn, &env).await;

        assert_eq!(server.on_server("INBOX"), "s1 \\Flagged \\Seen,s6");
        assert_eq!(server.on_server("Archive"), "s2 \\Flagged \\Seen,s3");
        assert_eq!(server.on_server("Trash"), "s4");
        assert_eq!(env.pending(), "0");
        // Messages keep their identity across moves, and the deleted one is gone.
        for (n, folder) in [(1, "Inbox"), (2, "Archive"), (3, "Archive"), (4, "Trash")] {
            assert_eq!(env.id(&format!("s{n}")), ids[n - 1]);
            assert!(env.subjects(folder).contains(&format!("s{n}")), "s{n}");
        }
        assert_eq!(env.text("SELECT CAST(COUNT(*) AS TEXT) FROM messages"), "5");

        // Moved messages can be changed again, and nothing bounces back.
        env.mutate(|c| queries::set_messages_read(c, &[ids[1]], false));
        env.mutate(|c| queries::delete_messages(c, &[ids[2]], false));
        sync(&mut conn, &env).await;
        sync(&mut conn, &env).await;
        assert_eq!(server.on_server("Archive"), "s2 \\Flagged");
        assert_eq!(server.on_server("Trash"), "s3,s4");
        assert_eq!(env.subjects("Archive"), "s2");
        assert_eq!(env.id("s3"), ids[2]);
    }
}

#[tokio::test]
async fn moves_work_when_the_server_does_not_report_new_uids() {
    let Some(server) = Dovecot::start("") else { return };
    let env = env(&server);
    server.deliver("INBOX", &mail("a", "with id", "", "x"));
    server.deliver("INBOX", "From: a@example.com\r\nSubject: no id\r\n\r\nx\r\n");
    let mut conn = server.connect().await;
    sync(&mut conn, &env).await;
    let id = env.id("with id");
    env.mutate(|c| queries::archive_messages(c, &[id, env.id("no id")]));

    // What remains after a move whose confirmation never arrived.
    server.admin(&["mailbox", "create"], &["Archive"]);
    server.admin(&["move"], &["Archive", "mailbox", "INBOX", "ALL"]);
    env.db
        .conn()
        .unwrap()
        .execute_batch(
            "UPDATE messages SET remote_folder_id = folder_id, imap_uid = NULL;
             DELETE FROM pending_changes;",
        )
        .unwrap();
    sync(&mut conn, &env).await;
    assert_eq!(env.id("with id"), id);
    assert_eq!(env.text("SELECT CAST(COUNT(*) AS TEXT) FROM messages WHERE imap_uid IS NOT NULL"), "2");
    assert_eq!(env.text("SELECT CAST(COUNT(*) AS TEXT) FROM messages"), "2");
}

#[tokio::test]
async fn refused_changes_are_undone_after_a_few_tries() {
    let Some(server) = Dovecot::start("") else { return };
    let env = env(&server);
    server.deliver("INBOX", &mail("a", "stuck", "", "x"));
    let mut conn = server.connect().await;
    sync(&mut conn, &env).await;
    let id = env.id("stuck");
    // Dovecot refuses to create or use a folder with an empty name segment.
    env.mutate(|c| {
        Ok(c.execute(
            "UPDATE folders SET imap_path = 'no//such', exists_remote = 0 WHERE role = 'trash'",
            [],
        )?)
    });
    env.mutate(|c| queries::delete_messages(c, &[id], false));

    // One attempt per sync round. (No folder listing, which would undo the edit above.)
    for round in 1..crate::db::pending::MAX_ATTEMPTS {
        engine::sync_round(&mut conn, &env.db, env.account_id, 10, &Quiet)
            .await
            .unwrap();
        assert_eq!(env.text("SELECT CAST(attempts AS TEXT) FROM pending_changes"), round.to_string());
        assert_eq!(env.subjects("Trash"), "stuck");
    }
    engine::sync_round(&mut conn, &env.db, env.account_id, 10, &Quiet)
        .await
        .unwrap();
    assert_eq!(env.pending(), "0");
    assert_eq!(env.subjects("Inbox"), "stuck");
    assert_eq!(server.on_server("INBOX"), "stuck");
}

pub fn tls_acceptor(dir: &Path) -> tokio_rustls::TlsAcceptor {
    use rustls::pki_types::PrivateKeyDer;
    let cert = CertificateDer::from_pem_file(dir.join("tls.pem")).unwrap();
    let key = PrivateKeyDer::from_pem_file(dir.join("tls.key")).unwrap();
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(vec![cert], key)
    .unwrap();
    tokio_rustls::TlsAcceptor::from(Arc::new(config))
}

/// A minimal SMTP server that records what it receives.
pub struct FakeSmtp {
    pub port: u16,
    pub received: Arc<Mutex<Vec<String>>>,
}

impl FakeSmtp {
    pub async fn start(certificates: &Path, implicit_tls: bool) -> Self {
        let acceptor = tls_acceptor(certificates);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let received = Arc::new(Mutex::new(Vec::new()));
        let log = received.clone();
        tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                let (acceptor, log) = (acceptor.clone(), log.clone());
                tokio::spawn(async move {
                    if implicit_tls {
                        if let Ok(tls) = acceptor.accept(tcp).await {
                            Self::talk(tls, true, true, &log).await;
                        }
                    } else if let Some(tcp) = Self::talk(tcp, true, false, &log).await {
                        if let Ok(tls) = acceptor.accept(tcp).await {
                            Self::talk(tls, false, true, &log).await;
                        }
                    }
                });
            }
        });
        Self { port, received }
    }

    /// Returns the stream when the client asks for STARTTLS.
    async fn talk<S>(stream: S, greet: bool, secure: bool, log: &Mutex<Vec<String>>) -> Option<S>
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    {
        use base64::Engine;
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let mut stream = BufReader::new(stream);
        if greet {
            stream.write_all(b"220 test\r\n").await.ok()?;
        }
        let mut in_data = false;
        let mut message = String::new();
        loop {
            stream.flush().await.ok()?;
            let mut line = String::new();
            if stream.read_line(&mut line).await.ok()? == 0 {
                return None;
            }
            if in_data {
                if line == ".\r\n" {
                    in_data = false;
                    let lost = message.contains("lost@");
                    log.lock().unwrap().push(std::mem::take(&mut message));
                    if lost {
                        return None;
                    }
                    stream.write_all(b"250 ok\r\n").await.ok()?;
                } else {
                    message.push_str(&line);
                }
                continue;
            }
            let command = line.trim_end();
            let reply = if command.starts_with("EHLO") {
                if secure {
                    "250-test\r\n250 AUTH PLAIN XOAUTH2".to_string()
                } else {
                    "250-test\r\n250 STARTTLS".to_string()
                }
            } else if command == "STARTTLS" {
                stream.write_all(b"220 go\r\n").await.ok()?;
                stream.flush().await.ok()?;
                return Some(stream.into_inner());
            } else if let Some(credentials) = command.strip_prefix("AUTH PLAIN ") {
                assert!(secure, "credentials sent without encryption");
                let expected = base64::engine::general_purpose::STANDARD
                    .encode(format!("\0{USER}\0{PASSWORD}"));
                if credentials == expected { "235 ok" } else { "535 no" }.to_string()
            } else if let Some(credentials) = command.strip_prefix("AUTH XOAUTH2 ") {
                assert!(secure, "credentials sent without encryption");
                let decoded = base64::engine::general_purpose::STANDARD.decode(credentials);
                if decoded.unwrap().ends_with(b"\x01auth=Bearer access-1\x01\x01") {
                    "235 ok".to_string()
                } else {
                    // Like Gmail, which explains the refusal in a challenge.
                    "334 eyJzdGF0dXMiOiI0MDAifQ==".to_string()
                }
            } else if command.starts_with("RCPT") && command.contains("refused@") {
                "550 no such user".to_string()
            } else if command == "DATA" {
                in_data = true;
                "354 go".to_string()
            } else if command == "QUIT" {
                let _ = stream.write_all(b"221 bye\r\n").await;
                let _ = stream.flush().await;
                return None;
            } else {
                message.push_str(command);
                message.push('\n');
                if command.starts_with("MAIL") {
                    message = format!("{command}\n");
                }
                "250 ok".to_string()
            };
            stream
                .write_all(format!("{reply}\r\n").as_bytes())
                .await
                .ok()?;
        }
    }
}

impl Env {
    pub fn use_smtp(&self, port: u16, security: &str) {
        self.db
            .conn()
            .unwrap()
            .execute(
                "UPDATE accounts SET smtp_host = 'localhost', smtp_port = ?1, smtp_security = ?2,
                        display_name = 'Tess'",
                rusqlite::params![port, security],
            )
            .unwrap();
    }

    pub fn draft(&self, to: &str, subject: &str, reply_to: Option<i64>) -> i64 {
        queries::save_draft(
            &self.db.conn().unwrap(),
            &DraftInput {
                id: None,
                account_id: self.account_id,
                reply_to_message_id: reply_to,
                mode: if reply_to.is_some() { "reply" } else { "new" }.to_string(),
                to_addrs: to.to_string(),
                cc_addrs: String::new(),
                bcc_addrs: "secret@example.com".to_string(),
                subject: subject.to_string(),
                body_html: String::new(),
                body_text: ".leading dot\nbye".to_string(),
                forward_files_from: None,
            },
        )
        .unwrap()
        .id
    }
}

#[tokio::test]
async fn sends_mail_and_files_a_copy_in_sent() {
    let Some(server) = Dovecot::start("") else { return };
    let env = env(&server);
    server.deliver("INBOX", &mail("q", "question", "", "x"));
    let h = manager(&server, &env);
    h.manager
        .set_password(USER, PASSWORD.to_string())
        .await
        .unwrap();
    h.manager.start(env.account_id);
    let limit = Duration::from_secs(15);
    eventually("first sync", limit, || env.subjects("Inbox") == "question").await;

    for (security, implicit) in [("tls", true), ("starttls", false)] {
        let smtp = FakeSmtp::start(server.dir.path(), implicit).await;
        env.use_smtp(smtp.port, security);
        let subject = format!("answer over {security}");
        let draft = env.draft("Sam <sam@example.com>", &subject, Some(env.id("question")));
        draft_files::add(
            &mut env.db.conn().unwrap(),
            draft,
            &[DraftFile {
                filename: "notes.txt".to_string(),
                content_type: "text/plain".to_string(),
                data: b"file".to_vec(),
            }],
        )
        .unwrap();

        assert_eq!(h.manager.send_draft(draft, false).await.unwrap(), SendOutcome::Sent);
        let sent = smtp.received.lock().unwrap().concat();
        for expected in [
            "MAIL FROM:<tester@example.com>",
            "RCPT TO:<sam@example.com>",
            "RCPT TO:<secret@example.com>",
            "In-Reply-To: <q@example.com>",
            "..leading dot",
            "notes.txt",
        ] {
            assert!(sent.contains(expected), "missing {expected} in:\n{sent}");
        }
        assert!(!sent.contains("Bcc"));
        assert_eq!(env.text("SELECT CAST(COUNT(*) AS TEXT) FROM drafts"), "0");
        assert_eq!(env.text("SELECT CAST(COUNT(*) AS TEXT) FROM draft_attachments"), "0");

        // The copy arrives through the normal sync, read and in the same conversation.
        eventually("the sent copy", limit, || {
            env.subjects("Sent Items").contains(&subject)
        })
        .await;
        assert_eq!(
            env.text(&format!(
                "SELECT is_read || ':' || has_attachments || ':' || (thread_id =
                    (SELECT thread_id FROM messages WHERE subject = 'question'))
                 FROM messages WHERE subject = '{subject}'"
            )),
            "1:1:1"
        );
    }
    assert_eq!(server.on_server("Sent Items").split(',').count(), 2);
}

#[tokio::test]
async fn messages_that_may_have_been_sent_are_not_sent_again_unasked() {
    let Some(server) = Dovecot::start("") else { return };
    let env = env(&server);
    let h = manager(&server, &env);
    h.manager.set_password(USER, PASSWORD.to_string()).await.unwrap();
    let smtp = FakeSmtp::start(server.dir.path(), true).await;
    env.use_smtp(smtp.port, "tls");
    let received = || smtp.received.lock().unwrap().len();

    // The server takes the message, but the connection drops before it says so.
    let lost = env.draft("lost@example.com", "a", None);
    // The message is sent, but can't be recorded.
    let unrecorded = env.draft("ok@example.com", "b", None);
    let conn = env.db.conn().unwrap();
    conn.execute_batch(
        "CREATE TRIGGER broken BEFORE DELETE ON drafts BEGIN SELECT RAISE(ABORT, 'broken'); END",
    )
    .unwrap();
    for (n, id) in [(1, lost), (2, unrecorded)] {
        for _ in 0..2 {
            assert_eq!(h.manager.send_draft(id, false).await.unwrap(), SendOutcome::Unknown);
            assert_eq!(received(), n);
        }
    }
    conn.execute_batch("DROP TRIGGER broken").unwrap();
    assert_eq!(h.manager.send_draft(unrecorded, true).await.unwrap(), SendOutcome::Sent);
    assert_eq!(received(), 3);
    assert_eq!(env.text("SELECT CAST(COUNT(*) AS TEXT) FROM drafts"), "1");
}

#[tokio::test]
async fn nothing_is_sent_while_the_app_closes() {
    let Some(server) = Dovecot::start("") else { return };
    let env = env(&server);
    let h = manager(&server, &env);
    let draft = env.draft("sam@example.com", "hi", None);
    // A message on its way carries on.
    h.manager.inner.in_use.lock().unwrap().sending.insert(-1);
    let block = h.manager.block_sending().unwrap();
    assert_eq!(h.manager.sending(), HashSet::from([-1]));
    h.manager.inner.in_use.lock().unwrap().sending.clear();
    // Quitting and installing an update can't both hold it, or one could end it for the other.
    assert!(h.manager.block_sending().is_none());
    assert!(!block.was_needed());
    let error = h.manager.send_draft(draft, false).await.unwrap_err().to_string();
    assert!(error.contains("closing"), "{error}");
    assert!(block.was_needed());
    drop(block);
    assert!(!h.manager.block_sending().unwrap().was_needed());
    // Fails for lack of a password, not because sending is blocked.
    let error = h.manager.send_draft(draft, false).await.unwrap_err().to_string();
    assert!(!error.contains("closing"), "{error}");
    assert!(h.manager.sending().is_empty());
}

#[tokio::test]
async fn failed_sends_keep_the_draft() {
    let Some(server) = Dovecot::start("") else { return };
    let env = env(&server);
    let h = manager(&server, &env);
    let set_password = |p: &str| h.manager.set_password(USER, p.to_string());
    set_password(PASSWORD).await.unwrap();
    let smtp = FakeSmtp::start(server.dir.path(), true).await;
    env.use_smtp(smtp.port, "tls");

    let error = |id: i64| {
        let manager = h.manager.clone();
        async move { manager.send_draft(id, false).await.unwrap_err() }
    };
    let refused = env.draft("ok@example.com, refused@example.com", "a", None);
    let err = error(refused).await;
    assert!(matches!(&err, AppError::Protocol(m) if m.contains("no such user")), "{err}");
    let err = error(env.draft("nonsense", "b", None)).await;
    assert!(matches!(err, AppError::InvalidInput(_)), "{err}");

    let draft = env.draft("ok@example.com", "c", None);
    set_password("wrong").await.unwrap();
    let err = error(draft).await;
    assert!(matches!(err, AppError::Auth(_)), "{err}");
    set_password(PASSWORD).await.unwrap();

    // Nothing is sent to a server that does not answer with TLS.
    env.use_smtp(server.starttls_port, "tls");
    assert!(matches!(error(draft).await, AppError::Network(_)));

    assert!(smtp.received.lock().unwrap().is_empty());
    assert_eq!(env.text("SELECT CAST(COUNT(*) AS TEXT) FROM drafts"), "3");
    // Fixing the problem is enough to try again.
    assert_eq!(env.text("SELECT CAST(SUM(send_attempted) AS TEXT) FROM drafts"), "0");
    assert_eq!(env.text("SELECT CAST(COUNT(*) AS TEXT) FROM pending_appends"), "0");
}

impl Env {
    /// Drafts as "subject: body", with "*" for each file and "!" if not in sync.
    pub fn drafts(&self) -> String {
        self.text(
            "SELECT group_concat(d, ',') FROM (
                SELECT subject || ': ' || body_text ||
                    substr('***', 1, (SELECT COUNT(*) FROM draft_attachments WHERE draft_id = d.id))
                    || CASE WHEN imap_uid IS NULL OR synced_revision IS NOT revision
                       THEN '!' ELSE '' END AS d
                FROM drafts d ORDER BY 1)",
        )
    }

    /// Writes a draft, or changes the one with this subject.
    pub fn write_draft(&self, subject: &str, body: &str) -> i64 {
        let conn = self.db.conn().unwrap();
        let known = queries::list_drafts(&conn, None).unwrap();
        let id = known.iter().find(|d| d.subject == subject).map(|d| d.id);
        let input = DraftInput {
            id,
            account_id: self.account_id,
            reply_to_message_id: None,
            mode: "new".to_string(),
            to_addrs: "Sam <sam@example.com>, unfin".to_string(),
            cc_addrs: String::new(),
            bcc_addrs: "secret@example.com".to_string(),
            subject: subject.to_string(),
            body_html: String::new(),
            body_text: body.to_string(),
            forward_files_from: None,
        };
        let id = queries::save_draft(&conn, &input).unwrap().id;
        self.let_drafts_rest();
        id
    }

    /// As if nothing had been changed for a while.
    pub fn let_drafts_rest(&self) {
        self.db.conn().unwrap().execute("UPDATE drafts SET changed_at = 0", []).unwrap();
    }

    pub fn discard_draft(&self, id: i64) {
        queries::delete_draft(&self.db.conn().unwrap(), id).unwrap();
    }
}

/// Keeps some drafts open.
struct Editing(Arc<Mutex<DraftUse>>);

impl Progress for Editing {
    fn mail_changed(&self, _remaining: usize) {}
    fn drafts_in_use(&self) -> Arc<Mutex<DraftUse>> {
        self.0.clone()
    }
}

async fn round(conn: &mut ImapConnection, env: &Env, editing: &[i64]) {
    let open = editing.iter().copied().collect();
    let editing = Editing(Arc::new(Mutex::new(DraftUse { open, ..Default::default() })));
    while engine::sync_round(conn, &env.db, env.account_id, 2, &editing).await.unwrap() {}
}

#[tokio::test]
async fn drafts_sync_between_two_computers() {
    // Also on servers that don't report UIDs, or can't delete single messages.
    let no_uidplus = "imap_capability = IMAP4rev1 SASL-IR LITERAL+ IDLE LIST-EXTENDED SPECIAL-USE";
    for config in ["", no_uidplus] {
        let Some(server) = Dovecot::start(config) else { return };
        let (one, two) = (env(&server), env(&server));
        let (mut a, mut b) = (server.connect().await, server.connect().await);
        server.deliver("INBOX", &mail("q", "question", "", "x"));
        sync(&mut a, &one).await;
        sync(&mut b, &two).await;

        // A new draft with a file, replying to a message.
        let id = one.write_draft("plan", "first");
        one.db.conn().unwrap().execute(
            "UPDATE drafts SET reply_to_message_id = (SELECT id FROM messages), mode = 'reply'", [],
        ).unwrap();
        let file = DraftFile {
            filename: "notes.txt".to_string(),
            content_type: "text/plain".to_string(),
            data: b"file".to_vec(),
        };
        draft_files::add(&mut one.db.conn().unwrap(), id, &[file]).unwrap();
        assert_eq!(one.drafts(), "plan: first*!");
        // Not uploaded while it's still being changed.
        sync(&mut a, &one).await;
        assert_eq!(one.drafts(), "plan: first*!");
        one.let_drafts_rest();
        sync(&mut a, &one).await;
        assert_eq!(one.drafts(), "plan: first*");
        sync(&mut b, &two).await;
        assert_eq!(two.drafts(), "plan: first*");
        assert_eq!(
            two.text("SELECT to_addrs || '|' || bcc_addrs || '|' || mode || '|' ||
                (reply_to_message_id = (SELECT id FROM messages)) || '|' || loses_formatting
                FROM drafts"),
            "Sam <sam@example.com>|secret@example.com|reply|1|0"
        );
        let flags = server.on_server("Drafts");
        assert!(flags.contains("\\Draft") && flags.contains("\\Seen"), "{flags}");

        // A change there replaces the draft here. No old version stays behind.
        two.write_draft("plan", "second\n");
        sync(&mut b, &two).await;
        sync(&mut a, &one).await;
        assert_eq!(one.drafts(), "plan: second\n*");
        sync(&mut a, &one).await;
        assert_eq!(one.drafts(), "plan: second\n*");
        if config.is_empty() {
            assert_eq!(server.on_server("Drafts").split(',').count(), 1);
        }

        // Changed on both: both versions are kept.
        one.write_draft("plan", "mine");
        two.write_draft("plan", "theirs");
        sync(&mut b, &two).await;
        sync(&mut a, &one).await;
        sync(&mut b, &two).await;
        assert_eq!(one.drafts(), "plan: mine*,plan: theirs*");
        assert_eq!(two.drafts(), one.drafts());

        // Discarding reaches the other computer.
        for id in [one.write_draft("plan", "mine"), two.write_draft("plan", "mine")] {
            one.discard_draft(id);
        }
        let left = queries::list_drafts(&one.db.conn().unwrap(), None).unwrap();
        for draft in left {
            one.discard_draft(draft.id);
        }
        two.db.conn().unwrap().execute("UPDATE drafts SET synced_revision = revision", []).unwrap();
        sync(&mut a, &one).await;
        sync(&mut b, &two).await;
        assert_eq!((one.drafts().as_str(), two.drafts().as_str()), ("", ""));
    }
}

#[tokio::test]
async fn an_open_draft_is_not_removed() {
    let Some(server) = Dovecot::start("") else { return };
    let env = env(&server);
    let mut conn = server.connect().await;
    let id = env.write_draft("open", "text");
    sync(&mut conn, &env).await;
    server.admin(&["expunge"], &["mailbox", "Drafts", "ALL"]);
    round(&mut conn, &env, &[id]).await;
    round(&mut conn, &env, &[id]).await;
    assert_eq!(env.drafts(), "open: text");
    // Closed without changes.
    round(&mut conn, &env, &[]).await;
    assert_eq!(env.drafts(), "");

    // Changed since: it's stored again.
    let id = env.write_draft("open", "text");
    sync(&mut conn, &env).await;
    server.admin(&["expunge"], &["mailbox", "Drafts", "ALL"]);
    round(&mut conn, &env, &[id]).await;
    env.write_draft("open", "more");
    round(&mut conn, &env, &[id]).await;
    assert_eq!(env.drafts(), "open: more");
    assert_eq!(server.on_server("Drafts").split(',').count(), 1);
}

#[tokio::test]
async fn a_draft_opened_while_syncing_is_not_removed() {
    let Some(server) = Dovecot::start("") else { return };
    let env = env(&server);
    let mut conn = server.connect().await;
    let id = env.write_draft("open", "text");
    sync(&mut conn, &env).await;
    let in_use = Arc::new(Mutex::new(DraftUse::default()));
    let folder = draft_sync::drafts_folder(&env.db.conn().unwrap(), env.account_id);
    let folder = folder.unwrap().unwrap().id;
    let mut opening = in_use.lock().unwrap();
    let removal = {
        let (db, in_use) = (env.db.clone(), in_use.clone());
        std::thread::spawn(move || {
            draft_sync::remove_gone(&mut db.conn().unwrap(), folder, &[(1, id)], &in_use).unwrap()
        })
    };
    std::thread::sleep(Duration::from_millis(200));
    opening.open.insert(id);
    drop(opening);
    assert!(!removal.join().unwrap());
    assert_eq!(env.drafts(), "open: text");
    // Closed again.
    let gone = [(1, id)];
    in_use.lock().unwrap().open.clear();
    let conn = &mut *env.db.conn().unwrap();
    // The same UID in another folder is another copy, such as in an account it moved to.
    assert!(draft_sync::remove_gone(conn, folder + 1, &gone, &in_use).unwrap());
    assert_eq!(env.drafts(), "open: text");
    assert!(draft_sync::remove_gone(conn, folder, &gone, &in_use).unwrap());
    assert_eq!(env.drafts(), "");
}

#[tokio::test]
async fn an_upload_is_checked_again_before_it_starts() {
    let Some(server) = Dovecot::start("") else { return };
    let env = env(&server);
    let id = env.write_draft("d", "one");
    let mut conn = env.db.conn().unwrap();
    assert_eq!(draft_sync::ready(&conn, env.account_id, false).unwrap(), [id]);
    // Changed again just now.
    conn.execute("UPDATE drafts SET body_text = 'two', upload_attempts = 5", []).unwrap();
    assert!(draft_sync::begin_upload(&mut conn, env.account_id, id).unwrap().is_none());
    env.let_drafts_rest();
    assert!(draft_sync::begin_upload(&mut conn, env.account_id, id).unwrap().is_some());

    // Moved to another account, which starts from zero.
    conn.execute("UPDATE drafts SET upload_attempts = 5", []).unwrap();
    conn.execute(
        "INSERT INTO accounts (id, email, display_name, imap_host, imap_port, smtp_host, smtp_port,
                               is_demo, created_at, updated_at)
         SELECT 99, 'other@example.com', 'Other', imap_host, imap_port, smtp_host, smtp_port, 0, 0, 0
         FROM accounts WHERE id = ?1",
        [env.account_id],
    )
    .unwrap();
    let draft = queries::get_draft(&conn, id).unwrap();
    let input = DraftInput {
        id: Some(id),
        account_id: 99,
        reply_to_message_id: None,
        mode: draft.mode,
        to_addrs: draft.to_addrs,
        cc_addrs: draft.cc_addrs,
        bcc_addrs: draft.bcc_addrs,
        subject: draft.subject,
        body_html: draft.body_html,
        body_text: draft.body_text,
        forward_files_from: None,
    };
    queries::save_draft(&conn, &input).unwrap();
    env.let_drafts_rest();
    assert!(draft_sync::begin_upload(&mut conn, env.account_id, id).unwrap().is_none());
    assert_eq!(draft_sync::ready(&conn, 99, false).unwrap(), [id]);
}

#[tokio::test]
async fn drafts_changed_just_before_quitting_are_uploaded_after_starting() {
    let Some(server) = Dovecot::start("") else { return };
    let env = env(&server);
    let h = manager(&server, &env);
    h.manager.set_password(USER, PASSWORD.to_string()).await.unwrap();
    env.write_draft("late", "text");
    env.db.conn().unwrap()
        .execute("UPDATE drafts SET changed_at = unixepoch() - 4", [])
        .unwrap();
    h.manager.start_all().unwrap();
    // The first sync normally comes too early for it, and the next would only be minutes later.
    eventually("the upload", Duration::from_secs(20), || server.on_server("Drafts").contains("late")).await;
}

#[tokio::test]
async fn interrupted_uploads_leave_no_copies() {
    let Some(server) = Dovecot::start("") else { return };
    let env = env(&server);
    let mut conn = server.connect().await;
    env.write_draft("other", "x");
    sync(&mut conn, &env).await;

    // The connection breaks after the server stored the draft: nothing is recorded.
    async fn upload_unrecorded(conn: &mut ImapConnection, env: &Env, id: i64) {
        let upload = draft_sync::begin_upload(&mut env.db.conn().unwrap(), env.account_id, id).unwrap().unwrap();
        let raw = compose::build_draft(
            "", USER, &upload.draft, Vec::new(), None, &upload.message_id,
        ).unwrap();
        assert!(conn.append("Drafts", "(\\Draft)", &raw).await.unwrap().is_some());
    }
    let count = || server.on_server("Drafts").split(',').count();

    let id = env.write_draft("d", "one");
    upload_unrecorded(&mut conn, &env, id).await;
    sync(&mut conn, &env).await;
    assert_eq!((env.drafts().as_str(), count()), ("d: one,other: x", 2));

    // Uploading again finds it, even if the folder hasn't been synced since.
    env.write_draft("d", "again");
    upload_unrecorded(&mut conn, &env, id).await;
    let before = count();
    drafts::push(&mut conn, &env.db, env.account_id, false).await.unwrap();
    assert_eq!(count(), before);
    sync(&mut conn, &env).await;
    assert_eq!((env.drafts().as_str(), count()), ("d: again,other: x", 2));

    // Changed again before the next attempt.
    env.write_draft("d", "two");
    upload_unrecorded(&mut conn, &env, id).await;
    env.write_draft("d", "three");
    sync(&mut conn, &env).await;
    sync(&mut conn, &env).await;
    assert_eq!((env.drafts().as_str(), count()), ("d: three,other: x", 2));

    // Discarded before the next attempt.
    env.write_draft("d", "four");
    upload_unrecorded(&mut conn, &env, id).await;
    env.discard_draft(id);
    sync(&mut conn, &env).await;
    sync(&mut conn, &env).await;
    assert_eq!((env.drafts().as_str(), count()), ("other: x", 1));
    assert_eq!(env.text("SELECT CAST(COUNT(*) AS TEXT) FROM discarded_uploads"), "0");

    // Discarded while the upload is running.
    let id = env.write_draft("e", "x");
    let upload = draft_sync::begin_upload(&mut env.db.conn().unwrap(), env.account_id, id).unwrap().unwrap();
    let raw = compose::build_draft("", USER, &upload.draft, Vec::new(), None, &upload.message_id).unwrap();
    let (_, uid) = conn.append("Drafts", "(\\Draft)", &raw).await.unwrap().unwrap();
    env.discard_draft(id);
    let folder = draft_sync::drafts_folder(&env.db.conn().unwrap(), env.account_id).unwrap().unwrap();
    draft_sync::finish_upload(&mut env.db.conn().unwrap(), &upload, folder.id, Some(uid)).unwrap();
    sync(&mut conn, &env).await;
    assert_eq!((env.drafts().as_str(), count()), ("other: x", 1));

    // The server finishes storing it only after a sync that didn't find it.
    let id = env.write_draft("late", "x");
    let upload = draft_sync::begin_upload(&mut env.db.conn().unwrap(), env.account_id, id).unwrap().unwrap();
    let raw = compose::build_draft("", USER, &upload.draft, Vec::new(), None, &upload.message_id).unwrap();
    env.discard_draft(id);
    env.write_draft("other", "y");
    sync(&mut conn, &env).await;
    conn.append("Drafts", "(\\Draft)", &raw).await.unwrap();
    sync(&mut conn, &env).await;
    sync(&mut conn, &env).await;
    assert_eq!((env.drafts().as_str(), count()), ("other: y", 1));

    // Another app replaced the upload with its own version, which has the same Message-ID. That
    // isn't the upload, so both are kept.
    async fn replace_elsewhere(conn: &mut ImapConnection, env: &Env, id: i64, text: &str) {
        let mut db = env.db.conn().unwrap();
        let upload = draft_sync::begin_upload(&mut db, env.account_id, id).unwrap().unwrap();
        let raw = format!(
            "From: {USER}\r\nSubject: f\r\nMessage-ID: {}\r\n\r\n{text}\r\n",
            upload.message_id
        );
        conn.append("Drafts", "(\\Draft)", raw.as_bytes()).await.unwrap();
    }
    let id = env.write_draft("f", "here");
    replace_elsewhere(&mut conn, &env, id, "there").await;
    // Uploading comes first here, and must not take the other version for its own.
    drafts::push(&mut conn, &env.db, env.account_id, false).await.unwrap();
    assert_eq!(count(), 3);
    sync(&mut conn, &env).await;
    sync(&mut conn, &env).await;
    assert_eq!((env.drafts().as_str(), count()), ("f: here,f: there,other: y", 3));

    // The same if the draft was discarded here.
    let id = env.write_draft("g", "here");
    replace_elsewhere(&mut conn, &env, id, "elsewhere").await;
    env.discard_draft(id);
    sync(&mut conn, &env).await;
    sync(&mut conn, &env).await;
    assert_eq!(
        (env.drafts().as_str(), count()),
        ("f: elsewhere,f: here,f: there,other: y", 4)
    );
}

#[tokio::test]
async fn drafts_survive_a_renumbered_folder() {
    let Some(server) = Dovecot::start("") else { return };
    let env = env(&server);
    let mut conn = server.connect().await;
    env.write_draft("kept", "x");
    env.write_draft("changed", "x");
    sync(&mut conn, &env).await;
    env.write_draft("changed", "y");
    server.admin(&["mailbox", "update"], &["--uid-validity", "4242", "Drafts"]);
    let mut conn = server.connect().await;
    sync(&mut conn, &env).await;
    // The server's version of the changed draft can't be told apart from someone else's change.
    assert_eq!(env.drafts(), "changed: x,changed: y,kept: x");
    sync(&mut conn, &env).await;
    assert_eq!(env.drafts(), "changed: x,changed: y,kept: x");
}

#[tokio::test]
async fn background_sync_uploads_drafts_and_removes_sent_ones() {
    let Some(server) = Dovecot::start("") else { return };
    let env = env(&server);
    let h = manager(&server, &env);
    h.manager.set_password(USER, PASSWORD.to_string()).await.unwrap();
    h.manager.start(env.account_id);
    let limit = Duration::from_secs(15);
    eventually("first sync", limit, || {
        h.manager.statuses().iter().any(|s| s.state == SyncState::Idle)
    })
    .await;
    let smtp = FakeSmtp::start(server.dir.path(), true).await;
    env.use_smtp(smtp.port, "tls");

    let id = env.draft("sam@example.com", "hello", None);
    env.db.conn().unwrap()
        .execute("UPDATE drafts SET changed_at = unixepoch() - 8", [])
        .unwrap();
    h.manager.drafts_changed();
    eventually("the upload", limit, || server.on_server("Drafts").contains("hello")).await;
    eventually("its record", limit, || !env.drafts().ends_with('!')).await;
    assert_eq!(h.manager.send_draft(id, false).await.unwrap(), SendOutcome::Sent);
    eventually("the sent draft to disappear", limit, || server.on_server("Drafts").is_empty()).await;
    eventually("the sent copy", limit, || env.subjects("Sent Items") == "hello").await;
    assert_eq!(env.drafts(), "");
}
