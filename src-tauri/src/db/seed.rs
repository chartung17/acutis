use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};
use rusqlite::{params, Connection, TransactionBehavior};

use crate::error::AppResult;

const SENDERS: &[(&str, &str)] = &[
    ("Elena Rostova", "elena.rostova@linear.app"),
    ("Marcus Vance", "mvance@stripe.com"),
    ("Priya Nair", "priya.nair@acutis.dev"),
    ("GitHub", "notifications@github.com"),
    ("Hannah Lindqvist", "hannah@fastmail.com"),
    ("David Kim", "dkim@cloudflare.com"),
    ("Sarah Jenkins", "sarah.jenkins@vercel.com"),
    ("AWS Billing", "no-reply@amazonaws.com"),
    ("Lucas Meyer", "lucas.meyer@rust-lang.org"),
    ("Substack Weekly", "digest@substack.com"),
    ("Amara Okafor", "amara@figma.com"),
    ("Tomás Herrera", "tomas@postgres.org"),
    ("Claire Dubois", "claire.dubois@acutis.dev"),
    ("Delta Air Lines", "receipts@delta.com"),
    ("Owen Gallagher", "owen@tailscale.com"),
    ("Mei-Ling Zhou", "meiling@anthropic.com"),
];

const SUBJECT_TOPICS: &[(&str, &str)] = &[
    (
        "Q4 Infrastructure Cost Review & WAL Tuning",
        "We reviewed the SQLite WAL checkpoint latency across 150,000 indexed rows and cut p99 query times below 4ms. Can we align on the release checklist before Friday?",
    ),
    (
        "Re: Tantivy fuzzy search tokenization edge cases",
        "Testing Levenshtein edit distance 1 and 2 on hyphenated email addresses and compound identifiers worked cleanly. Attached the benchmark CSV from yesterday's run.",
    ),
    (
        "Invoice #INV-2026-4192 — December Cloud Services",
        "Your monthly statement is ready for review. Total balance due: $148.50. Auto-pay is scheduled for December 28, 2026.",
    ),
    (
        "[acutis/mail] PR #142: Fix IMAP IDLE reconnect after laptop sleep",
        "Merged cleanly after verifying aggressive 15s socket read timeouts and automatic polling fallback on Wi-Fi handoff. Zero UI freezes observed.",
    ),
    (
        "Flight Confirmation: SFO -> NYC (DL408)",
        "Thank you for flying with us. Your boarding pass and seat assignment (14A) are confirmed. Check-in opens 24 hours prior to departure.",
    ),
    (
        "Design Review: Compact 1-line inbox density & dark mode",
        "Updated the row height to 34px with crisp hairline dividers and a per-tab light/dark override for stubborn HTML newsletters.",
    ),
    (
        "Weekly Rust & Systems Engineering Digest #214",
        "Inside this issue: zero-copy MIME parsing with mail-parser, building local-first desktop apps with Tauri 2, and why WAL mode shines for desktop clients.",
    ),
    (
        "Security Alert: New OAuth2 token issued for Gmail IMAP",
        "A new OAuth2 PKCE session was authorized from your workstation. If this was you, no action is required.",
    ),
    (
        "Lunch catchup next Tuesday?",
        "Hey Alex, are you free around 12:30 next Tuesday near South Park? Would love to hear how the local-first email client is coming along.",
    ),
    (
        "Architecture Proposal: Two-step Tantivy + SQLite search",
        "Keeping Tantivy strictly immutable eliminates index write amplification whenever users star, archive, or mark emails read.",
    ),
];

const ATTACHMENTS: &[(&str, &str, i64)] = &[
    ("Q4-Benchmarks.pdf", "application/pdf", 482_120),
    ("schema-diagram.png", "image/png", 194_510),
    ("invoice-2026-12.pdf", "application/pdf", 86_400),
    ("flamegraph.svg", "image/svg+xml", 312_900),
    ("notes.md", "text/markdown", 14_200),
];

pub struct SeedAccountFolders {
    pub account_id: i64,
    pub email: String,
    pub inbox_id: i64,
    pub archive_id: i64,
    pub sent_id: i64,
    pub trash_id: i64,
}

/// Ensures the default demo accounts and folders exist.
pub fn ensure_default_accounts(conn: &mut Connection) -> AppResult<Vec<SeedAccountFolders>> {
    let existing: i64 = conn.query_row("SELECT COUNT(*) FROM accounts WHERE is_demo = 1", [], |r| r.get(0))?;
    let now = chrono::Utc::now().timestamp();

    if existing == 0 {
        let tx = conn.transaction()?;
        let accounts_def = [
            (
                "alex.chen@gmail.com",
                "Alex Chen",
                "gmail",
                "imap.gmail.com",
                993,
                "smtp.gmail.com",
                587,
                "oauth2",
            ),
            (
                "alex@acutis.dev",
                "Alex Chen (Work)",
                "imap",
                "imap.fastmail.com",
                993,
                "smtp.fastmail.com",
                465,
                "password",
            ),
        ];

        for (email, name, provider, imap_host, imap_port, smtp_host, smtp_port, auth_type) in
            accounts_def
        {
            let added = tx.execute(
                "INSERT INTO accounts (
                    email, display_name, provider, imap_host, imap_port,
                    smtp_host, smtp_port, auth_type, is_enabled, is_demo, created_at, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 1, 1, ?9, ?9)
                 ON CONFLICT(email) DO NOTHING",
                params![email, name, provider, imap_host, imap_port, smtp_host, smtp_port, auth_type, now],
            )?;
            if added == 0 {
                // The user has a real account with this address.
                continue;
            }
            let account_id = tx.last_insert_rowid();

            let folders_def = [
                ("Inbox", "INBOX", "inbox"),
                ("Drafts", "[Gmail]/Drafts", "drafts"),
                ("Sent", "[Gmail]/Sent Mail", "sent"),
                ("Archive", "[Gmail]/All Mail", "archive"),
                ("Trash", "[Gmail]/Trash", "trash"),
            ];
            for (fname, imap_path, role) in folders_def {
                let path = if provider == "gmail" {
                    imap_path.to_string()
                } else {
                    fname.to_string()
                };
                tx.execute(
                    "INSERT INTO folders (account_id, name, imap_path, role, uid_validity, last_uid, synced_at)
                     VALUES (?1, ?2, ?3, ?4, 1001, 0, ?5)",
                    params![account_id, fname, path, role, now],
                )?;
            }
        }
        tx.commit()?;
    }

    let mut stmt = conn.prepare("SELECT id, email FROM accounts WHERE is_demo = 1 ORDER BY id ASC")?;
    let accounts: Vec<(i64, String)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<Vec<_>, _>>()?;

    let mut result = Vec::new();
    for (aid, email) in accounts {
        let get_folder = |role: &str| -> AppResult<i64> {
            Ok(conn.query_row(
                "SELECT id FROM folders WHERE account_id = ?1 AND role = ?2 LIMIT 1",
                params![aid, role],
                |r| r.get(0),
            )?)
        };
        result.push(SeedAccountFolders {
            account_id: aid,
            email,
            inbox_id: get_folder("inbox")?,
            archive_id: get_folder("archive")?,
            sent_id: get_folder("sent")?,
            trash_id: get_folder("trash")?,
        });
    }

    Ok(result)
}

/// Seeds `count` realistic emails (including multi-message threads, rich HTML newsletters with
/// remote images, and attachments) into SQLite with `needs_index = 1`.
pub fn seed_messages(conn: &mut Connection, count: usize) -> AppResult<usize> {
    let accounts = ensure_default_accounts(conn)?;
    if accounts.is_empty() || count == 0 {
        return Ok(0);
    }

    // Taken before reading the last id, so a sync can't use the same ids meanwhile.
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // Ids of deleted messages may still be queued for removal from the search index.
    let existing_max: i64 = tx.query_row(
        "SELECT MAX((SELECT COALESCE(MAX(id), 0) FROM messages), last_id) FROM message_id_seq",
        [],
        |r| r.get(0),
    )?;
    let now = chrono::Utc::now().timestamp();
    let mut rng = StdRng::seed_from_u64(42 + existing_max as u64);

    {
        let mut insert_msg = tx.prepare_cached(
            "INSERT INTO messages (
                account_id, folder_id, imap_uid, message_id_header, in_reply_to, references_header,
                thread_id, from_name, from_addr, to_addrs, cc_addrs, subject, snippet,
                body_text, body_html, date, size_bytes, is_read, is_starred, is_deleted,
                has_attachments, needs_index, created_at, id
             ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6,
                ?7, ?8, ?9, ?10, ?11, ?12, ?13,
                ?14, ?15, ?16, ?17, ?18, ?19, 0,
                ?20, 1, ?21, ?22
             )",
        )?;

        let mut insert_att = tx.prepare_cached(
            "INSERT INTO attachments (message_id, filename, content_type, size_bytes, is_inline)
             VALUES (?1, ?2, ?3, ?4, 0)",
        )?;

        let mut created = 0usize;
        let mut seq = existing_max + 1;

        while created < count {
            let acc_idx = rng.gen_range(0..accounts.len());
            let SeedAccountFolders {
                account_id,
                email: ref account_email,
                inbox_id,
                archive_id,
                sent_id,
                trash_id,
            } = accounts[acc_idx];

            let roll: u8 = rng.gen_range(0..100);
            let folder_id = if roll < 68 {
                inbox_id
            } else if roll < 86 {
                archive_id
            } else if roll < 95 {
                sent_id
            } else {
                trash_id
            };

            let (topic_subject, topic_body) = SUBJECT_TOPICS[rng.gen_range(0..SUBJECT_TOPICS.len())];
            // Create threads of 1..=4 messages (about 35% of batches are multi-message threads)
            let thread_len = if rng.gen_bool(0.35) {
                rng.gen_range(2..=4).min(count - created)
            } else {
                1
            };

            let thread_id = format!("thr-{account_id}-{seq}");
            let base_age_secs = rng.gen_range(300..(60 * 60 * 24 * 365 * 2)); // up to 2 years
            let base_ts = now - base_age_secs;
            let is_newsletter =
                topic_subject.contains("Digest") || topic_subject.contains("Invoice");

            let mut prev_msg_id_hdr: Option<String> = None;

            for step in 0..thread_len {
                let (from_name, from_addr) = if folder_id == sent_id || (step > 0 && step % 2 == 1)
                {
                    ("Alex Chen", account_email.as_str())
                } else {
                    SENDERS[rng.gen_range(0..SENDERS.len())]
                };

                let subject = if step == 0 || topic_subject.starts_with("Re:") {
                    format!("{topic_subject} [#{seq}]")
                } else {
                    format!("Re: {topic_subject} [#{seq}]")
                };

                let msg_date = base_ts + (step as i64) * rng.gen_range(1800..28800);
                let msg_id_hdr = format!("<msg-{account_id}-{seq}-{step}@acutis.local>");

                let body_text = if step == 0 {
                    format!(
                        "Hi Alex,\n\n{topic_body}\n\nReference ticket: ACUTIS-{seq}.\n\nBest,\n{from_name}"
                    )
                } else {
                    format!(
                        "Sounds good — following up on message #{step} in this thread.\n\n{topic_body}\n\nThanks,\n{from_name}"
                    )
                };

                let snippet: String = body_text
                    .replace('\n', " ")
                    .chars()
                    .take(140)
                    .collect();

                // Include rich HTML with an external image on newsletters/invoices (and ~20% of emails)
                // so remote-image blocking and per-tab light/dark override can be tested immediately.
                let body_html = if is_newsletter || seq % 5 == 0 {
                    Some(format!(
                        r#"<div style="font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', sans-serif; max-width: 640px; padding: 20px; background: #ffffff; color: #111827; border: 1px solid #e5e7eb; border-radius: 8px;">
  <img src="https://picsum.photos/seed/acutis{seq}/600/160" alt="Newsletter banner" style="width: 100%; border-radius: 6px; margin-bottom: 16px;" />
  <h2 style="margin: 0 0 12px 0; font-size: 18px; color: #0f172a;">{subject}</h2>
  <p style="line-height: 1.6; margin: 0 0 12px 0;">{topic_body}</p>
  <p style="line-height: 1.6; color: #475569; font-size: 13px;">Reference: <strong>ACUTIS-{seq}</strong> · Sent by {from_name} ({from_addr})</p>
  <hr style="border: 0; border-top: 1px solid #e2e8f0; margin: 16px 0;" />
  <p style="font-size: 12px; color: #64748b;">Acutis Mail sample HTML email — notice remote images are blocked until clicked, and you can toggle light/dark per tab.</p>
</div>"#
                    ))
                } else {
                    None
                };

                let has_attachments = rng.gen_bool(0.18);
                // Recent emails more likely to be unread
                let is_read = if folder_id == sent_id || folder_id == archive_id {
                    true
                } else if created < 25 {
                    rng.gen_bool(0.55)
                } else {
                    rng.gen_bool(0.88)
                };
                let is_starred = rng.gen_bool(0.06);
                let size_bytes = (body_text.len()
                    + body_html.as_ref().map(|h| h.len()).unwrap_or(0)
                    + if has_attachments { 180_000 } else { 1_200 })
                    as i64;

                insert_msg.execute(params![
                    account_id,
                    folder_id,
                    seq,
                    msg_id_hdr,
                    prev_msg_id_hdr,
                    prev_msg_id_hdr,
                    thread_id,
                    from_name,
                    from_addr,
                    account_email,
                    if step > 0 { "team@acutis.dev" } else { "" },
                    subject,
                    snippet,
                    body_text,
                    body_html,
                    msg_date,
                    size_bytes,
                    if is_read { 1i64 } else { 0i64 },
                    if is_starred { 1i64 } else { 0i64 },
                    if has_attachments { 1i64 } else { 0i64 },
                    now,
                    seq
                ])?;

                let inserted_id = seq;
                if has_attachments {
                    let (fname, ctype, fsize) = ATTACHMENTS[rng.gen_range(0..ATTACHMENTS.len())];
                    insert_att.execute(params![inserted_id, fname, ctype, fsize])?;
                }

                prev_msg_id_hdr = Some(msg_id_hdr);
                created += 1;
                seq += 1;
            }
        }
    }
    tx.execute(
        "UPDATE message_id_seq SET last_id = MAX(last_id, (SELECT COALESCE(MAX(id), 0) FROM messages))",
        [],
    )?;
    tx.commit()?;
    Ok(count)
}
