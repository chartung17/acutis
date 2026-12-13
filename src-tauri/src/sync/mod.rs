//! Phase 2: Decoupled async IMAP/SMTP sync engine and OAuth2 flow.
//!
//! Planned responsibilities:
//! - Multi-account Gmail OAuth2 (PKCE) & App Password / IMAP auth via OS keychain
//! - Gmail-aware `All Mail` & label deduplication (`X-GM-MSGID`, `X-GM-THRID`)
//! - Aggressive socket timeouts, automatic reconnect after laptop sleep / Wi-Fi handoff
//! - IMAP `IDLE` with automatic polling fallback
//! - Writes parsed messages into SQLite with `needs_index = 1` and notifies Tantivy worker
