//! Thin IMAP session wrapper: secure connect, login, and the commands the sync engine needs.

use std::sync::Arc;

use async_imap::imap_proto::{
    AttributeValue, MailboxDatum, NameAttribute, Response, ResponseCode, Status,
};
use async_imap::types::Mailbox;
use async_imap::{Authenticator, Client};
use rustls::ClientConfig;
use tokio::net::TcpStream;
use tokio_rustls::client::TlsStream;

use super::folders::RemoteMailbox;
use super::net::{self, Security, ServerConfig, Watchdog, STALL_TIMEOUT};
use crate::error::{AppError, AppResult};

pub type Session = async_imap::Session<Watchdog<TlsStream<TcpStream>>>;

/// Deliberately has no `Debug`, so credentials can't end up in logs.
pub enum ImapAuth {
    Password { username: String, password: String },
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Capabilities {
    pub condstore: bool,
    pub idle: bool,
    pub list_special_use: bool,
}

pub struct ImapConnection {
    /// `None` only while IDLE owns the session, or after IDLE failed.
    session: Option<Session>,
    pub caps: Capabilities,
}

/// One message from a `UID FETCH`.
#[derive(Debug, Default)]
pub struct FetchedMessage {
    pub uid: u32,
    pub size: Option<u32>,
    pub flags: Option<MessageFlags>,
    pub internal_date: Option<i64>,
    pub body: Option<Vec<u8>>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MessageFlags {
    pub seen: bool,
    pub flagged: bool,
}

struct PlainAuth {
    username: String,
    password: String,
}

impl Authenticator for PlainAuth {
    type Response = String;
    fn process(&mut self, _challenge: &[u8]) -> Self::Response {
        format!("\0{}\0{}", self.username, self.password)
    }
}

impl From<async_imap::error::Error> for AppError {
    fn from(err: async_imap::error::Error) -> Self {
        use async_imap::error::Error;
        match err {
            Error::Io(e) => AppError::Network(e.to_string()),
            Error::ConnectionLost => {
                AppError::Network("the server closed the connection".to_string())
            }
            other => AppError::Protocol(other.to_string()),
        }
    }
}

/// Rejected credentials need the user; an overloaded server only needs another try later.
fn login_error(err: async_imap::error::Error) -> AppError {
    match err {
        async_imap::error::Error::No(text) => {
            let lower = text.to_lowercase();
            let temporary = [
                "unavailable",
                "inuse",
                "in use",
                "too many",
                "try again",
                "temporar",
                "limit",
            ];
            if temporary.iter().any(|t| lower.contains(t)) {
                AppError::Network(text)
            } else {
                AppError::Auth("the server rejected the username or password".to_string())
            }
        }
        other => other.into(),
    }
}

/// Quotes an IMAP string argument.
fn quote(raw: &str) -> AppResult<String> {
    if raw.contains(['\r', '\n', '\0']) {
        return Err(AppError::InvalidInput(
            "folder names cannot contain line breaks".to_string(),
        ));
    }
    Ok(format!(
        "\"{}\"",
        raw.replace('\\', "\\\\").replace('"', "\\\"")
    ))
}

/// Formats UIDs as a compact sequence set, e.g. `1:3,7`.
pub fn uid_set(uids: &[u32]) -> String {
    let mut sorted = uids.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    let mut parts: Vec<String> = Vec::new();
    let mut iter = sorted.into_iter().peekable();
    while let Some(start) = iter.next() {
        let mut end = start;
        while iter.peek() == Some(&(end + 1)) {
            end = iter.next().unwrap_or(end);
        }
        parts.push(if start == end {
            start.to_string()
        } else {
            format!("{start}:{end}")
        });
    }
    parts.join(",")
}

async fn read_greeting<T>(client: &mut Client<T>) -> AppResult<()>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
{
    let greeting = client
        .read_response()
        .await
        .map_err(|e| AppError::Network(e.to_string()))?
        .ok_or_else(|| AppError::Network("the server closed the connection".to_string()))?;
    match greeting.parsed() {
        Response::Data {
            status: Status::Bye,
            outcome,
        } => Err(AppError::Network(
            outcome.information.as_deref().unwrap_or("server busy").to_string(),
        )),
        _ => Ok(()),
    }
}

impl ImapConnection {
    pub async fn connect(
        server: &ServerConfig,
        tls: &Arc<ClientConfig>,
        auth: &ImapAuth,
    ) -> AppResult<Self> {
        let tcp = net::connect_tcp(server).await?;
        let client = match server.security {
            Security::Tls => {
                let stream = net::upgrade_tls(tcp, &server.host, tls).await?;
                let mut client = Client::new(Watchdog::new(stream, STALL_TIMEOUT));
                read_greeting(&mut client).await?;
                client
            }
            Security::StartTls => {
                let mut plain = Client::new(Watchdog::new(tcp, STALL_TIMEOUT));
                read_greeting(&mut plain).await?;
                plain
                    .run_command_and_check_ok("STARTTLS", None)
                    .await
                    .map_err(|e| {
                        AppError::Network(format!("the server refused encryption (STARTTLS): {e}"))
                    })?;
                // Dropping the client also drops anything buffered before TLS began, so an
                // attacker can't inject plaintext responses into the encrypted session.
                let tcp = plain.into_inner().into_inner();
                let stream = net::upgrade_tls(tcp, &server.host, tls).await?;
                Client::new(Watchdog::new(stream, STALL_TIMEOUT))
            }
        };

        let mut session = match auth {
            // LOGIN can't carry non-ASCII credentials.
            ImapAuth::Password { username, password }
                if username.is_ascii() && password.is_ascii() =>
            {
                client.login(username, password).await
            }
            ImapAuth::Password { username, password } => {
                let auth = PlainAuth {
                    username: username.clone(),
                    password: password.clone(),
                };
                client.authenticate("PLAIN", auth).await
            }
        }
        .map_err(|(e, _)| login_error(e))?;

        let caps = session.capabilities().await?;
        let caps = Capabilities {
            condstore: caps.has_str("CONDSTORE") || caps.has_str("QRESYNC"),
            idle: caps.has_str("IDLE"),
            list_special_use: caps.has_str("SPECIAL-USE") && caps.has_str("LIST-EXTENDED"),
        };
        Ok(Self {
            session: Some(session),
            caps,
        })
    }

    pub fn session(&mut self) -> AppResult<&mut Session> {
        self.session
            .as_mut()
            .ok_or_else(|| AppError::Network("the connection was lost".to_string()))
    }

    pub fn take_session(&mut self) -> AppResult<Session> {
        self.session
            .take()
            .ok_or_else(|| AppError::Network("the connection was lost".to_string()))
    }

    pub fn restore_session(&mut self, session: Session) {
        self.session = Some(session);
    }

    pub async fn logout(mut self) {
        if let Ok(session) = self.session() {
            let _ = tokio::time::timeout(std::time::Duration::from_secs(5), session.logout()).await;
        }
    }

    /// Runs a command and passes every untagged response to `on_response`.
    async fn command(
        &mut self,
        command: &str,
        mut on_response: impl FnMut(&Response<'_>),
    ) -> AppResult<()> {
        let session = self.session()?;
        let id = session.run_command(command).await?;
        loop {
            let response = session
                .read_response()
                .await
                .map_err(|e| AppError::Network(e.to_string()))?
                .ok_or_else(|| AppError::Network("the server closed the connection".to_string()))?;
            match response.parsed() {
                Response::Done {
                    tag,
                    status,
                    outcome,
                } if *tag == id => {
                    if matches!(status, Status::Ok) {
                        return Ok(());
                    }
                    let text = outcome.information.as_deref().unwrap_or("command refused");
                    return Err(AppError::Protocol(text.to_string()));
                }
                Response::Data {
                    status: Status::Bye,
                    outcome,
                } => {
                    let text = outcome.information.as_deref().unwrap_or("server shutting down");
                    return Err(AppError::Network(text.to_string()));
                }
                other => on_response(other),
            }
        }
    }

    pub async fn list_mailboxes(&mut self) -> AppResult<Vec<RemoteMailbox>> {
        let command = if self.caps.list_special_use {
            "LIST \"\" \"*\" RETURN (SPECIAL-USE)"
        } else {
            "LIST \"\" \"*\""
        };
        let mut out: Vec<RemoteMailbox> = Vec::new();
        self.command(command, |r| {
            if let Response::MailboxData(MailboxDatum::List(list)) = r {
                let mut mailbox = RemoteMailbox {
                    path: list.name.to_string(),
                    delimiter: list.delimiter.as_ref().map(|d| d.to_string()),
                    selectable: true,
                    special_use: None,
                };
                for attr in &list.name_attributes {
                    match attr {
                        NameAttribute::NoSelect => mailbox.selectable = false,
                        NameAttribute::Extension(e) if e.eq_ignore_ascii_case("\\NonExistent") => {
                            mailbox.selectable = false
                        }
                        NameAttribute::All => mailbox.special_use = Some("all"),
                        NameAttribute::Archive => mailbox.special_use = Some("archive"),
                        NameAttribute::Drafts => mailbox.special_use = Some("drafts"),
                        NameAttribute::Flagged => mailbox.special_use = Some("flagged"),
                        NameAttribute::Junk => mailbox.special_use = Some("spam"),
                        NameAttribute::Sent => mailbox.special_use = Some("sent"),
                        NameAttribute::Trash => mailbox.special_use = Some("trash"),
                        _ => {}
                    }
                }
                out.push(mailbox);
            }
        })
        .await?;
        Ok(out)
    }

    pub async fn select(&mut self, path: &str) -> AppResult<Mailbox> {
        let condstore = self.caps.condstore;
        let session = self.session()?;
        Ok(if condstore {
            session.select_condstore(path).await?
        } else {
            session.select(path).await?
        })
    }

    /// UIDs of every message not marked for deletion in the selected folder.
    pub async fn live_uids(&mut self) -> AppResult<Vec<u32>> {
        let mut uids = Vec::new();
        self.command("UID SEARCH UNDELETED", |r| {
            if let Response::MailboxData(MailboxDatum::Search(found)) = r {
                uids.extend_from_slice(found);
            }
        })
        .await?;
        Ok(uids)
    }

    /// `items` is the raw fetch list, e.g. `(UID FLAGS)`.
    pub async fn uid_fetch(&mut self, set: &str, items: &str) -> AppResult<Vec<FetchedMessage>> {
        let mut out = Vec::new();
        self.command(&format!("UID FETCH {set} {items}"), |r| {
            if let Response::Fetch(_, attrs) = r {
                if let Some(message) = read_fetch(attrs) {
                    out.push(message);
                }
            }
        })
        .await?;
        Ok(out)
    }

    /// Selects a folder without affecting its state, for one-off reads.
    pub async fn examine(&mut self, path: &str) -> AppResult<Mailbox> {
        let command = format!("EXAMINE {}", quote(path)?);
        let mut mailbox = Mailbox::default();
        self.command(&command, |r| {
            if let Response::Data { outcome, .. } = r {
                if let Some(ResponseCode::UidValidity(v)) = outcome.code {
                    mailbox.uid_validity = Some(v);
                }
            }
        })
        .await?;
        Ok(mailbox)
    }
}

fn read_fetch(attrs: &[AttributeValue<'_>]) -> Option<FetchedMessage> {
    let mut message = FetchedMessage::default();
    for attr in attrs {
        match attr {
            AttributeValue::Uid(uid) => message.uid = *uid,
            AttributeValue::Rfc822Size(size) => message.size = Some(*size),
            AttributeValue::Flags(flags) => {
                message.flags = Some(MessageFlags {
                    seen: flags.iter().any(|f| f.eq_ignore_ascii_case("\\Seen")),
                    flagged: flags.iter().any(|f| f.eq_ignore_ascii_case("\\Flagged")),
                });
            }
            AttributeValue::InternalDate(date) => {
                message.internal_date =
                    chrono::DateTime::parse_from_str(date.trim(), "%d-%b-%Y %H:%M:%S %z")
                        .ok()
                        .map(|d| d.timestamp());
            }
            AttributeValue::BodySection {
                section: None,
                data: Some(data),
                ..
            } => message.body = Some(data.to_vec()),
            _ => {}
        }
    }
    // Servers may push flag updates without a UID; there is nothing to match those to.
    (message.uid != 0).then_some(message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uid_sets_are_compact() {
        assert_eq!(uid_set(&[7, 3, 1, 2, 3]), "1:3,7");
        assert_eq!(uid_set(&[5]), "5");
        assert_eq!(uid_set(&[]), "");
    }

    #[test]
    fn quoting_blocks_command_injection() {
        assert_eq!(quote(r#"a"b\c"#).unwrap(), r#""a\"b\\c""#);
        assert!(quote("a\r\nA1 DELETE INBOX").is_err());
    }

    #[test]
    fn only_real_rejections_count_as_auth_failures() {
        use async_imap::error::Error;
        assert!(matches!(
            login_error(Error::No("[AUTHENTICATIONFAILED] Invalid credentials".into())),
            AppError::Auth(_)
        ));
        assert!(matches!(
            login_error(Error::No("[ALERT] Too many simultaneous connections".into())),
            AppError::Network(_)
        ));
    }
}
