//! Gmail-specific behavior, tested against a small in-process imitation of Gmail's IMAP server.
//! No real server offers `X-GM-LABELS`.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::CertificateDer;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};

use super::imap::{ImapConnection, MailAuth};
use super::net::{Security, ServerConfig, TlsSettings};
use super::oauth::tests::{approving_browser, fake_google, tokens};
use super::test_server::{
    announced, eventually, mail, make_certificate, sync, sync_with_budget, tls_acceptor, Env,
    FakeSmtp,
};
use super::*;
use crate::credentials::MemoryStore;
use crate::db::sync_store::tests::account;
use crate::models::{Folder, MessageListQuery};

const USER: &str = "me@example.com";
const ALL: &str = "[Gmail]/All Mail";
const TRASH: &str = "[Gmail]/Trash";
const DRAFTS: &str = "[Gmail]/Drafts";

struct Stored {
    folder: String,
    uid: u32,
    thread: u64,
    labels: BTreeSet<String>,
    flags: BTreeSet<String>,
    modseq: u64,
    raw: String,
}

#[derive(Default)]
struct State {
    user_labels: Vec<String>,
    messages: Vec<Stored>,
    uid_next: u32,
    modseq: u64,
    accepted_token: String,
    /// Message bodies sent to the client.
    downloads: usize,
    /// Subject of a message whose content the server can't deliver.
    corrupt: Option<String>,
    /// Subject of a message that claims to be huge.
    huge: Option<String>,
    /// Set to refuse all changes.
    read_only: bool,
    /// Set to not report the new UIDs of moved messages.
    hides_new_uids: bool,
}

impl State {
    fn deliver(&mut self, subject: &str, thread: u64, labels: &[&str], flags: &[&str]) {
        let raw = mail(subject, subject, "", "hello");
        self.modseq += 1;
        self.uid_next += 1;
        self.messages.push(Stored {
            folder: ALL.to_string(),
            uid: self.uid_next,
            thread,
            labels: labels.iter().map(|l| l.to_string()).collect(),
            flags: flags.iter().map(|l| l.to_string()).collect(),
            modseq: self.modseq,
            raw,
        });
    }

    fn find(&mut self, subject: &str) -> &mut Stored {
        self.modseq += 1;
        let modseq = self.modseq;
        let wanted = format!("Subject: {subject}\r\n");
        let m = self.messages.iter_mut().find(|m| m.raw.contains(&wanted)).unwrap();
        m.modseq = modseq;
        m
    }

    fn describe(&mut self, subject: &str) -> String {
        let m = self.find(subject);
        let join = |s: &BTreeSet<String>| s.iter().cloned().collect::<Vec<_>>().join(" ");
        format!("{} [{}] [{}]", m.folder, join(&m.labels), join(&m.flags))
    }

    /// Replies to one command in the selected folder.
    fn run(&mut self, selected: &mut String, command: &str) -> (String, String) {
        let ok = |out: String| (out, "OK done".to_string());
        let mut words = command.splitn(4, ' ');
        let verb = words.next().unwrap();
        match verb {
            "CAPABILITY" => ok(
                "* CAPABILITY IMAP4rev1 IDLE UIDPLUS MOVE CONDSTORE SPECIAL-USE LIST-EXTENDED X-GM-EXT-1\r\n"
                    .to_string(),
            ),
            "LIST" => {
                let mut out = String::from(
                    "* LIST (\\HasNoChildren) \"/\" \"INBOX\"\r\n\
                     * LIST (\\HasChildren \\Noselect) \"/\" \"[Gmail]\"\r\n\
                     * LIST (\\All) \"/\" \"[Gmail]/All Mail\"\r\n\
                     * LIST (\\Drafts) \"/\" \"[Gmail]/Drafts\"\r\n\
                     * LIST (\\HasNoChildren \\Important) \"/\" \"[Gmail]/Important\"\r\n\
                     * LIST (\\Sent) \"/\" \"[Gmail]/Sent Mail\"\r\n\
                     * LIST (\\Junk) \"/\" \"[Gmail]/Spam\"\r\n\
                     * LIST (\\Flagged) \"/\" \"[Gmail]/Starred\"\r\n\
                     * LIST (\\Trash) \"/\" \"[Gmail]/Trash\"\r\n",
                );
                for label in &self.user_labels {
                    out.push_str(&format!("* LIST (\\HasNoChildren) \"/\" \"{label}\"\r\n"));
                }
                ok(out)
            }
            "SELECT" | "EXAMINE" => {
                *selected = command.split('"').nth(1).unwrap().to_string();
                assert!(
                    [ALL, TRASH, DRAFTS, "[Gmail]/Spam"].contains(&selected.as_str()),
                    "{selected} must not be opened"
                );
                let count = self.messages.iter().filter(|m| m.folder == *selected).count();
                ok(format!(
                    "* FLAGS (\\Seen \\Flagged)\r\n* {count} EXISTS\r\n* 0 RECENT\r\n\
                     * OK [UIDVALIDITY 7] ok\r\n* OK [UIDNEXT {}] ok\r\n* OK [HIGHESTMODSEQ {}] ok\r\n",
                    self.uid_next + 1,
                    self.modseq
                ))
            }
            "UID" => {
                let (sub, set, rest) =
                    (words.next().unwrap(), words.next().unwrap(), words.next().unwrap_or(""));
                if let Some(id) = command.strip_prefix("UID SEARCH HEADER Message-ID ") {
                    let id = id.trim_matches('"');
                    let found = self
                        .messages
                        .iter()
                        .filter(|m| m.folder == *selected && m.raw.contains(id))
                        .map(|m| format!(" {}", m.uid));
                    return ok(format!("* SEARCH{}\r\n", found.collect::<String>()));
                }
                if sub == "SEARCH" {
                    let expected = if *selected == DRAFTS { "UNDELETED" } else { "UNDELETED UNDRAFT" };
                    assert_eq!(command, format!("UID SEARCH {expected}"));
                    let uids: String = self
                        .messages
                        .iter()
                        .filter(|m| m.folder == *selected)
                        .filter(|m| *selected == DRAFTS || !m.flags.contains("\\Draft"))
                        .map(|m| format!(" {}", m.uid))
                        .collect();
                    return ok(format!("* SEARCH{uids}\r\n"));
                }
                let wanted = |uid: u32| {
                    set.split(',').any(|part| {
                        let (a, b) = part.split_once(':').unwrap_or((part, part));
                        let end = if b == "*" { u32::MAX } else { b.parse().unwrap() };
                        (a.parse().unwrap()..=end).contains(&uid)
                    })
                };
                match sub {
                    "FETCH" => self.fetch(selected, wanted, rest),
                    _ if self.read_only => (String::new(), "NO not allowed".to_string()),
                    "STORE" => self.store(selected, wanted, rest),
                    "MOVE" => {
                        let target = rest.trim_matches('"').to_string();
                        assert!([ALL, TRASH].contains(&target.as_str()), "moved to {target}");
                        let (mut from, mut to) = (Vec::new(), Vec::new());
                        for m in &mut self.messages {
                            if m.folder == *selected && wanted(m.uid) {
                                from.push(m.uid.to_string());
                                self.uid_next += 1;
                                self.modseq += 1;
                                (m.uid, m.modseq) = (self.uid_next, self.modseq);
                                m.folder = target.clone();
                                to.push(m.uid.to_string());
                            }
                        }
                        if self.hides_new_uids {
                            return ok(String::new());
                        }
                        ok(format!("* OK [COPYUID 7 {} {}] moved\r\n", from.join(","), to.join(",")))
                    }
                    "EXPUNGE" => {
                        // That would leave the draft in All Mail.
                        assert_ne!(*selected, DRAFTS);
                        self.messages
                            .retain(|m| !(m.folder == *selected && m.flags.contains("\\Deleted")));
                        ok(String::new())
                    }
                    other => panic!("unexpected UID {other}"),
                }
            }
            other => panic!("unexpected {other}"),
        }
    }

    fn fetch(&mut self, selected: &str, wanted: impl Fn(u32) -> bool, items: &str) -> (String, String) {
        let since: u64 = items
            .split_once("CHANGEDSINCE ")
            .map_or(0, |(_, n)| n.trim_end_matches(')').parse().unwrap());
        let mut out = String::new();
        for (n, m) in self.messages.iter().filter(|m| m.folder == selected).enumerate() {
            if !wanted(m.uid) || m.modseq <= since {
                continue;
            }
            let flags: Vec<&str> = m.flags.iter().map(String::as_str).collect();
            // Quoted the way Gmail does it.
            let labels: Vec<String> = m
                .labels
                .iter()
                .map(|l| format!("\"{}\"", l.replace('\\', "\\\\")))
                .collect();
            let is_huge = self.huge.as_ref()
                .is_some_and(|s| m.raw.contains(&format!("Subject: {s}\r\n")));
            let size = if is_huge { 100_000_000 } else { m.raw.len() };
            out.push_str(&format!(
                "* {} FETCH (X-GM-THRID {} X-GM-LABELS ({}) UID {} FLAGS ({}) MODSEQ ({}) RFC822.SIZE {}",
                n + 1, m.thread, labels.join(" "), m.uid, flags.join(" "), m.modseq, size
            ));
            if items.contains("BODY.PEEK[]") {
                let corrupt = self.corrupt.as_ref();
                if corrupt.is_some_and(|c| m.raw.contains(&format!("Subject: {c}\r\n"))) {
                    return (String::new(), "NO internal error".to_string());
                }
                assert!(selected == DRAFTS || items.contains("X-GM-THRID X-GM-LABELS"));
                self.downloads += 1;
                out.push_str(&format!(" BODY[] {{{}}}\r\n{}", m.raw.len(), m.raw));
            }
            if items.contains("BODY.PEEK[HEADER]") {
                let end = m.raw.find("\r\n\r\n").unwrap() + 4;
                out.push_str(&format!(" BODY[HEADER] {{{end}}}\r\n{}", &m.raw[..end]));
            }
            out.push_str(")\r\n");
            // Servers may repeat flags unasked.
            out.push_str(&format!("* {} FETCH (UID {} FLAGS ({}))\r\n", n + 1, m.uid, flags.join(" ")));
        }
        (out, "OK done".to_string())
    }

    fn store(&mut self, selected: &str, wanted: impl Fn(u32) -> bool, action: &str) -> (String, String) {
        let (item, values) = action.split_once(" (").unwrap();
        for m in &mut self.messages {
            if m.folder != selected || !wanted(m.uid) {
                continue;
            }
            self.modseq += 1;
            m.modseq = self.modseq;
            let target = if item.contains("X-GM-LABELS") { &mut m.labels } else { &mut m.flags };
            for value in values.trim_end_matches(')').split(' ') {
                if item.starts_with('+') {
                    target.insert(value.to_string());
                } else {
                    target.remove(value);
                }
            }
        }
        (String::new(), "OK done".to_string())
    }
}

struct FakeGmail {
    dir: TempDir,
    port: u16,
    tls: TlsSettings,
    state: Arc<Mutex<State>>,
}

impl FakeGmail {
    async fn start() -> Self {
        let dir = TempDir::new().unwrap();
        make_certificate(dir.path());
        let acceptor = tls_acceptor(dir.path());
        let ca = CertificateDer::from_pem_file(dir.path().join("ca.pem")).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let state = Arc::new(Mutex::new(State {
            accepted_token: "access-1".to_string(),
            ..State::default()
        }));
        let shared = state.clone();
        tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                let (acceptor, state) = (acceptor.clone(), shared.clone());
                tokio::spawn(async move {
                    if let Ok(tls) = acceptor.accept(tcp).await {
                        Self::talk(BufReader::new(tls), &state).await;
                    }
                });
            }
        });
        Self {
            dir,
            port,
            tls: TlsSettings::new(vec![ca]).unwrap(),
            state,
        }
    }

    async fn talk<S>(mut stream: S, state: &Mutex<State>) -> Option<()>
    where
        S: AsyncWrite + AsyncBufReadExt + Unpin,
    {
        stream.write_all(b"* OK Gimap ready\r\n").await.ok()?;
        let mut selected = String::new();
        let mut signed_in = false;
        loop {
            stream.flush().await.ok()?;
            let line = read_line(&mut stream).await?;
            let (tag, command) = line.split_once(' ')?;
            let (out, status) = if command == "AUTHENTICATE XOAUTH2" {
                stream.write_all(b"+ \r\n").await.ok()?;
                stream.flush().await.ok()?;
                let token = state.lock().unwrap().accepted_token.clone();
                let expected = base64::engine::general_purpose::STANDARD
                    .encode(format!("user={USER}\x01auth=Bearer {token}\x01\x01"));
                if read_line(&mut stream).await? == expected {
                    signed_in = true;
                    (String::new(), "OK welcome".to_string())
                } else {
                    // Gmail explains the refusal in another challenge first.
                    stream.write_all(b"+ eyJzdGF0dXMiOiI0MDAifQ==\r\n").await.ok()?;
                    stream.flush().await.ok()?;
                    assert_eq!(read_line(&mut stream).await?, "");
                    let no = "NO [AUTHENTICATIONFAILED] Invalid credentials (Failure)";
                    (String::new(), no.to_string())
                }
            } else if command == "LOGOUT" {
                let bye = format!("* BYE bye\r\n{tag} OK bye\r\n");
                let _ = stream.write_all(bye.as_bytes()).await;
                let _ = stream.shutdown().await;
                return None;
            } else if command.starts_with("APPEND ") {
                if state.lock().unwrap().read_only {
                    (String::new(), "NO not allowed".to_string())
                } else {
                    assert!(command.starts_with(&format!("APPEND \"{DRAFTS}\" (\\Seen \\Draft) {{")));
                    let size = command.rsplit('{').next()?.trim_end_matches('}').parse().ok()?;
                    stream.write_all(b"+ go\r\n").await.ok()?;
                    stream.flush().await.ok()?;
                    let mut raw = vec![0; size];
                    stream.read_exact(&mut raw).await.ok()?;
                    read_line(&mut stream).await?;
                    let mut state = state.lock().unwrap();
                    state.deliver("", 0, &["\\Draft"], &["\\Seen", "\\Draft"]);
                    let uid = state.uid_next;
                    let stored = state.messages.last_mut()?;
                    stored.raw = String::from_utf8(raw).ok()?;
                    stored.folder = DRAFTS.to_string();
                    (String::new(), format!("OK [APPENDUID 7 {uid}] stored"))
                }
            } else if command == "IDLE" {
                stream.write_all(b"+ idling\r\n").await.ok()?;
                stream.flush().await.ok()?;
                let mut seen = state.lock().unwrap().modseq;
                loop {
                    tokio::select! {
                        line = read_line(&mut stream) => {
                            assert_eq!(line?, "DONE");
                            break;
                        }
                        _ = tokio::time::sleep(Duration::from_millis(50)) => {
                            let now = state.lock().unwrap().modseq;
                            if now != seen {
                                seen = now;
                                stream.write_all(b"* 1 EXISTS\r\n").await.ok()?;
                                stream.flush().await.ok()?;
                            }
                        }
                    }
                }
                (String::new(), "OK idled".to_string())
            } else {
                assert!(signed_in || command == "CAPABILITY", "{command} before signing in");
                state.lock().unwrap().run(&mut selected, command)
            };
            stream
                .write_all(format!("{out}{tag} {status}\r\n").as_bytes())
                .await
                .ok()?;
        }
    }

    fn server(&self) -> ServerConfig {
        ServerConfig {
            host: "localhost".to_string(),
            port: self.port,
            security: Security::Tls,
        }
    }

    async fn connect(&self) -> ImapConnection {
        let auth = MailAuth::OAuth {
            username: USER.to_string(),
            access_token: "access-1".to_string(),
        };
        let conn = ImapConnection::connect(&self.server(), &self.tls.config, &auth).await;
        conn.unwrap_or_else(|e| panic!("{e}"))
    }

    fn env(&self) -> Env {
        let dir = TempDir::new().unwrap();
        let db = Database::open(&dir.path().join("t.db")).unwrap();
        let search = SearchEngine::open(&dir.path().join("index")).unwrap();
        let mut config = account(USER);
        config.imap_port = self.port;
        config.auth_type = OAUTH.to_string();
        let account_id = accounts::insert_account(&db.conn().unwrap(), &config).unwrap();
        Env {
            _dir: dir,
            db,
            search,
            account_id,
        }
    }
}

async fn read_line<S: AsyncBufReadExt + Unpin>(stream: &mut S) -> Option<String> {
    let mut line = String::new();
    match stream.read_line(&mut line).await {
        Ok(n) if n > 0 => Some(line.trim_end().to_string()),
        _ => None,
    }
}

impl Env {
    /// Sorted subjects the app lists for a folder.
    fn shown(&self, folder: &str) -> String {
        let folder = self.folder(folder);
        let query = MessageListQuery {
            folder_id: Some(folder.id),
            ..unfiltered()
        };
        let page = queries::list_messages(&self.db.conn().unwrap(), &query).unwrap();
        assert_eq!(page.total, folder.total_count, "count of {}", folder.name);
        assert_eq!(page.items.len() as i64, folder.total_count);
        sorted(page.items.into_iter().map(|m| m.subject))
    }

    fn folder(&self, name: &str) -> Folder {
        let folders = queries::list_folders(&self.db.conn().unwrap(), None).unwrap();
        folders.into_iter().find(|f| f.name == name).unwrap()
    }
}

fn unfiltered() -> MessageListQuery {
    serde_json::from_str(r#"{"sort":[],"threaded":false,"limit":100,"offset":0}"#).unwrap()
}

fn sorted(subjects: impl Iterator<Item = String>) -> String {
    let mut all: Vec<String> = subjects.collect();
    all.sort();
    all.join(",")
}

async fn mailbox() -> FakeGmail {
    let server = FakeGmail::start().await;
    let mut state = server.state.lock().unwrap();
    state.user_labels = vec!["Work".to_string(), "R&-D".to_string()];
    state.deliver("inbox", 1, &["\\Inbox", "Work", "R&-D", "\\Important"], &[]);
    state.deliver("archived", 2, &["Work"], &["\\Seen"]);
    state.deliver("sent", 1, &["\\Sent"], &["\\Seen"]);
    state.deliver("to-self", 3, &["\\Inbox", "\\Sent"], &[]);
    state.deliver("draft", 4, &["\\Draft"], &["\\Draft"]);
    state.deliver("trashed", 5, &["Work"], &[]);
    state.find("trashed").folder = TRASH.to_string();
    drop(state);
    server
}

#[tokio::test]
async fn each_message_is_downloaded_once_and_shown_under_its_labels() {
    let server = mailbox().await;
    let env = server.env();
    let mut conn = server.connect().await;
    sync(&mut conn, &env).await;

    assert_eq!(server.state.lock().unwrap().downloads, 5);
    assert_eq!(env.shown("Inbox"), "inbox,to-self");
    assert_eq!(env.shown("Archive"), "archived");
    assert_eq!(env.shown("Sent Mail"), "sent,to-self");
    assert_eq!(env.shown("Work"), "archived,inbox");
    assert_eq!(env.shown("R&D"), "inbox");
    assert_eq!(env.shown("Trash"), "trashed");
    assert_eq!(env.folder("Work").unread_count, 1);
    // Gmail's own conversations are used: these two don't reference each other.
    assert_eq!(
        env.text("SELECT group_concat(subject) FROM (SELECT subject FROM messages WHERE thread_id = 'gm-1' ORDER BY id DESC)"),
        "inbox,sent"
    );
    // Views across accounts count a message once.
    let role = |role: &str| {
        let query = MessageListQuery {
            folder_role: Some(role.to_string()),
            ..unfiltered()
        };
        let page = queries::list_messages(&env.db.conn().unwrap(), &query).unwrap();
        assert_eq!(page.total, page.items.len() as i64);
        sorted(page.items.into_iter().map(|m| m.subject))
    };
    assert_eq!(role("sent"), "sent,to-self");
    assert_eq!(role("all"), "archived,inbox,sent,to-self");

    // Labels changed elsewhere, without downloading anything again.
    {
        let mut state = server.state.lock().unwrap();
        state.find("inbox").labels = BTreeSet::from(["Work".to_string()]);
        let archived = state.find("archived");
        archived.labels = BTreeSet::from(["\\Inbox".to_string()]);
        archived.flags.clear();
        state.user_labels.pop();
    }
    sync(&mut conn, &env).await;
    assert_eq!(env.shown("Inbox"), "archived,to-self");
    assert_eq!(env.shown("Archive"), "inbox");
    assert_eq!(env.shown("Work"), "inbox");
    assert_eq!(env.folder("Inbox").unread_count, 2);
    assert_eq!(env.text("SELECT CAST(COUNT(*) AS TEXT) FROM folders WHERE name = 'R&D'"), "0");
    assert_eq!(server.state.lock().unwrap().downloads, 5);
}

#[tokio::test]
async fn only_new_mail_in_the_inbox_is_announced() {
    let server = mailbox().await;
    let env = server.env();
    let mut conn = server.connect().await;
    assert_eq!(announced(&mut conn, &env).await, "");

    {
        let mut state = server.state.lock().unwrap();
        state.deliver("new", 10, &["\\Inbox"], &[]);
        state.deliver("filtered", 11, &["Work"], &[]);
        state.deliver("by-me", 12, &["\\Sent"], &["\\Seen"]);
        state.deliver("drafted", 13, &["\\Draft"], &["\\Draft"]);
    }
    assert_eq!(announced(&mut conn, &env).await, "new");
    assert_eq!(announced(&mut conn, &env).await, "");
}

#[tokio::test]
async fn new_mail_that_arrives_late_is_still_announced_once() {
    let server = mailbox().await;
    let env = server.env();
    let mut conn = server.connect().await;
    announced(&mut conn, &env).await;
    {
        let mut state = server.state.lock().unwrap();
        state.deliver("late", 50, &["\\Inbox"], &[]);
        state.deliver("prompt", 51, &["\\Inbox"], &[]);
        state.corrupt = Some("late".to_string());
    }
    assert_eq!(announced(&mut conn, &env).await, "prompt");
    assert_eq!(announced(&mut conn, &env).await, "");
    server.state.lock().unwrap().corrupt = None;
    assert_eq!(announced(&mut conn, &env).await, "late");
    assert_eq!(announced(&mut conn, &env).await, "");
}

#[tokio::test]
async fn a_message_the_server_fails_to_deliver_is_tried_again() {
    let server = mailbox().await;
    server.state.lock().unwrap().corrupt = Some("inbox".to_string());
    let env = server.env();
    let mut conn = server.connect().await;
    sync(&mut conn, &env).await;
    assert_eq!(env.shown("Inbox"), "to-self");
    assert_eq!(server.state.lock().unwrap().downloads, 4);

    // Nothing else changed in the mailbox, but the message can be read now.
    server.state.lock().unwrap().corrupt = None;
    sync(&mut conn, &env).await;
    assert_eq!(env.shown("Inbox"), "inbox,to-self");
    assert_eq!(server.state.lock().unwrap().downloads, 5);
}

#[tokio::test]
async fn local_changes_reach_gmail() {
    let server = mailbox().await;
    let env = server.env();
    let mut conn = server.connect().await;
    sync(&mut conn, &env).await;
    let on_server = |subject: &str| server.state.lock().unwrap().describe(subject);

    // Reading a message must not move it.
    let id = env.id("inbox");
    env.mutate(|c| queries::set_messages_read(c, &[id], true));
    sync(&mut conn, &env).await;
    assert_eq!(on_server("inbox"), format!("{ALL} [R&-D Work \\Important \\Inbox] [\\Seen]"));
    assert_eq!(env.shown("Inbox"), "inbox,to-self");

    env.mutate(|c| queries::archive_messages(c, &[id]));
    env.mutate(|c| queries::set_messages_starred(c, &[id], true));
    assert_eq!(env.shown("Inbox"), "to-self");
    sync(&mut conn, &env).await;
    assert_eq!(
        on_server("inbox"),
        format!("{ALL} [R&-D Work \\Important] [\\Flagged \\Seen]")
    );
    sync(&mut conn, &env).await;
    assert_eq!(env.shown("Archive"), "archived,inbox");
    assert_eq!(env.shown("Work"), "archived,inbox");

    // Deleting hides it from its labels, and restoring from Trash brings it back.
    env.mutate(|c| queries::delete_messages(c, &[id], false));
    assert_eq!(env.shown("Work"), "archived");
    sync(&mut conn, &env).await;
    assert!(on_server("inbox").starts_with(TRASH));
    assert_eq!(env.shown("Trash"), "inbox,trashed");
    env.mutate(|c| queries::archive_messages(c, &[id]));
    sync(&mut conn, &env).await;
    assert!(on_server("inbox").starts_with(ALL));
    assert_eq!(env.shown("Work"), "archived,inbox");
    assert_eq!(env.id("inbox"), id);

    let trashed = env.id("trashed");
    env.mutate(|c| queries::delete_messages(c, &[trashed], true));
    sync(&mut conn, &env).await;
    assert_eq!(server.state.lock().unwrap().messages.len(), 5);
    assert_eq!(env.pending(), "0");

    // A refused deletion goes back to where the labels say.
    server.state.lock().unwrap().read_only = true;
    let to_self = env.id("to-self");
    env.mutate(|c| queries::delete_messages(c, &[to_self], false));
    assert_eq!(env.shown("Inbox"), "");
    for _ in 0..pending::MAX_ATTEMPTS {
        sync(&mut conn, &env).await;
    }
    assert_eq!(env.pending(), "0");
    assert_eq!(env.shown("Inbox"), "to-self");
}

#[tokio::test]
async fn drafts_without_the_standard_flag_are_recognized_by_label() {
    let server = FakeGmail::start().await;
    server.state.lock().unwrap().deliver("draft", 1, &["\\Drafts"], &[]);
    let env = server.env();
    sync(&mut server.connect().await, &env).await;
    assert_eq!(env.text("SELECT CAST(COUNT(*) AS TEXT) FROM messages"), "0");
}

#[tokio::test]
async fn many_drafts_do_not_hold_up_older_mail() {
    let server = FakeGmail::start().await;
    {
        let mut state = server.state.lock().unwrap();
        state.deliver("old", 1, &["\\Inbox"], &[]);
        // More than one round downloads.
        for n in 0..10 {
            state.deliver(&format!("draft {n}"), 10 + n, &["\\Draft"], &[]);
        }
    }
    let env = server.env();
    sync(&mut server.connect().await, &env).await;
    assert_eq!(env.shown("Inbox"), "old");
    assert_eq!(server.state.lock().unwrap().downloads, 1);
}

#[tokio::test]
async fn labels_arriving_with_local_changes_are_kept() {
    let server = mailbox().await;
    let env = server.env();
    let mut conn = server.connect().await;
    sync(&mut conn, &env).await;

    server.state.lock().unwrap().read_only = true;
    let (read, archived) = (env.id("archived"), env.id("to-self"));
    env.mutate(|c| queries::set_messages_read(c, &[read], false));
    env.mutate(|c| queries::archive_messages(c, &[archived]));
    for subject in ["archived", "to-self"] {
        let mut state = server.state.lock().unwrap();
        let labels = &mut state.find(subject).labels;
        labels.insert("\\Inbox".to_string());
        labels.insert("R&-D".to_string());
    }
    sync(&mut conn, &env).await;
    // Only the message the user archived stays out of the inbox.
    assert_eq!(env.shown("Inbox"), "archived,inbox");
    assert_eq!(env.shown("R&D"), "archived,inbox,to-self");

    // Archived mail the user sent goes where a fresh download would put it.
    server.state.lock().unwrap().read_only = false;
    sync(&mut conn, &env).await;
    assert_eq!(env.pending(), "0");
    assert_eq!(env.shown("Inbox"), "archived,inbox");
    assert_eq!(env.shown("Archive"), "");
    assert_eq!(env.shown("Sent Mail"), "sent,to-self");
}

#[tokio::test]
async fn local_changes_survive_switching_between_folders_and_labels() {
    let server = mailbox().await;
    let env = server.env();
    let mut conn = server.connect().await;
    sync(&mut conn, &env).await;
    let mailbox = |path: &str, special_use| super::folders::RemoteMailbox {
        path: path.to_string(),
        delimiter: Some("/".to_string()),
        selectable: true,
        special_use,
    };
    // All Mail and one label hidden from IMAP: every other folder is downloaded separately.
    let plain = super::folders::plan_folders(&[
        mailbox("INBOX", None),
        mailbox("[Gmail]/Sent Mail", Some("sent")),
        mailbox("[Gmail]/Trash", Some("trash")),
        mailbox("Work", None),
    ]);

    // Each made offline: archive from the inbox, star a labelled message, delete a sent one.
    let ids = ["inbox", "archived", "sent"].map(|s| env.id(s));
    // Also has a label whose folder is hidden, and comes first.
    env.db
        .conn()
        .unwrap()
        .execute_batch(&format!(
            "INSERT INTO folders (account_id, name, role, imap_path, label, is_synced)
             VALUES ({}, 'A', 'custom', 'A', 'A', 0);
             INSERT INTO message_labels (message_id, label) VALUES ({}, 'A');",
            env.account_id, ids[1]
        ))
        .unwrap();
    env.mutate(|c| queries::archive_messages(c, &ids[..1]));
    env.mutate(|c| queries::set_messages_starred(c, &ids[1..2], true));
    env.mutate(|c| queries::delete_messages(c, &ids[2..], false));
    sync_store::reconcile_folders(&mut env.db.conn().unwrap(), env.account_id, &plain).unwrap();
    let place = |id: i64| {
        env.text(&format!(
            "SELECT home.name || ' > ' || shown.name
             FROM messages m JOIN folders home ON home.id = m.remote_folder_id
             JOIN folders shown ON shown.id = m.folder_id WHERE m.id = {id}"
        ))
    };
    assert_eq!(place(ids[0]), "Inbox > Archive");
    assert_eq!(place(ids[1]), "Work > Work");
    assert_eq!(place(ids[2]), "[Gmail]/Sent Mail > [Gmail]/Trash");
    assert_eq!(env.pending(), "3");

    // Shown again: the changes reach Gmail.
    sync(&mut conn, &env).await;
    assert_eq!(env.pending(), "0");
    let on_server = |subject: &str| server.state.lock().unwrap().describe(subject);
    assert_eq!(on_server("inbox"), format!("{ALL} [R&-D Work \\Important] []"));
    assert_eq!(on_server("archived"), format!("{ALL} [Work] [\\Flagged \\Seen]"));
    assert!(on_server("sent").starts_with(TRASH));
    assert_eq!(["inbox", "archived", "sent"].map(|s| env.id(s)), ids);
    assert_eq!(env.shown("Inbox"), "to-self");
    assert_eq!(env.shown("Archive"), "archived,inbox");
}

#[tokio::test]
async fn changes_to_copies_in_several_folders_are_combined() {
    combine_copies(1000, 1000).await;
    // Even if only one copy has been found when the next changes are sent.
    combine_copies(1, 0).await;
}

/// `trashed` is added to the id of the copy to delete.
async fn combine_copies(budget: usize, trashed: i64) {
    let server = mailbox().await;
    server.state.lock().unwrap().deliver("trash-me", 6, &["\\Inbox", "Work"], &[]);
    let env = server.env();
    let mut conn = server.connect().await;
    sync(&mut conn, &env).await;
    let ids = ["inbox", "trash-me"].map(|s| env.id(s));
    let folder = |path: &str| {
        env.text(&format!("SELECT CAST(id AS TEXT) FROM folders WHERE imap_path = '{path}'"))
    };
    let (inbox, work) = (folder("INBOX"), folder("Work"));
    // As if every folder was downloaded separately: one copy in the inbox and one in Work.
    let mut sql = format!(
        "DELETE FROM messages WHERE id NOT IN ({}, {});
         DELETE FROM message_labels;
         UPDATE folders SET is_synced = 1;
         DELETE FROM folders WHERE role = 'archive';",
        ids[0], ids[1]
    );
    sql = format!(
        "UPDATE messages SET folder_id = {inbox}, remote_folder_id = {inbox}, imap_uid = id;
         {sql}
         INSERT INTO messages (id, account_id, folder_id, remote_folder_id, imap_uid,
            message_id_header, thread_id, from_name, from_addr, to_addrs, subject, snippet,
            body_text, date, created_at)
         SELECT id + 1000, account_id, {work}, {work}, id, message_id_header, thread_id, from_name,
            from_addr, to_addrs, subject, snippet, body_text, date, created_at FROM messages;"
    );
    env.db.conn().unwrap().execute_batch(&sql).unwrap();
    env.mutate(|c| queries::set_messages_read(c, &[ids[0]], true));
    env.mutate(|c| queries::set_messages_starred(c, &[ids[0] + 1000], true));
    env.mutate(|c| queries::set_messages_starred(c, &[ids[1] + 1000 - trashed], true));
    env.mutate(|c| queries::delete_messages(c, &[ids[1] + trashed], false));
    assert_eq!(env.pending(), "4");

    sync_with_budget(&mut conn, &env, budget).await;
    sync(&mut conn, &env).await;
    sync(&mut conn, &env).await;
    assert_eq!(env.pending(), "0");
    let on_server = |subject: &str| server.state.lock().unwrap().describe(subject);
    assert!(on_server("inbox").ends_with("[\\Flagged \\Seen]"));
    let trashed = on_server("trash-me");
    assert!(trashed.starts_with(TRASH) && trashed.contains("\\Flagged"), "{trashed}");
    assert_eq!(env.shown("Inbox"), "inbox,to-self");
}

#[tokio::test]
async fn archiving_waits_until_copies_are_combined() {
    let server = mailbox().await;
    let env = server.env();
    let mut conn = server.connect().await;
    sync(&mut conn, &env).await;
    let id = env.id("inbox");
    // A copy that was deleted, from when the inbox was downloaded separately.
    let sql = format!(
        "UPDATE folders SET is_synced = 1 WHERE role = 'inbox';
         INSERT INTO messages (id, account_id, folder_id, remote_folder_id, imap_uid,
            message_id_header, thread_id, from_name, from_addr, to_addrs, subject, snippet,
            body_text, date, created_at)
         SELECT id + 1000, account_id, (SELECT id FROM folders WHERE role = 'trash'),
            (SELECT id FROM folders WHERE role = 'inbox'), 1, message_id_header, thread_id,
            from_name, from_addr, to_addrs, subject, snippet, body_text, date, created_at
         FROM messages WHERE id = {id};
         INSERT INTO pending_changes (message_id, account_id, read_changed, star_changed)
         VALUES ({id} + 1000, {}, 0, 0);",
        env.account_id
    );
    env.db.conn().unwrap().execute_batch(&sql).unwrap();
    env.mutate(|c| queries::archive_messages(c, &[id]));

    sync(&mut conn, &env).await;
    sync(&mut conn, &env).await;
    assert_eq!(env.pending(), "0");
    let archived = server.state.lock().unwrap().describe("inbox");
    assert!(!archived.starts_with(TRASH) && !archived.contains("Inbox"), "{archived}");
}

#[tokio::test]
async fn a_message_with_a_refused_change_returns_to_the_inbox() {
    let server = mailbox().await;
    let env = server.env();
    let mut conn = server.connect().await;
    sync(&mut conn, &env).await;
    let id = env.id("inbox");
    env.mutate(|c| queries::set_messages_starred(c, &[id], true));
    // Still shown where it was stored before, with labels that are already right.
    env.db
        .conn()
        .unwrap()
        .execute_batch(
            "UPDATE messages SET imap_uid = NULL,
                folder_id = (SELECT id FROM folders WHERE imap_path = 'Work')
             WHERE subject = 'inbox';
             UPDATE folders SET highest_modseq = NULL, remote_exists_count = NULL;",
        )
        .unwrap();
    server.state.lock().unwrap().read_only = true;
    sync(&mut conn, &env).await;
    assert_eq!(env.pending(), "1");
    assert_eq!(env.id("inbox"), id);
    assert_eq!(env.shown("Inbox"), "inbox,to-self");
}

#[tokio::test]
async fn marking_a_thread_read_follows_labels() {
    let server = mailbox().await;
    let env = server.env();
    sync(&mut server.connect().await, &env).await;
    let work = env.folder("Work").id;
    env.mutate(|c| queries::set_thread_read(c, env.account_id, "gm-1", true, Some(work), None));
    assert_eq!(env.folder("Work").unread_count, 0);
    env.mutate(|c| queries::set_thread_read(c, env.account_id, "gm-3", true, None, Some("sent")));
    assert_eq!(env.folder("Inbox").unread_count, 0);
}

#[tokio::test]
async fn an_account_synced_folder_by_folder_is_converted() {
    let server = mailbox().await;
    let env = server.env();
    env.db
        .conn()
        .unwrap()
        .execute_batch(&format!(
            "INSERT INTO folders (id, account_id, name, imap_path, role, uid_validity, last_uid)
                VALUES (50, {0}, 'Inbox', 'INBOX', 'inbox', 3, 9);
             INSERT INTO messages (id, account_id, folder_id, remote_folder_id, imap_uid, thread_id,
                from_name, from_addr, to_addrs, subject, snippet, body_text, date, created_at)
                VALUES (1, {0}, 50, 50, 9, 't', '', '', '', 'inbox', '', '', 0, 0);",
            env.account_id
        ))
        .unwrap();
    sync(&mut server.connect().await, &env).await;
    assert_eq!(env.shown("Inbox"), "inbox,to-self");
}

struct Running {
    manager: SyncManager,
    secrets: Arc<MemoryStore>,
}

fn manager(server: &FakeGmail, env: &Env, google: GoogleClient) -> Running {
    let secrets = Arc::new(MemoryStore::default());
    let manager = SyncManager::new(
        env.db.clone(),
        env.search.clone(),
        secrets.clone(),
        server.tls.clone(),
        Some(google),
        Arc::new(|_| {}),
    );
    Running { manager, secrets }
}

#[tokio::test]
async fn background_sync_renews_tokens_and_reports_a_lost_sign_in() {
    let server = mailbox().await;
    let env = server.env();
    let (google, forms) = fake_google(|form| match form["refresh_token"].as_str() {
        "gone" => (400, r#"{"error":"invalid_grant"}"#.to_string()),
        _ => (200, r#"{"access_token":"access-2","expires_in":3600}"#.to_string()),
    })
    .await;
    let m = manager(&server, &env, google);
    m.secrets.set(&oauth_key(USER), "refresh-1").unwrap();
    server.state.lock().unwrap().accepted_token = "access-2".to_string();
    // Withdrawn before its time, so it has to be replaced.
    let stale = oauth::AccessToken {
        token: "access-1".to_string(),
        expires_in: Duration::from_secs(3600),
    };
    m.manager.inner.remember_token(env.account_id, stale);
    let state = || m.manager.statuses().first().map(|s| s.state);
    let limit = Duration::from_secs(15);

    m.manager.start(env.account_id);
    eventually("first sync", limit, || state() == Some(SyncState::Idle)).await;
    assert_eq!(env.shown("Inbox"), "inbox,to-self");
    assert_eq!(forms.lock().unwrap().len(), 1);

    // New mail is announced in All Mail.
    tokio::time::sleep(Duration::from_millis(300)).await;
    server.state.lock().unwrap().deliver("new", 9, &["\\Inbox"], &[]);
    eventually("pushed mail", limit, || env.shown("Inbox") == "inbox,new,to-self").await;

    m.manager.stop(env.account_id);
    m.manager.inner.access_tokens.lock().unwrap().clear();
    m.secrets.set(&oauth_key(USER), "gone").unwrap();
    m.manager.start(env.account_id);
    eventually("sign-in needed", limit, || state() == Some(SyncState::AuthError)).await;
    m.manager.stop(env.account_id);
}

#[tokio::test]
async fn signing_in_with_the_wrong_account_or_cancelling_changes_nothing() {
    let servers = providers::ServerSettings {
        imap_host: "localhost".to_string(),
        smtp_host: "localhost".to_string(),
        ..providers::gmail()
    };
    let server = FakeGmail::start().await;
    let env = server.env();
    let (google, _) = fake_google(|_| {
        (200, tokens("other@example.com", "https://mail.google.com/"))
    })
    .await;
    let m = manager(&server, &env, google);

    let result = m
        .manager
        .sign_in_with_google(
            Some(env.account_id),
            String::new(),
            String::new(),
            servers.clone(),
            approving_browser,
        )
        .await;
    let error = result.unwrap_err().to_string();
    assert!(error.contains("different Google account"), "{error}");
    // Nor can one be added under another address than the one that was entered.
    let result = m
        .manager
        .sign_in_with_google(
            None,
            "new@example.com".to_string(),
            String::new(),
            servers.clone(),
            approving_browser,
        )
        .await;
    let error = result.unwrap_err().to_string();
    assert!(error.contains("different Google account (other@example.com)"), "{error}");

    let waiting = m.manager.sign_in_with_google(
        None,
        "new@example.com".to_string(),
        String::new(),
        servers.clone(),
        |_| Ok(()),
    );
    let cancel = async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        m.manager.cancel_google_sign_in();
    };
    let (result, ()) = tokio::join!(waiting, cancel);
    assert!(result.unwrap_err().to_string().contains("cancelled"));

    // Cancelled while still looking up the account.
    let waiting = m.manager.sign_in_with_google(
        Some(env.account_id),
        String::new(),
        String::new(),
        servers.clone(),
        |_| Ok(()),
    );
    let cancel = async { m.manager.cancel_google_sign_in() };
    let both = async { tokio::join!(biased; waiting, cancel) };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(10), both).await.unwrap();
    assert!(result.unwrap_err().to_string().contains("cancelled"));
    assert_eq!(m.secrets.get(&oauth_key("other@example.com")).unwrap(), None);
    assert_eq!(env.text("SELECT CAST(COUNT(*) AS TEXT) FROM accounts"), "1");
}

#[tokio::test]
async fn a_sign_in_overtaken_by_cancelling_or_removal_saves_nothing() {
    let server = FakeGmail::start().await;
    let env = server.env();
    let (google, forms) =
        fake_google(|_| (200, tokens(USER, "https://mail.google.com/"))).await;
    let m = manager(&server, &env, google);
    let smtp = FakeSmtp::start(server.dir.path(), true).await;
    let servers = providers::ServerSettings {
        imap_host: "localhost".to_string(),
        imap_port: server.port,
        smtp_host: "localhost".to_string(),
        smtp_port: smtp.port,
        ..providers::gmail()
    };
    let sign_in = || {
        m.manager.sign_in_with_google(
            Some(env.account_id),
            String::new(),
            String::new(),
            servers.clone(),
            approving_browser,
        )
    };
    // Holds the sign-in back just before it is saved.
    let limit = Duration::from_secs(10);
    let approved = |n: usize| {
        let forms = forms.clone();
        async move {
            eventually("approval", limit, || forms.lock().unwrap().len() == n).await;
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    };

    let turn = m.manager.inner.foreground.lock().await;
    let cancel = async {
        approved(1).await;
        m.manager.cancel_google_sign_in();
        // The sign-in could be saved now, but cancelling came first.
        drop(turn);
    };
    let (result, ()) = tokio::join!(sign_in(), cancel);
    assert!(result.unwrap_err().to_string().contains("cancelled"));

    let turn = m.manager.inner.foreground.lock().await;
    let remove = async {
        approved(2).await;
        m.manager.remove_account(env.account_id).await.unwrap();
        drop(turn);
    };
    let (result, ()) = tokio::join!(sign_in(), remove);
    assert!(result.unwrap_err().to_string().contains("changed or removed"));
    assert_eq!(m.secrets.get(&oauth_key(USER)).unwrap(), None);
    assert_eq!(env.text("SELECT CAST(COUNT(*) AS TEXT) FROM accounts"), "0");
}

#[tokio::test]
async fn a_cached_token_is_not_used_after_the_account_is_removed() {
    let server = FakeGmail::start().await;
    let env = server.env();
    let (google, _) = fake_google(|_| (500, "{}".to_string())).await;
    let m = manager(&server, &env, google);
    let conn = env.db.conn().unwrap();
    let config = accounts::get_live_account(&conn, env.account_id).unwrap().unwrap();
    let token = oauth::AccessToken {
        token: "access-1".to_string(),
        expires_in: Duration::from_secs(3600),
    };
    m.manager.inner.remember_token(env.account_id, token);
    // Rejecting an older token doesn't matter.
    let old = MailAuth::OAuth {
        username: USER.to_string(),
        access_token: "access-0".to_string(),
    };
    m.manager.inner.forget_rejected(env.account_id, &old);
    assert!(m.manager.inner.auth(&config).await.is_ok());
    accounts::delete_account(&conn, env.account_id).unwrap();
    assert!(matches!(m.manager.inner.auth(&config).await, Err(AppError::NotFound(_))));
}

#[tokio::test]
async fn a_token_that_arrives_after_the_sign_in_changed_is_not_kept() {
    let server = FakeGmail::start().await;
    let env = server.env();
    let secrets: Arc<Mutex<Option<Arc<MemoryStore>>>> = Default::default();
    let (db, store) = (env.db.clone(), secrets.clone());
    let (google, _) = fake_google(move |form| {
        // Changed while Google is answering.
        if form["refresh_token"] == "refresh-1" {
            let store = store.lock().unwrap().clone().unwrap();
            store.set(&oauth_key(USER), "refresh-2").unwrap();
        } else {
            db.conn().unwrap().execute("DELETE FROM accounts", []).unwrap();
        }
        (200, r#"{"access_token":"late","expires_in":3600}"#.to_string())
    })
    .await;
    let m = manager(&server, &env, google);
    m.secrets.set(&oauth_key(USER), "refresh-1").unwrap();
    *secrets.lock().unwrap() = Some(m.secrets.clone());
    let config = accounts::get_live_account(&env.db.conn().unwrap(), env.account_id);
    let config = config.unwrap().unwrap();
    let inner = &m.manager.inner;

    assert!(inner.auth(&config).await.is_ok());
    assert!(inner.access_tokens.lock().unwrap().is_empty());
    assert!(matches!(inner.auth(&config).await, Err(AppError::NotFound(_))));
    assert!(inner.access_tokens.lock().unwrap().is_empty());
}

#[tokio::test]
async fn google_sign_in_adds_or_converts_an_account_and_can_send() {
    let server = mailbox().await;
    let env = server.env();
    let (google, _) =
        fake_google(|_| (200, r#"{"access_token":"expired","expires_in":3600}"#.to_string())).await;
    let m = manager(&server, &env, google);
    let smtp = FakeSmtp::start(server.dir.path(), true).await;
    let servers = providers::ServerSettings {
        imap_host: "localhost".to_string(),
        imap_port: server.port,
        smtp_host: "localhost".to_string(),
        smtp_port: smtp.port,
        ..providers::gmail()
    };
    let sign_in = |token: &str| oauth::SignIn {
        email: "Me@example.com".to_lowercase(),
        refresh_token: "refresh-1".to_string(),
        access: oauth::AccessToken {
            token: token.to_string(),
            expires_in: Duration::from_secs(3600),
        },
    };

    // An account that used an app password so far keeps its id and mail.
    env.db.conn().unwrap().execute("UPDATE accounts SET auth_type = 'password'", []).unwrap();
    m.secrets.set(&password_key(USER), "app password").unwrap();
    let current = || accounts::get_live_account(&env.db.conn().unwrap(), env.account_id).unwrap();
    let save_as = async |expected: Option<AccountConfig>, token: &str| {
        let signed_in = sign_in(token);
        let account = m
            .manager
            .test_google_account(&signed_in, "Me", servers.clone())
            .await?;
        m.manager.save_google_account(expected, account, signed_in).await
    };
    let save = async |token: &str| save_as(current(), token).await;
    assert!(matches!(save("wrong").await, Err(AppError::Auth(_))));
    assert_eq!(m.secrets.get(&oauth_key(USER)).unwrap(), None);
    // Adding an account never changes one that exists.
    let error = save_as(None, "access-1").await.unwrap_err().to_string();
    assert!(error.contains("already been added"), "{error}");
    assert_eq!(current().unwrap().auth_type, "password");
    assert_eq!(m.secrets.get(&oauth_key(USER)).unwrap(), None);
    assert_eq!(m.secrets.get(&password_key(USER)).unwrap().unwrap(), "app password");
    // Nor does an account move to another server, with changes meant for the old one.
    for (imap, smtp) in [("localhost", "elsewhere"), ("elsewhere", "localhost")] {
        let mut other = servers.clone();
        (other.imap_host, other.smtp_host) = (imap.to_string(), smtp.to_string());
        let browser = |_: &str| panic!("opened the browser");
        let sign_in = m.manager.sign_in_with_google(Some(env.account_id), String::new(), String::new(), other, browser);
        let error = sign_in.await.unwrap_err().to_string();
        assert!(error.contains("different mail server"), "{error}");
    }
    // If the account can't be changed, it keeps its working sign-in.
    let fail_updates = |fail: bool| {
        let sql = match fail {
            true => {
                "CREATE TRIGGER fail BEFORE UPDATE OF auth_type ON accounts
                 BEGIN SELECT RAISE(ABORT, 'disk full'); END"
            }
            false => "DROP TRIGGER fail",
        };
        env.db.conn().unwrap().execute_batch(sql).unwrap();
    };
    fail_updates(true);
    assert!(save("access-1").await.unwrap_err().to_string().contains("disk full"));
    assert_eq!(m.secrets.get(&oauth_key(USER)).unwrap(), None);
    assert_eq!(m.secrets.get(&password_key(USER)).unwrap().unwrap(), "app password");
    fail_updates(false);
    // Stopping the app while saving leaves a sign-in for the old and the new state.
    m.secrets.set("old", "1").unwrap();
    let saved = m.manager.inner.replace_secret("new", "2", "old", || {
        Ok((m.secrets.get("old")?, m.secrets.get("new")?))
    });
    assert_eq!(saved.unwrap(), (Some("1".to_string()), Some("2".to_string())));
    assert_eq!(m.secrets.get("old").unwrap(), None);
    assert_eq!(save("access-1").await.unwrap(), env.account_id);
    assert_eq!(env.text("SELECT auth_type FROM accounts"), OAUTH);
    assert_eq!(m.secrets.get(&oauth_key(USER)).unwrap().unwrap(), "refresh-1");
    assert_eq!(m.secrets.get(&password_key(USER)).unwrap(), None);

    let draft = env.draft("sam@example.com", "hi", None);
    assert_eq!(m.manager.send_draft(draft, false).await.unwrap(), SendOutcome::Sent);
    assert_eq!(smtp.received.lock().unwrap().len(), 1);

    // A token the outgoing server refuses is a sign-in problem, and the draft stays.
    m.manager.inner.access_tokens.lock().unwrap().clear();
    let draft = env.draft("sam@example.com", "again", None);
    let error = m.manager.send_draft(draft, false).await.unwrap_err();
    assert!(matches!(error, AppError::Auth(_)), "{error}");
    assert!(queries::get_draft(&env.db.conn().unwrap(), draft).is_ok());

    // Without Google, the account can go back to a password.
    let config = accounts::get_live_account(&env.db.conn().unwrap(), env.account_id);
    let config = config.unwrap().unwrap();
    fail_updates(true);
    let failed = m.manager.replace_password(config.clone(), "secret".to_string()).await;
    assert!(failed.unwrap_err().to_string().contains("disk full"));
    assert_eq!(m.secrets.get(&oauth_key(USER)).unwrap().unwrap(), "refresh-1");
    assert_eq!(m.secrets.get(&password_key(USER)).unwrap(), None);
    fail_updates(false);
    m.manager.replace_password(config, "secret".to_string()).await.unwrap();
    assert_eq!(env.text("SELECT auth_type FROM accounts"), "password");
    assert_eq!(m.secrets.get(&oauth_key(USER)).unwrap(), None);
    m.manager.remove_account(env.account_id).await.unwrap();

    // Signing in again creates the account.
    assert!(save_as(None, "access-1").await.unwrap() > 0);
    assert_eq!(env.text("SELECT display_name FROM accounts"), "Me");
    m.manager.stop(env.account_id);
}

#[tokio::test]
async fn replaced_drafts_do_not_pile_up_in_gmail() {
    let server = FakeGmail::start().await;
    let env = server.env();
    let mut conn = server.connect().await;
    let stored = |folder: &str| {
        let state = server.state.lock().unwrap();
        sorted(state.messages.iter().filter(|m| m.folder == folder).map(|m| {
            m.raw.lines().find_map(|l| l.strip_prefix("Subject: ")).unwrap().to_string()
        }))
    };
    let id = env.write_draft("plan", "one");
    sync(&mut conn, &env).await;
    env.write_draft("plan", "two");
    sync(&mut conn, &env).await;
    assert_eq!(env.drafts(), "plan: two");
    assert_eq!((stored(DRAFTS).as_str(), stored(TRASH).as_str()), ("plan", ""));

    // Refused changes stay here, and are tried again only a few times.
    server.state.lock().unwrap().read_only = true;
    env.write_draft("plan", "three");
    for _ in 0..7 {
        sync(&mut conn, &env).await;
    }
    assert_eq!(env.drafts(), "plan: three!");
    assert_eq!(env.text("SELECT CAST(upload_attempts AS TEXT) FROM drafts"), "5");
    server.state.lock().unwrap().read_only = false;
    env.write_draft("plan", "four");
    sync(&mut conn, &env).await;
    assert_eq!(env.drafts(), "plan: four");

    env.discard_draft(id);
    sync(&mut conn, &env).await;
    assert_eq!((stored(DRAFTS).as_str(), stored(TRASH).as_str()), ("", ""));
    assert_eq!((env.drafts().as_str(), env.shown("Trash").as_str()), ("", ""));

    // Without knowing the new UID, nothing in the trash is deleted, not even the only message
    // with the same Message-ID: it could be another version.
    server.state.lock().unwrap().hides_new_uids = true;
    let id = env.write_draft("plan", "one");
    sync(&mut conn, &env).await;
    env.discard_draft(id);
    sync(&mut conn, &env).await;
    assert_eq!((stored(DRAFTS).as_str(), stored(TRASH).as_str()), ("", "plan"));
    server.state.lock().unwrap().hides_new_uids = false;
    // The same if an earlier attempt had already moved it.
    let id = env.write_draft("other", "one");
    sync(&mut conn, &env).await;
    env.discard_draft(id);
    server.state.lock().unwrap().find("other").folder = TRASH.to_string();
    sync(&mut conn, &env).await;
    assert_eq!((stored(DRAFTS).as_str(), stored(TRASH).as_str()), ("", "other,plan"));
    assert_eq!(env.text("SELECT CAST(COUNT(*) AS TEXT) FROM pending_expunges"), "0");

    // Without the trash, old versions couldn't be deleted, so nothing is uploaded.
    // Deleting waits too.
    let id = env.write_draft("old", "one");
    sync(&mut conn, &env).await;
    env.discard_draft(id);
    env.write_draft("local", "one");
    let show_trash = |shown: bool| {
        env.db.conn().unwrap()
            .execute("UPDATE folders SET exists_remote = ?1 WHERE role = 'trash'", [shown])
            .unwrap();
    };
    show_trash(false);
    assert!(!drafts::push(&mut conn, &env.db, env.account_id, true).await.unwrap());
    push::push_changes(&mut conn, &env.db, env.account_id, true).await.unwrap();
    assert_eq!((stored(DRAFTS).as_str(), env.drafts().as_str()), ("old", "local: one!"));
    show_trash(true);
    push::push_changes(&mut conn, &env.db, env.account_id, true).await.unwrap();
    assert_eq!((stored(DRAFTS).as_str(), stored(TRASH).as_str()), ("", "other,plan"));
}

#[tokio::test]
async fn drafts_that_cannot_be_downloaded_do_not_hold_up_others() {
    let server = FakeGmail::start().await;
    let env = server.env();
    let mut conn = server.connect().await;
    sync(&mut conn, &env).await;
    {
        let mut state = server.state.lock().unwrap();
        for subject in ["oldest", "old", "broken", "large"] {
            state.deliver(subject, 1, &["\\Draft"], &["\\Draft"]);
            state.find(subject).folder = DRAFTS.to_string();
        }
        state.corrupt = Some("broken".to_string());
        state.huge = Some("large".to_string());
    }
    // Two at a time. The large one counts only once, the broken one never.
    for (expected, more) in [("old", true), ("old,oldest", false), ("old,oldest", false)] {
        let pulled = drafts::pull(&mut conn, &env.db, env.account_id, 2, Arc::default())
            .await
            .unwrap();
        let drafts = queries::list_drafts(&env.db.conn().unwrap(), None).unwrap();
        assert_eq!(sorted(drafts.into_iter().map(|d| d.subject)), expected);
        assert_eq!(pulled.more, more);
    }
    assert_eq!(env.text("SELECT CAST(COUNT(*) AS TEXT) FROM unusable_drafts"), "1");
    server.state.lock().unwrap().corrupt = None;
    sync(&mut conn, &env).await;
    assert_eq!(env.text("SELECT CAST(COUNT(*) AS TEXT) FROM drafts"), "3");
}
