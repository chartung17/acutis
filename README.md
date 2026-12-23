<p align="left">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/wordmark-dark.svg" />
    <source media="(prefers-color-scheme: light)" srcset="assets/wordmark.svg" />
    <img alt="Acutis Mail" src="assets/wordmark.svg" height="56" />
  </picture>
</p>

A fast, local-first, MIT-licensed, cross-platform desktop email client built with **Tauri 2 (Rust)**, **SQLite (WAL mode)**, **Tantivy**, and **React / TypeScript / Tailwind CSS**.

[Website and downloads](https://chartung17.github.io/acutis/) · [Privacy policy](https://chartung17.github.io/acutis/privacy.html) · [Terms of service](https://chartung17.github.io/acutis/terms.html)

## Architecture

- **SQLite (WAL mode)** is the single source of truth for all relational and mutable state (`accounts`, `folders`, `messages`, `message_labels`, `attachments`, `drafts`, `is_read`, `is_starred`, `thread_id`, IMAP `UIDVALIDITY`/`MODSEQ`).
- **Tantivy** stores only immutable text (`message_id`, `account_id`, `date`, `subject`, `from`, `to`, `body`) and is never updated on read/star/folder mutations.
- **Crash-safe background indexing:** New messages are written with `needs_index = 1`. A background Tokio worker batches rows into Tantivy, commits, and flips `needs_index = 0`.
- **Two-step search:** Tantivy executes typo-tolerant fuzzy and operator queries and returns matching `message_id`s + highlighted snippets; SQLite hydrates live rows and applies mutable filters (`is:unread`, `has:attachment`, folders).

- **Live IMAP sync:** One background task per account keeps local folders matching the server, inbox and newest mail first. It uses `CONDSTORE` to skip unchanged folders, `IDLE` for new mail (polling where unsupported), and reconnects by itself after network changes or sleep.
- **Two-way changes:** Read, star, archive and delete apply locally at once and are queued for the server, surviving restarts and time offline. If the server keeps refusing a change, it is undone locally.
- **Gmail:** Each message is downloaded once, from All Mail. The inbox, Sent and label folders are views of Gmail's labels, and archiving removes the inbox label. This needs All Mail and Trash to be visible in Gmail's IMAP settings; otherwise folders are synced one by one.
- **Sending:** Drafts, including attachments, are sent over SMTP and copied to the server's Sent folder. The composer's `**bold**`, `_italic_`, lists and links become HTML; plain messages stay plain text.
- **Security:** Connections are always TLS or mandatory STARTTLS with verified certificates. Passwords and Google refresh tokens are kept only in the operating system's keychain. Google sign-in uses the system browser with PKCE.

## Development

```bash
npm install
npm run tauri dev
```

### Google sign-in

"Sign in with Google" appears for Gmail addresses only if the build has a Google OAuth client. Without one, Gmail works with an app password.

1. In the Google Cloud console, create a project and enable the Gmail API.
2. Configure the OAuth consent screen with the `https://mail.google.com/` scope and add yourself as a test user.
3. Create an OAuth client of type **Desktop app**.
4. Set `ACUTIS_GOOGLE_CLIENT_ID` and `ACUTIS_GOOGLE_CLIENT_SECRET` when building, or in the environment when starting the app.

Google signs test users out after 7 days while the app is in testing. Offering it to the public requires Google's verification, because full mail access is a restricted scope.

### Run Tests & Checks

```bash
# Rust backend tests. The IMAP integration tests start a private Dovecot server and are skipped
# if it isn't installed (Debian/Ubuntu: apt install dovecot-imapd).
cd src-tauri && cargo test

# Frontend TypeScript check & production bundle
npm run build
```

## Website

The website is plain HTML in `docs/`, published by GitHub Pages (Settings → Pages → Deploy from a branch → `main`, `/docs`). Its download buttons link to fixed file names in the latest GitHub release, and its pages describe that release (Google sign-in included), so turn Pages on only after publishing it. Update `docs/privacy.html` whenever a change affects what the app stores or sends.

## Roadmap

- **Phase 1 (Complete):** Project scaffold, SQLite WAL schema & disciplined indexes, immutable Tantivy index & crash-safe `needs_index` worker, Gmail-style fuzzy query parser, deterministic multi-account seed generator (scalable to 150k+ emails), virtualized 1-line inbox, multi-column sorting, threaded/unthreaded toggle, tabs + toggleable preview pane, sandboxed `DOMPurify` reader with remote image blocking & per-tab light/dark override, composer with local address autocomplete & auto-saved drafts, and Gmail-style keyboard shortcuts (`j`/`k`, `Enter`, `e`, `#`, `/`, `c`).
- **Phase 2 (Complete):** Account setup, keychain storage, live IMAP sync with `IDLE` and automatic reconnect, on-demand attachments, sending read/star/archive/delete changes to the server, SMTP sending, Google sign-in (OAuth2 with PKCE), and Gmail `All Mail`/label deduplication.

Drafts are stored only on this computer; server draft folders are not synced.
