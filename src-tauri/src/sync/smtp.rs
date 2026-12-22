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
    match transport.test_connection().await.map_err(error)? {
        true => Ok(()),
        false => Err(AppError::Network(
            "the outgoing server closed the connection".to_string(),
        )),
    }
}

/// Returns whether the server confirmed the message. An error means it was not sent; `false`
/// means the connection failed at a point where it may have been.
pub async fn send(transport: &Transport, message: Message) -> AppResult<bool> {
    match transport.send(message).await {
        Ok(_) => Ok(true),
        Err(e) if e.status().is_some() || e.is_client() || e.is_tls() => Err(error(e)),
        Err(e) => {
            tracing::warn!(error = %with_cause(&e), "lost the outgoing server while sending");
            Ok(false)
        }
    }
}
