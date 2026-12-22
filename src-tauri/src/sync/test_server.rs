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
use super::imap::{ImapAuth, ImapConnection};
use super::net::{tls_config, Security, ServerConfig};
use super::*;
use crate::credentials::MemoryStore;
use crate::db::sync_store::tests::account;
use crate::search::indexer::{drain_all_pending, purge_deleted};

const USER: &str = "tester@example.com";
const PASSWORD: &str = "p\"a\\ss wörd";

pub struct Dovecot {
    dir: TempDir,
    process: Child,
    pub tls_port: u16,
    pub starttls_port: u16,
    pub tls: Arc<ClientConfig>,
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
        // A private CA proves that certificates really are verified.
        run_openssl(base, &["req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256",
            "-nodes", "-keyout", "ca.key", "-out", "ca.pem", "-days", "2", "-subj", "/CN=Test CA"]);
        run_openssl(base, &["req", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256", "-nodes",
            "-keyout", "tls.key", "-out", "tls.csr", "-subj", "/CN=localhost"]);
        std::fs::write(base.join("san"), "subjectAltName=DNS:localhost\n").unwrap();
        run_openssl(base, &["x509", "-req", "-in", "tls.csr", "-CA", "ca.pem", "-CAkey", "ca.key",
            "-CAcreateserial", "-out", "tls.pem", "-days", "2", "-extfile", "san"]);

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
            tls: tls_config(&[ca]).unwrap(),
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
        ImapConnection::connect(&self.server(Security::Tls), &self.tls, &auth(PASSWORD))
            .await
            .unwrap_or_else(|e| panic!("{e}\n{}", self.logs()))
    }
}

fn auth(password: &str) -> ImapAuth {
    ImapAuth::Password {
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
    engine::sync_folder_list(conn, &env.db, env.account_id)
        .await
        .unwrap();
    while engine::sync_round(conn, &env.db, env.account_id, 3, &Quiet)
        .await
        .unwrap()
    {}
}

#[tokio::test]
async fn connects_only_with_verified_encryption_and_the_right_password() {
    let Some(server) = Dovecot::start("") else { return };

    for security in [Security::Tls, Security::StartTls] {
        ImapConnection::connect(&server.server(security), &server.tls, &auth(PASSWORD))
            .await
            .unwrap_or_else(|e| panic!("{security:?}: {e}\n{}", server.logs()))
            .logout()
            .await;
    }

    let wrong = ImapConnection::connect(&server.server(Security::Tls), &server.tls, &auth("nope"))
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
    let err = ImapConnection::connect(&other_host, &server.tls, &auth(PASSWORD))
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
        Arc::new(move |e| {
            if matches!(e, SyncEvent::MailChanged { .. }) {
                *counter.lock().unwrap() += 1;
            }
        }),
    );
    Harness { manager, changes }
}

/// Polls until `check` passes.
async fn eventually(what: &str, limit: Duration, mut check: impl FnMut() -> bool) {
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
