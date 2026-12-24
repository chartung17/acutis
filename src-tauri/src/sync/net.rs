//! TLS-only transport with stall detection.

use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{ClientConfig, RootCertStore};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio::time::{Instant, Sleep};
use tokio_rustls::client::TlsStream;
use tokio_rustls::TlsConnector;

use super::response_guard::ResponseGuard;
use crate::error::{AppError, AppResult};

pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// Longest silence tolerated while a server owes us data.
pub const STALL_TIMEOUT: Duration = Duration::from_secs(45);
/// Most that a server may send in answer to one command, unless more was asked for.
pub const MAX_ANSWER: u64 = 64 * 1024 * 1024;

/// How the connection becomes encrypted. There is deliberately no plaintext option.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Security {
    Tls,
    StartTls,
}

impl Security {
    pub fn parse(raw: &str) -> AppResult<Self> {
        match raw {
            "tls" => Ok(Self::Tls),
            "starttls" => Ok(Self::StartTls),
            other => Err(AppError::InvalidInput(format!(
                "Unsupported connection security '{other}'"
            ))),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub host: String,
    pub port: u16,
    pub security: Security,
}

/// Trust settings shared by every connection.
#[derive(Clone)]
pub struct TlsSettings {
    pub config: Arc<ClientConfig>,
    /// Certificate authorities trusted besides the system's. Only tests use this.
    pub extra_roots: Vec<CertificateDer<'static>>,
}

impl TlsSettings {
    pub fn new(extra_roots: Vec<CertificateDer<'static>>) -> AppResult<Self> {
        Ok(Self {
            config: tls_config(&extra_roots)?,
            extra_roots,
        })
    }
}

/// Builds a verifying TLS configuration from the operating system's trusted roots.
/// `extra_roots` adds private CAs; verification itself can never be turned off.
pub fn tls_config(extra_roots: &[CertificateDer<'static>]) -> AppResult<Arc<ClientConfig>> {
    let mut roots = RootCertStore::empty();
    let native = rustls_native_certs::load_native_certs();
    roots.add_parsable_certificates(native.certs);
    for cert in extra_roots {
        roots
            .add(cert.clone())
            .map_err(|e| AppError::Network(format!("invalid CA certificate: {e}")))?;
    }
    if roots.is_empty() {
        return Err(AppError::Network(
            "no trusted root certificates were found on this system".to_string(),
        ));
    }
    let config = ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|e| AppError::Network(e.to_string()))?
    .with_root_certificates(roots)
    .with_no_client_auth();
    Ok(Arc::new(config))
}

/// Fails reads and writes that make no progress for `timeout`, so a dead connection (Wi-Fi
/// change, laptop sleep, dropped NAT entry) surfaces as an error instead of hanging forever.
/// Also limits what an IMAP server can send.
#[derive(Debug)]
pub struct Watchdog<S> {
    inner: S,
    timeout: Option<Duration>,
    read_deadline: Option<Pin<Box<Sleep>>>,
    write_deadline: Option<Pin<Box<Sleep>>>,
    responses: ResponseGuard,
    /// Bytes that may still arrive. `None` is unlimited.
    allowance: Option<u64>,
}

impl<S> Watchdog<S> {
    pub fn new(inner: S, timeout: Duration) -> Self {
        Self {
            inner,
            timeout: Some(timeout),
            read_deadline: None,
            write_deadline: None,
            responses: ResponseGuard::default(),
            allowance: Some(MAX_ANSWER),
        }
    }

    /// Lets the server send this much from now on.
    pub fn allow(&mut self, bytes: u64) {
        self.allowance = Some(bytes);
    }

    /// `None` disables stall detection, for waits where silence is normal (IDLE). Nothing the
    /// server sends is kept during those, so they aren't limited either.
    pub fn set_timeout(&mut self, timeout: Option<Duration>) {
        self.timeout = timeout;
        self.allowance = timeout.map(|_| MAX_ANSWER);
        self.read_deadline = None;
        self.write_deadline = None;
    }

    pub fn into_inner(self) -> S {
        self.inner
    }
}

fn guard<T>(
    result: Poll<io::Result<T>>,
    deadline: &mut Option<Pin<Box<Sleep>>>,
    timeout: Option<Duration>,
    cx: &mut Context<'_>,
) -> Poll<io::Result<T>> {
    if result.is_ready() {
        *deadline = None;
        return result;
    }
    let Some(timeout) = timeout else {
        return Poll::Pending;
    };
    let sleep = deadline
        .get_or_insert_with(|| Box::pin(tokio::time::sleep_until(Instant::now() + timeout)));
    if sleep.as_mut().poll(cx).is_ready() {
        *deadline = None;
        return Poll::Ready(Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "the server stopped responding",
        )));
    }
    Poll::Pending
}

impl<S: AsyncRead + Unpin> AsyncRead for Watchdog<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = &mut *self;
        let already = buf.filled().len();
        let result = Pin::new(&mut this.inner).poll_read(cx, buf);
        if matches!(result, Poll::Ready(Ok(()))) {
            let new = &buf.filled()[already..];
            if let Some(allowance) = &mut this.allowance {
                *allowance = allowance.checked_sub(new.len() as u64).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidData, "the server sent too much data")
                })?;
            }
            this.responses.check(new)?;
        }
        guard(result, &mut this.read_deadline, this.timeout, cx)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Watchdog<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = &mut *self;
        let result = Pin::new(&mut this.inner).poll_write(cx, buf);
        guard(result, &mut this.write_deadline, this.timeout, cx)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = &mut *self;
        let result = Pin::new(&mut this.inner).poll_flush(cx);
        guard(result, &mut this.write_deadline, this.timeout, cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = &mut *self;
        let result = Pin::new(&mut this.inner).poll_shutdown(cx);
        guard(result, &mut this.write_deadline, this.timeout, cx)
    }
}

async fn with_connect_timeout<T>(
    host: &str,
    fut: impl Future<Output = io::Result<T>>,
) -> AppResult<T> {
    match tokio::time::timeout(CONNECT_TIMEOUT, fut).await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(e)) => Err(AppError::Network(format!("{host}: {e}"))),
        Err(_) => Err(AppError::Network(format!("{host}: connection timed out"))),
    }
}

pub async fn connect_tcp(server: &ServerConfig) -> AppResult<TcpStream> {
    let tcp = with_connect_timeout(
        &server.host,
        TcpStream::connect((server.host.as_str(), server.port)),
    )
    .await?;
    let _ = tcp.set_nodelay(true);
    let keepalive = socket2::TcpKeepalive::new()
        .with_time(Duration::from_secs(60))
        .with_interval(Duration::from_secs(15));
    let _ = socket2::SockRef::from(&tcp).set_tcp_keepalive(&keepalive);
    Ok(tcp)
}

pub async fn upgrade_tls(
    tcp: TcpStream,
    host: &str,
    tls: &Arc<ClientConfig>,
) -> AppResult<TlsStream<TcpStream>> {
    let name = ServerName::try_from(host.to_string())
        .map_err(|_| AppError::InvalidInput(format!("'{host}' is not a valid server name")))?;
    with_connect_timeout(host, TlsConnector::from(tls.clone()).connect(name, tcp)).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn watchdog_times_out_only_on_silence() {
        let (client, mut server) = tokio::io::duplex(64);
        let mut client = Watchdog::new(client, Duration::from_millis(80));
        let mut buf = [0u8; 1];

        // Slow but steady progress outlasts the timeout.
        let writer = tokio::spawn(async move {
            for _ in 0..4 {
                tokio::time::sleep(Duration::from_millis(40)).await;
                server.write_all(b"x").await.unwrap();
            }
            server
        });
        for _ in 0..4 {
            client.read_exact(&mut buf).await.unwrap();
        }
        let _server = writer.await.unwrap();

        let err = client.read_exact(&mut buf).await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);

        client.set_timeout(None);
        let waited =
            tokio::time::timeout(Duration::from_millis(200), client.read_exact(&mut buf)).await;
        assert!(waited.is_err(), "a disabled watchdog must keep waiting");
    }

    #[tokio::test]
    async fn watchdog_limits_what_a_server_sends() {
        let (client, mut server) = tokio::io::duplex(1024);
        let mut client = Watchdog::new(client, STALL_TIMEOUT);
        server.write_all(&[b'x'; 30]).await.unwrap();
        client.allow(20);
        client.read_exact(&mut [0; 20]).await.unwrap();
        assert!(client.read_exact(&mut [0; 1]).await.is_err());
        client.set_timeout(None);
        client.read_exact(&mut [0; 9]).await.unwrap();
        server.write_all(format!("\n* 1 X {}", "(".repeat(99)).as_bytes()).await.unwrap();
        assert!(client.read_exact(&mut [0; 60]).await.is_err());
    }

    #[test]
    fn plaintext_is_not_a_security_mode() {
        assert!(Security::parse("none").is_err());
        assert!(Security::parse("").is_err());
        assert_eq!(Security::parse("tls").unwrap(), Security::Tls);
    }
}
