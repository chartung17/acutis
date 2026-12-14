//! Phase 2: Decoupled async IMAP/SMTP sync engine and OAuth2 flow.
//!
//! Security & Reliability Requirements:
//! - **Credentials:** Store IMAP/SMTP passwords and OAuth2 tokens exclusively in the OS keychain
//!   (`keyring` crate). Never persist plaintext secrets in SQLite, JSON configs, or logs.
//! - **TLS:** Enforce implicit TLS or strict STARTTLS with full certificate verification using
//!   `rustls` + native OS root certificates (`rustls-native-certs`). Never allow plaintext fallbacks
//!   or certificate-skip flags (`danger_accept_invalid_certs`).
//! - **OAuth2 Hygiene:** Use Authorization Code Flow with PKCE, launch the login page in the
//!   user's default system browser via `security::open_in_system_browser` (never an embedded WebView),
//!   and bind the loopback redirect listener strictly to `127.0.0.1` on an ephemeral port.
//! - **Resilience:** Aggressive socket timeouts, automatic reconnect after laptop sleep / Wi-Fi
//!   handoff, IMAP `IDLE` with polling fallback, and `needs_index = 1` handoff to Tantivy.
