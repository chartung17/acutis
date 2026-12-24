//! Builds outgoing messages from drafts.

use lettre::address::Envelope;
use lettre::message::header::{ContentType, HeaderName, HeaderValue};
use lettre::message::{Attachment, Mailbox, MessageBuilder, MultiPart, SinglePart};
use lettre::Message;

use crate::db::draft_files::DraftFile;
use crate::error::{AppError, AppResult};
use crate::models::Draft;

/// Nested quotes deeper than this are shown flat.
const MAX_QUOTE_DEPTH: usize = 20;

/// Marks a draft as uploaded from here, with its Message-ID as the value. Other apps may keep the
/// Message-ID when they change a draft, but not headers they don't know. So this tells whether a
/// draft on the server is still the uploaded version.
pub const UPLOAD_HEADER: &str = "X-Acutis-Upload";

/// The message being replied to.
#[derive(Debug, Default, Clone)]
pub struct ReplyContext {
    pub message_id: String,
    /// Space-separated, oldest first.
    pub references: String,
}

pub struct Outgoing {
    pub message: Message,
    /// Including angle brackets.
    pub message_id: String,
    pub bcc: Vec<String>,
}

impl Outgoing {
    /// The copy kept in the Sent folder. Unlike the message that is sent, it lists the Bcc
    /// recipients.
    pub fn sent_copy(&self) -> Vec<u8> {
        let mut raw = Vec::new();
        if !self.bcc.is_empty() {
            raw.extend_from_slice(format!("Bcc: {}\r\n", self.bcc.join(",\r\n ")).as_bytes());
        }
        raw.extend_from_slice(&self.message.formatted());
        raw
    }
}

/// Splits a recipient field on commas and semicolons outside quotes, brackets and comments.
fn split_addresses(field: &str) -> Vec<String> {
    let mut parts = vec![String::new()];
    let (mut quoted, mut escaped, mut angle) = (false, false, false);
    for c in field.chars() {
        let separator = !quoted && !angle && matches!(c, ',' | ';' | '\n');
        if separator {
            parts.push(String::new());
            continue;
        }
        match c {
            _ if escaped => escaped = false,
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            '<' if !quoted => angle = true,
            '>' if !quoted => angle = false,
            _ => {}
        }
        if let Some(last) = parts.last_mut() {
            last.push(c);
        }
    }
    parts
        .into_iter()
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .collect()
}

fn parse_recipients(field: &str) -> AppResult<Vec<Mailbox>> {
    split_addresses(field)
        .into_iter()
        .map(|part| {
            part.parse::<Mailbox>()
                .map_err(|_| AppError::InvalidInput(format!("\"{part}\" is not an email address")))
        })
        .collect()
}

/// Builds a message to send.
pub fn build(
    from_name: &str,
    from_email: &str,
    draft: &Draft,
    files: Vec<DraftFile>,
    reply: Option<&ReplyContext>,
) -> AppResult<Outgoing> {
    let address = parse_sender(from_email)?;
    // The domain of the sender's address, rather than lettre's default of this computer's name.
    let message_id = format!("<{}@{}>", uuid::Uuid::new_v4(), address.domain());
    let to = parse_recipients(&draft.to_addrs)?;
    let cc = parse_recipients(&draft.cc_addrs)?;
    let bcc = parse_recipients(&draft.bcc_addrs)?;
    if to.is_empty() && cc.is_empty() && bcc.is_empty() {
        return Err(AppError::InvalidInput("add at least one recipient".to_string()));
    }
    let bcc_addresses = bcc.iter().map(|m| m.email.to_string()).collect();
    let builder = headers(from_name, address, draft, reply, &message_id, [to, cc, bcc]);
    Ok(Outgoing {
        message: add_body(builder, draft, files)?,
        message_id,
        bcc: bcc_addresses,
    })
}

/// Builds the copy of a draft that is kept on the server. Recipients that aren't complete yet are
/// left out, as other apps couldn't read them.
pub fn build_draft(
    from_name: &str,
    from_email: &str,
    draft: &Draft,
    files: Vec<DraftFile>,
    reply: Option<&ReplyContext>,
    message_id: &str,
) -> AppResult<Vec<u8>> {
    let address = parse_sender(from_email)?;
    // Never used for sending, but lettre insists on a recipient.
    let envelope = Envelope::new(None, vec![address.clone()])
        .map_err(|e| AppError::InvalidInput(e.to_string()))?;
    let recipients = [&draft.to_addrs, &draft.cc_addrs, &draft.bcc_addrs].map(|field| {
        split_addresses(field)
            .iter()
            .filter_map(|part| part.parse::<Mailbox>().ok())
            .collect()
    });
    let builder = headers(from_name, address, draft, reply, message_id, recipients)
        .keep_bcc()
        .envelope(envelope);
    let mut message = add_body(builder, draft, files)?;
    message.headers_mut().insert_raw(HeaderValue::dangerous_new_pre_encoded(
        HeaderName::new_from_ascii_str(UPLOAD_HEADER),
        message_id.to_string(),
        message_id.to_string(),
    ));
    Ok(message.formatted())
}

fn parse_sender(email: &str) -> AppResult<lettre::Address> {
    email
        .parse()
        .map_err(|e: lettre::address::AddressError| AppError::InvalidInput(e.to_string()))
}

fn headers(
    from_name: &str,
    address: lettre::Address,
    draft: &Draft,
    reply: Option<&ReplyContext>,
    message_id: &str,
    [to, cc, bcc]: [Vec<Mailbox>; 3],
) -> MessageBuilder {
    let name = from_name.trim();
    let from = Mailbox::new((!name.is_empty()).then(|| name.to_string()), address);
    let subject: String = draft
        .subject
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let mut builder = Message::builder()
        .message_id(Some(message_id.to_string()))
        .date_now()
        .from(from)
        .subject(subject.trim());
    for m in to {
        builder = builder.to(m);
    }
    for m in cc {
        builder = builder.cc(m);
    }
    for m in bcc {
        builder = builder.bcc(m);
    }
    if let Some(reply) = reply {
        builder = builder
            .in_reply_to(reply.message_id.clone())
            .references(references(reply));
    }
    builder
}

fn add_body(builder: MessageBuilder, draft: &Draft, files: Vec<DraftFile>) -> AppResult<Message> {
    let html = render_html(&draft.body_text);
    if files.is_empty() {
        match html {
            Some(html) => {
                builder.multipart(MultiPart::alternative_plain_html(draft.body_text.clone(), html))
            }
            None => builder.singlepart(SinglePart::plain(draft.body_text.clone())),
        }
    } else {
        let mixed = MultiPart::mixed();
        let mut parts = match html {
            Some(html) => {
                mixed.multipart(MultiPart::alternative_plain_html(draft.body_text.clone(), html))
            }
            None => mixed.singlepart(SinglePart::plain(draft.body_text.clone())),
        };
        for file in files {
            parts = parts.singlepart(attachment(file));
        }
        builder.multipart(parts)
    }
    .map_err(|e| AppError::InvalidInput(e.to_string()))
}

fn attachment(file: DraftFile) -> SinglePart {
    let binary = || ContentType::parse("application/octet-stream").ok();
    let content_type = ContentType::parse(&file.content_type)
        .ok()
        // Those types can't be base64-encoded as a plain file.
        .filter(|_| !file.content_type.starts_with("multipart/"))
        .filter(|_| !file.content_type.starts_with("message/"))
        .or_else(binary)
        .unwrap_or(ContentType::TEXT_PLAIN);
    Attachment::new(file.filename).body(file.data, content_type)
}

/// The original's references plus the original itself. Very long chains keep the first and the
/// most recent ones, as RFC 5322 suggests.
fn references(reply: &ReplyContext) -> String {
    let mut ids: Vec<&str> = reply.references.split_whitespace().collect();
    ids.retain(|id| *id != reply.message_id);
    ids.push(&reply.message_id);
    if ids.len() > 21 {
        ids.drain(1..ids.len() - 20);
    }
    ids.join(" ")
}

/// Renders the composer's formatting as HTML: `**bold**`, `_italic_`, `[text](url)`, `- ` lists
/// and `> ` quotes. Returns `None` if the message uses none of it outside quoted text, so plain
/// messages stay plain.
pub fn render_html(text: &str) -> Option<String> {
    let mut html = String::new();
    let mut formatted = false;
    render_block(&text.replace("\r\n", "\n"), 0, &mut html, &mut formatted);
    formatted.then(|| format!("<!DOCTYPE html><html><body>{html}</body></html>"))
}

#[derive(Clone, Copy, PartialEq)]
enum LineKind {
    Text,
    Item,
    Quote,
}

fn line_kind(line: &str, depth: usize) -> LineKind {
    if line.starts_with('>') && depth < MAX_QUOTE_DEPTH {
        LineKind::Quote
    } else if line.starts_with("- ") {
        LineKind::Item
    } else {
        LineKind::Text
    }
}

fn render_block(text: &str, depth: usize, html: &mut String, formatted: &mut bool) {
    let lines: Vec<&str> = text.split('\n').collect();
    let mut quoted_formatting = false;
    for group in lines.chunk_by(|a, b| line_kind(a, depth) == line_kind(b, depth)) {
        match line_kind(group[0], depth) {
            LineKind::Quote => {
                let inner: Vec<&str> = group
                    .iter()
                    .map(|l| l[1..].strip_prefix(' ').unwrap_or(&l[1..]))
                    .collect();
                html.push_str(
                    "<blockquote style=\"margin:0 0 0 .8ex;border-left:1px solid #ccc;padding-left:1ex\">",
                );
                render_block(&inner.join("\n"), depth + 1, html, &mut quoted_formatting);
                html.push_str("</blockquote>");
            }
            LineKind::Item => {
                *formatted = true;
                html.push_str("<ul>");
                for line in group {
                    html.push_str("<li>");
                    render_inline(&line[2..], html, formatted);
                    html.push_str("</li>");
                }
                html.push_str("</ul>");
            }
            LineKind::Text => {
                for (i, line) in group.iter().enumerate() {
                    if i > 0 {
                        html.push_str("<br>");
                    }
                    render_inline(line, html, formatted);
                }
            }
        }
    }
}

fn escape_into(c: char, html: &mut String) {
    match c {
        '&' => html.push_str("&amp;"),
        '<' => html.push_str("&lt;"),
        '>' => html.push_str("&gt;"),
        '"' => html.push_str("&quot;"),
        c => html.push(c),
    }
}

fn escape(text: &str, html: &mut String) {
    text.chars().for_each(|c| escape_into(c, html));
}

fn render_inline(text: &str, html: &mut String, formatted: &mut bool) {
    let mut rest = text;
    let mut previous: Option<char> = None;
    while let Some(c) = rest.chars().next() {
        let at_word_start = previous.is_none_or(|p| !p.is_alphanumeric());
        let matched = match c {
            '*' => span(rest, "**").map(|(inner, after)| ("strong", inner, after)),
            '_' if at_word_start => span(rest, "_")
                .filter(|(_, after)| !after.starts_with(char::is_alphanumeric))
                .map(|(inner, after)| ("em", inner, after)),
            _ => None,
        };
        if let Some((tag, inner, after)) = matched {
            *formatted = true;
            html.push_str(&format!("<{tag}>"));
            render_inline(inner, html, formatted);
            html.push_str(&format!("</{tag}>"));
            previous = Some(c);
            rest = after;
            continue;
        }
        if let Some((label, url, after)) = (c == '[').then(|| link(rest)).flatten() {
            *formatted = true;
            html.push_str("<a href=\"");
            escape(url, html);
            html.push_str("\">");
            escape(label, html);
            html.push_str("</a>");
            previous = Some(')');
            rest = after;
            continue;
        }
        escape_into(c, html);
        previous = Some(c);
        rest = &rest[c.len_utf8()..];
    }
}

/// Matches `<mark>text<mark>` at the start, where text doesn't begin or end with a space.
fn span<'a>(text: &'a str, mark: &str) -> Option<(&'a str, &'a str)> {
    let body = text.strip_prefix(mark)?;
    let (inner, after) = body.split_once(mark)?;
    let valid = !inner.is_empty()
        && !inner.starts_with(char::is_whitespace)
        && !inner.ends_with(char::is_whitespace);
    valid.then_some((inner, after))
}

/// Matches `[label](url)` at the start. Neither part may contain another `[`, so text with many
/// of them is still read only once.
fn link(text: &str) -> Option<(&str, &str, &str)> {
    let text = text.strip_prefix('[')?;
    let (label, rest) = text.split_at(text.find(['[', ']'])?);
    let rest = rest.strip_prefix("](")?;
    let (url, rest) = rest.split_at(rest.find(['[', ')'])?);
    let after = rest.strip_prefix(')')?;
    let lower = url.to_ascii_lowercase();
    let safe = ["https://", "http://", "mailto:"]
        .iter()
        .any(|scheme| lower.len() > scheme.len() && lower.starts_with(scheme));
    (safe && !label.is_empty() && !url.contains(char::is_whitespace)).then_some((label, url, after))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::mime::{attached_files, format_mailbox, parse_draft, parse_message};

    fn draft(to: &str, body: &str) -> Draft {
        Draft {
            id: 1,
            account_id: 1,
            reply_to_message_id: None,
            mode: "new".to_string(),
            to_addrs: to.to_string(),
            cc_addrs: String::new(),
            bcc_addrs: String::new(),
            subject: "Hi\r\nBcc: evil@example.com".to_string(),
            body_html: String::new(),
            body_text: body.to_string(),
            attachments: Vec::new(),
            forward_files_from: None,
            loses_formatting: false,
            updated_at: 0,
        }
    }

    #[test]
    fn a_built_message_reads_back_as_written() {
        let to = format!(
            "{}, plain@example.com, ",
            format_mailbox("Doe, \"Jo\" Ünal", "jo@example.com")
        );
        let mut d = draft(&to, "Grüße\n\n**bold** & <b>");
        d.cc_addrs = "cc@example.com; ".to_string();
        d.bcc_addrs = "hidden@example.com".to_string();
        let reply = ReplyContext {
            message_id: "<b@example.com>".to_string(),
            references: "<a@example.com>".to_string(),
        };
        let files = vec![DraftFile {
            filename: "résumé.pdf".to_string(),
            content_type: "application/pdf".to_string(),
            data: vec![0, 159, 146, 150],
        }];
        let out = build("Me, Myself", "me@example.com", &d, files, Some(&reply)).unwrap();

        let recipients: Vec<String> =
            out.message.envelope().to().iter().map(|a| a.to_string()).collect();
        assert_eq!(
            recipients,
            ["jo@example.com", "plain@example.com", "cc@example.com", "hidden@example.com"]
        );
        let raw = out.message.formatted();
        assert!(!String::from_utf8_lossy(&raw).contains("hidden@example.com"));
        assert!(String::from_utf8_lossy(&out.sent_copy()).contains("hidden@example.com"));

        for raw in [raw, out.sent_copy()] {
            let parsed = parse_message(&raw, None);
            assert_eq!(parsed.from_name, "Me, Myself");
            assert!(parsed.to_addrs.contains("Ünal"), "{}", parsed.to_addrs);
            assert_eq!(parsed.subject, "Hi  Bcc: evil@example.com");
            assert_eq!(parsed.message_id.as_deref(), Some(out.message_id.as_str()));
            assert_eq!(parsed.in_reply_to.as_deref(), Some("<b@example.com>"));
            assert_eq!(parsed.references, ["<a@example.com>", "<b@example.com>"]);
            assert_eq!(parsed.body_text.trim_end(), "Grüße\n\n**bold** & <b>");
            let html = parsed.body_html.unwrap();
            assert!(html.contains("<strong>bold</strong> &amp; &lt;b&gt;"), "{html}");
            let files = attached_files(&raw).unwrap();
            assert_eq!(files.len(), 1);
            assert_eq!(files[0].filename, "résumé.pdf");
            assert_eq!(files[0].data, [0, 159, 146, 150]);
        }
        assert!(out.message_id.ends_with("@example.com>"));
    }

    #[test]
    fn a_draft_reads_back_as_written() {
        for body in ["", "one line", "Grüße\n\n**bold** & <b>\n", "a  \n\n\n", "\n.\nFrom x\n- item"] {
            let mut d = draft("Jo Ünal <jo@example.com>, unfinis", body);
            d.cc_addrs = "nobody".to_string();
            d.bcc_addrs = "Al <al@example.com>".to_string();
            d.subject = "Größe".to_string();
            let files = || {
                vec![DraftFile {
                    filename: "a.txt".to_string(),
                    content_type: "text/plain".to_string(),
                    data: b"file\n".to_vec(),
                }]
            };
            for files in [Vec::new(), files()] {
                let count = files.len();
                let id = "<x@example.com>";
                let raw = build_draft("Me", "me@example.com", &d, files, None, id).unwrap();
                let parsed = parse_draft(&raw, None).unwrap();
                assert_eq!(parsed.body_text, body);
                assert_eq!(parsed.to_addrs, "Jo Ünal <jo@example.com>");
                assert_eq!(parsed.cc_addrs, "");
                assert_eq!(parsed.bcc_addrs, "Al <al@example.com>");
                assert_eq!(parsed.subject, "Größe");
                assert_eq!(parsed.upload_id.as_deref(), Some(id));
                assert_eq!(parsed.in_reply_to, None);
                assert!(!parsed.loses_formatting);
                assert_eq!(parsed.files.len(), count);
                assert!(parsed.files.iter().all(|f| f.data == b"file\n"));
            }
        }
        // Nothing filled in yet.
        let empty = draft("", "");
        build_draft("", "me@example.com", &empty, Vec::new(), None, "<y@example.com>").unwrap();
    }

    #[test]
    fn bad_recipients_are_named() {
        let err = |to: &str| match build("", "me@example.com", &draft(to, ""), vec![], None) {
            Err(e) => e.to_string(),
            Ok(_) => panic!("{to} was accepted"),
        };
        assert!(err("ok@example.com, nonsense").contains("\"nonsense\""));
        assert!(err(" , ").contains("at least one recipient"));
        assert!(err("a@example.com\r\nRCPT").contains("RCPT"));
    }

    #[test]
    fn only_formatted_text_becomes_html() {
        for plain in ["hello", "snake_case_name", "2 * 3 * 4", "a ** b", "On x, y wrote:\n> **q**"] {
            assert_eq!(render_html(plain), None, "{plain}");
        }
        let html = render_html("- one\n- _two_\n[x](https://e.com/?a=1&b=2)\n> q\n>> r").unwrap();
        assert!(html.contains("<ul><li>one</li><li><em>two</em></li></ul>"), "{html}");
        assert!(html.contains("<a href=\"https://e.com/?a=1&amp;b=2\">x</a>"), "{html}");
        assert_eq!(html.matches("<blockquote").count(), 2);
        assert_eq!(render_html("[x](javascript:alert(1))"), None);
        render_html(&format!("**b** \n{} deep", ">".repeat(50_000))).unwrap();
        for unmatched in ["[", "[](", "[a]", "_a ", "**"] {
            let started = std::time::Instant::now();
            render_html(&unmatched.repeat(200_000));
            assert!(started.elapsed().as_secs() < 5, "{unmatched} is slow");
        }
    }
}
