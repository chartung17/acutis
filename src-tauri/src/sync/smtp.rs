//! Sends mail over SMTP, always encrypted and with certificate verification.

use std::time::Duration;

use lettre::transport::smtp::authentication::{Credentials, Mechanism};
use lettre::transport::smtp::client::{Certificate, Tls, TlsParameters};
use lettre::transport::smtp::Error as SmtpError;
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};
use rustls::pki_types::CertificateDer;

use super::imap::MailAuth;
use super::net::{Security, ServerConfig};
use crate::error::{AppError, AppResult};

const TIMEOUT: Duration = Duration::from_secs(60);
/// Servers may scan a message before accepting it.
const SEND_TIMEOUT: Duration = Duration::from_secs(3 * 60);
/// The slowest upload that isn't considered stalled.
const MIN_BYTES_PER_SEC: u64 = 32 * 1024;

pub type Transport = AsyncSmtpTransport<Tokio1Executor>;

fn error(e: SmtpError) -> AppError {
    let code = e.status().map(u16::from);
    match code {
        Some(530 | 534 | 535) => {
            AppError::Auth("the outgoing server rejected the username or password".to_string())
        }
        Some(_) => AppError::Protocol(format!("the outgoing server refused: {e}")),
        // A refused OAuth token is reported as another challenge, which lettre doesn't expect.
        None if e.is_client() && e.to_string().contains("expect a challenge") => {
            AppError::Auth("the outgoing server rejected the sign-in".to_string())
        }
        // No offered login method, for example.
        None if e.is_client() => AppError::Protocol(e.to_string()),
        None => AppError::Network(format!("outgoing server: {}", with_cause(&e))),
    }
}

fn with_cause(e: &SmtpError) -> String {
    match std::error::Error::source(e) {
        Some(cause) => format!("{e}: {cause}"),
        None => e.to_string(),
    }
}

pub fn transport(
    server: &ServerConfig,
    extra_roots: &[CertificateDer<'static>],
    auth: &MailAuth,
) -> AppResult<Transport> {
    let mut tls = TlsParameters::builder(server.host.clone());
    for root in extra_roots {
        tls = tls.add_root_certificate(Certificate::from_der(root.to_vec()).map_err(error)?);
    }
    let tls = tls.build_rustls().map_err(error)?;
    // `Required` fails instead of continuing unencrypted. lettre calls its generic builder
    // "dangerous" because it is unencrypted until `tls` is set, as it is here.
    let tls = match server.security {
        Security::Tls => Tls::Wrapper(tls),
        Security::StartTls => Tls::Required(tls),
    };
    let (username, secret, mechanisms) = match auth {
        MailAuth::Password { username, password } => {
            (username, password, vec![Mechanism::Plain, Mechanism::Login])
        }
        MailAuth::OAuth {
            username,
            access_token,
        } => (username, access_token, vec![Mechanism::Xoauth2]),
    };
    Ok(Transport::builder_dangerous(server.host.clone())
        .port(server.port)
        .tls(tls)
        .timeout(Some(TIMEOUT))
        .authentication(mechanisms)
        .credentials(Credentials::new(username.clone(), secret.clone()))
        .build())
}

/// Connects and signs in without sending anything.
pub async fn test(transport: &Transport) -> AppResult<()> {
    test_within(transport, TIMEOUT).await
}

// lettre's own timeout only covers connecting, not a server that stops responding later.
async fn test_within(transport: &Transport, limit: Duration) -> AppResult<()> {
    match tokio::time::timeout(limit, transport.test_connection()).await {
        Err(_) => Err(AppError::Network(
            "the outgoing server stopped responding".to_string(),
        )),
        Ok(Err(e)) => Err(error(e)),
        Ok(Ok(true)) => Ok(()),
        Ok(Ok(false)) => Err(AppError::Network(
            "the outgoing server closed the connection".to_string(),
        )),
    }
}

/// Returns whether the server confirmed the message. An error means it was not sent; `false`
/// means the connection failed at a point where it may have been.
pub async fn send(transport: &Transport, message: Message) -> AppResult<bool> {
    let upload = message.formatted().len() as u64 / MIN_BYTES_PER_SEC;
    send_within(transport, message, SEND_TIMEOUT + Duration::from_secs(upload)).await
}

async fn send_within(transport: &Transport, message: Message, limit: Duration) -> AppResult<bool> {
    let Ok(result) = tokio::time::timeout(limit, transport.send(message)).await else {
        tracing::warn!("the outgoing server stopped responding while sending");
        return Ok(false);
    };
    match result {
        Ok(_) => Ok(true),
        Err(e) if e.status().is_some() || e.is_client() || e.is_tls() => Err(error(e)),
        Err(e) => {
            tracing::warn!(error = %with_cause(&e), "lost the outgoing server while sending");
            Ok(false)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_server_that_stops_responding_is_given_up_on() {
        // Connections are accepted, but nothing ever answers.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let server = ServerConfig {
            host: "127.0.0.1".to_string(),
            port: listener.local_addr().unwrap().port(),
            security: Security::Tls,
        };
        let auth = MailAuth::Password {
            username: "me".to_string(),
            password: "secret".to_string(),
        };
        let transport = transport(&server, &[], &auth).unwrap();
        let limit = Duration::from_millis(200);
        let error = test_within(&transport, limit).await.unwrap_err();
        assert!(error.to_string().contains("stopped responding"), "{error}");

        let message = Message::builder()
            .from("me@example.com".parse().unwrap())
            .to("you@example.com".parse().unwrap())
            .body(String::new())
            .unwrap();
        // It may have been sent, so this must not look like a failure.
        assert!(!send_within(&transport, message, limit).await.unwrap());
    }
}
