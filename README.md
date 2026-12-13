<p align="left">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/wordmark-dark.svg" />
    <source media="(prefers-color-scheme: light)" srcset="assets/wordmark.svg" />
    <img alt="Acutis Mail" src="assets/wordmark.svg" height="56" />
  </picture>
</p>

A fast, local-first, MIT-licensed, cross-platform desktop email client built with **Tauri 2 (Rust)**, **SQLite (WAL mode)**, **Tantivy**, and **React / TypeScript / Tailwind CSS**.

## Architecture

- **SQLite (WAL mode)** is the single source of truth for all relational and mutable state (`accounts`, `folders`, `messages`, `message_labels`, `attachments`, `drafts`, `is_read`, `is_starred`, `thread_id`, IMAP `UIDVALIDITY`/`MODSEQ`).
- **Tantivy** stores only immutable text (`message_id`, `account_id`, `date`, `subject`, `from`, `to`, `body`) and is never updated on read/star/folder mutations.
- **Crash-safe background indexing:** New messages are written with `needs_index = 1`. A background Tokio worker batches rows into Tantivy, commits, and flips `needs_index = 0`.
- **Two-step search:** Tantivy executes typo-tolerant fuzzy and operator queries and returns matching `message_id`s + highlighted snippets; SQLite hydrates live rows and applies mutable filters (`is:unread`, `has:attachment`, folders).

## Development

```bash
npm install
npm run tauri dev
```

### Run Tests & Checks

```bash
# Rust backend tests (SQLite WAL, crash-safe Tantivy indexing, fuzzy search, sorting, threading)
cd src-tauri && cargo test

# Frontend TypeScript check & production bundle
npm run build
```

## Roadmap

- **Phase 1 (Complete):** Project scaffold, SQLite WAL schema & disciplined indexes, immutable Tantivy index & crash-safe `needs_index` worker, Gmail-style fuzzy query parser, deterministic multi-account seed generator (scalable to 150k+ emails), virtualized 1-line inbox, multi-column sorting, threaded/unthreaded toggle, tabs + toggleable preview pane, sandboxed `DOMPurify` reader with remote image blocking & per-tab light/dark override, composer with local address autocomplete & auto-saved drafts, and Gmail-style keyboard shortcuts (`j`/`k`, `Enter`, `e`, `#`, `/`, `c`).
- **Phase 2 (Next):** Live async IMAP/SMTP sync engine (`async-imap`, `lettre`, `mail-parser`), Gmail OAuth2 PKCE + App Password auth via OS keychain, Gmail-aware `All Mail`/label deduplication, aggressive socket timeouts, automatic reconnect after sleep/network changes, and IMAP `IDLE` with polling fallback.