//! Turns raw RFC 5322 bytes into the fields Acutis stores.

use mail_parser::decoders::base64::base64_decode;
use mail_parser::decoders::quoted_printable::quoted_printable_decode;
use mail_parser::{
    Address, Encoding, HeaderValue, Message, MessagePart, MimeHeaders, PartType,
};

use super::compose::{render_html, UPLOAD_HEADER};
use super::mime_guard::{prepare, Prepared, HEADERS_ONLY};
use crate::db::draft_files::DraftFile;
use crate::error::{AppError, AppResult};

const SNIPPET_CHARS: usize = 140;
const DAY: i64 = 86_400;
const TOO_COMPLEX: &str = "This message is too complex to show safely.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedAttachment {
    /// Position in the parsed message's attachment list; used to find the bytes again later.
    pub part_index: i64,
    pub filename: String,
    pub content_type: String,
    pub size_bytes: i64,
    pub content_id: Option<String>,
    pub is_inline: bool,
}

#[derive(Debug, Clone, Default)]
pub struct ParsedMessage {
    pub message_id: Option<String>,
    pub in_reply_to: Option<String>,
    /// Oldest first, as in the `References` header.
    pub references: Vec<String>,
    pub from_name: String,
    pub from_addr: String,
    pub to_addrs: String,
    pub cc_addrs: String,
    /// Where replies should go, if different from the sender.
    pub reply_to: String,
    pub subject: String,
    pub snippet: String,
    pub body_text: String,
    pub body_html: Option<String>,
    pub date: i64,
    pub attachments: Vec<ParsedAttachment>,
}

impl ParsedMessage {
    pub fn has_attachments(&self) -> bool {
        self.attachments.iter().any(|a| !a.is_inline)
    }
}

/// `internal_date` is when the server received the message.
pub fn parse_message(raw: &[u8], internal_date: Option<i64>) -> ParsedMessage {
    let now = chrono::Utc::now().timestamp();
    let mail = prepare(raw);
    let Some(msg) = mail.parse() else {
        return ParsedMessage {
            subject: "(Unreadable message)".to_string(),
            date: internal_date.unwrap_or(now),
            ..ParsedMessage::default()
        };
    };

    let (from_name, from_addr) = msg
        .from()
        .and_then(|a| a.first())
        .map(|a| {
            (
                clean(a.name.as_deref().unwrap_or("")),
                clean(a.address.as_deref().unwrap_or("")),
            )
        })
        .unwrap_or_default();

    let body_text = if mail.is_too_complex {
        TOO_COMPLEX.to_string()
    } else {
        let text = msg.body_text(0).map(|t| t.replace("\r\n", "\n")).unwrap_or_default();
        mail.restore_text(text)
    };
    // mail-parser synthesizes HTML from plain text; only keep HTML the sender actually wrote.
    let body_html = msg
        .html_bodies()
        .find_map(|p| match &p.body {
            PartType::Html(html) => Some(mail.restore_text(html.to_string())),
            _ => None,
        });

    ParsedMessage {
        message_id: msg.message_id().and_then(normalize_id),
        in_reply_to: ids(msg.in_reply_to()).pop(),
        references: ids(msg.references()),
        from_name,
        from_addr,
        to_addrs: format_addresses(msg.to()),
        cc_addrs: format_addresses(msg.cc()),
        reply_to: format_addresses(msg.reply_to()),
        subject: clean(msg.subject().unwrap_or("")),
        snippet: snippet(&body_text),
        body_text,
        body_html,
        date: effective_date(msg.date().map(|d| d.to_timestamp()), internal_date, now),
        attachments: attachments(&mail, &msg),
    }
}

/// A message from the drafts folder, as the composer shows it.
#[derive(Default)]
pub struct ParsedDraft {
    /// Set if this is exactly what Acutis uploaded, see `UPLOAD_HEADER`.
    pub upload_id: Option<String>,
    pub in_reply_to: Option<String>,
    pub references: Vec<String>,
    pub to_addrs: String,
    pub cc_addrs: String,
    pub bcc_addrs: String,
    pub subject: String,
    pub body_text: String,
    pub date: i64,
    /// Includes images from the text, which the composer can't show in place.
    pub files: Vec<DraftFile>,
    /// The text has formatting that the composer can't show.
    pub loses_formatting: bool,
}

/// Fails if the draft can't be shown, as saving it would then lose what is in it.
pub fn parse_draft(raw: &[u8], internal_date: Option<i64>) -> AppResult<ParsedDraft> {
    let parsed = parse_message(raw, internal_date);
    let mail = prepare(raw);
    if mail.is_too_complex {
        return Err(AppError::InvalidInput("it is too complex".to_string()));
    }
    let Some(msg) = mail.parse() else {
        return Ok(ParsedDraft {
            subject: parsed.subject,
            date: parsed.date,
            ..ParsedDraft::default()
        });
    };
    // Every part, as some apps put text after an attachment.
    let mut body_text = (0..msg.text_body_count())
        .filter_map(|i| msg.body_text(i))
        .map(|t| t.replace("\r\n", "\n"))
        .collect::<Vec<_>>()
        .join("\n");
    body_text = mail.restore_text(body_text);
    // A message ends with a line break that isn't part of its text, unless a boundary follows.
    if msg.parts.len() == 1 && body_text.ends_with('\n') {
        body_text.pop();
    }
    let loses_formatting = parsed.body_html.is_some_and(|html| {
        let ours = render_html(&body_text).unwrap_or_default();
        html.trim_end().replace("\r\n", "\n") != ours && has_formatting(&html)
    });
    let files = attachments(&mail, &msg)
        .into_iter()
        .zip(msg.attachments())
        .map(|(info, part)| draft_file(&mail, &msg, info, part))
        .collect();
    Ok(ParsedDraft {
        upload_id: upload_id(&msg),
        in_reply_to: parsed.in_reply_to,
        references: parsed.references,
        to_addrs: parsed.to_addrs,
        cc_addrs: parsed.cc_addrs,
        bcc_addrs: format_addresses(msg.bcc()),
        subject: parsed.subject,
        body_text,
        date: parsed.date,
        files,
        loses_formatting,
    })
}

/// The Message-ID of an upload from here, see `UPLOAD_HEADER`.
fn upload_id(msg: &Message<'_>) -> Option<String> {
    let id = msg.message_id().and_then(normalize_id)?;
    let marker = msg.header_raw(UPLOAD_HEADER)?;
    (marker.trim() == id).then_some(id)
}

/// Recognizes an upload from here, even if the draft is too complex to be edited.
pub fn find_upload_id(raw: &[u8]) -> Option<String> {
    upload_id(&mail_parser::MessageParser::default().parse_headers(&raw[..raw.len().min(HEADERS_ONLY)])?)
}

/// Whether these are the headers of the upload with this Message-ID.
pub fn is_upload(headers: &[u8], message_id: &str) -> bool {
    prepare(headers)
        .parse()
        .is_some_and(|msg| upload_id(&msg).as_deref() == Some(message_id))
}

/// Whether HTML has more than plain paragraphs and line breaks. Anything unknown counts as
/// formatting, as an unneeded warning is better than a missing one.
fn has_formatting(html: &str) -> bool {
    const PLAIN_TAGS: &[&str] = &[
        "html", "head", "meta", "title", "style", "body", "div", "p", "span", "br", "wbr",
    ];
    const PLAIN_ATTRIBUTES: &[&str] = &[
        "class", "id", "dir", "lang", "name", "content", "http-equiv", "charset", "xmlns",
    ];
    let mut rest = html;
    while let Some((_, tag)) = rest.split_once('<') {
        if let Some(comment) = tag.strip_prefix("!--") {
            match comment.split_once("-->") {
                // Browsers let `<!-->`, `<!--->` and `--!>` end a comment too.
                Some((text, after))
                    if !comment.starts_with('>')
                        && !comment.starts_with("->")
                        && !text.contains("--!>") =>
                {
                    rest = after;
                    continue;
                }
                _ => return true,
            }
        }
        if !tag.starts_with(|c: char| c.is_ascii_alphabetic()) {
            // The end of an element, a doctype or just a character.
            rest = tag;
            continue;
        }
        let end = tag
            .find(|c: char| c.is_ascii_whitespace() || matches!(c, '/' | '>'))
            .unwrap_or(tag.len());
        let name = tag[..end].to_ascii_lowercase();
        let (attributes, after) = read_attributes(&tag[end..]);
        rest = after;
        if !PLAIN_TAGS.contains(&name.as_str()) {
            return true;
        }
        if name == "style" {
            let (css, after) = after.split_once("</").unwrap_or((after, ""));
            if css.split(['{', '}', ';']).any(changes_look) {
                return true;
            }
            rest = after;
        }
        let is_formatted = attributes.iter().any(|(name, value)| match name.as_str() {
            "style" => value.split(';').any(changes_look),
            name => !PLAIN_ATTRIBUTES.contains(&name) && !name.starts_with("data-"),
        });
        if is_formatted {
            return true;
        }
    }
    false
}

/// Reads the attributes after a tag's name. Returns lowercase names with their values, and what
/// follows the tag.
fn read_attributes(tag: &str) -> (Vec<(String, &str)>, &str) {
    let mut attributes = Vec::new();
    let mut rest = tag;
    loop {
        rest = rest.trim_start_matches(|c: char| c.is_ascii_whitespace() || c == '/');
        if let Some(after) = rest.strip_prefix('>') {
            return (attributes, after);
        }
        if rest.is_empty() {
            return (attributes, rest);
        }
        let end = rest
            .char_indices()
            .skip(1)
            .find(|(_, c)| c.is_ascii_whitespace() || matches!(c, '/' | '>' | '='))
            .map_or(rest.len(), |(i, _)| i);
        let name = rest[..end].to_ascii_lowercase();
        rest = rest[end..].trim_start();
        let mut value = "";
        if let Some(after) = rest.strip_prefix('=') {
            let after = after.trim_start();
            (value, rest) = match after.chars().next() {
                Some(quote @ ('"' | '\'')) => after[1..].split_once(quote).unwrap_or((&after[1..], "")),
                _ => after.split_at(
                    after
                        .find(|c: char| c.is_ascii_whitespace() || c == '>')
                        .unwrap_or(after.len()),
                ),
            };
        }
        attributes.push((name, value));
    }
}

/// Whether a CSS declaration changes how text looks. Only what some apps add to all text, such as
/// rules for breaking lines, is known not to.
fn changes_look(declaration: &str) -> bool {
    const PLAIN: &[&str] = &[
        "line-break", "word-break", "word-wrap", "overflow-wrap", "white-space", "direction",
        "-webkit-line-break", "-webkit-nbsp-mode",
    ];
    let Some((property, value)) = declaration.split_once(':') else {
        return false;
    };
    let property = property.trim().to_ascii_lowercase();
    let is_spacing = property.starts_with("margin") || property.starts_with("padding");
    let is_zero = value
        .split_ascii_whitespace()
        .all(|v| v == "!important" || v.trim_end_matches(|c: char| c.is_ascii_alphabetic()) == "0");
    !(PLAIN.contains(&property.as_str()) || is_spacing && is_zero)
}

fn draft_file(
    mail: &Prepared<'_>,
    msg: &Message<'_>,
    info: ParsedAttachment,
    part: &MessagePart<'_>,
) -> DraftFile {
    let mut content_type = info.content_type;
    let charset = part.content_type().and_then(|ct| ct.attribute("charset"));
    if let Some(charset) = charset.filter(|c| part.is_text() && is_token(c)) {
        content_type = format!("{content_type}; charset={charset}");
    }
    DraftFile {
        filename: info.filename,
        content_type,
        data: mail.restore(original_bytes(msg, part)),
    }
}

/// Returns every file attached to a message, with its contents. Inline images are left out. Fails
/// if the message can't be read, as its files would then go missing unnoticed.
pub fn attached_files(raw: &[u8]) -> AppResult<Vec<DraftFile>> {
    let mail = prepare(raw);
    let msg = mail.parse().filter(|_| !mail.is_too_complex).ok_or_else(|| {
        AppError::InvalidInput("The files of this message can't be read".to_string())
    })?;
    let files = attachments(&mail, &msg)
        .into_iter()
        .zip(msg.attachments())
        .filter(|(info, _)| !info.is_inline)
        .map(|(info, part)| draft_file(&mail, &msg, info, part))
        .collect();
    Ok(files)
}

/// Returns the decoded bytes of the attachment at `part_index`.
pub fn attachment_bytes(raw: &[u8], part_index: i64) -> Option<Vec<u8>> {
    let mail = prepare(raw);
    let msg = mail.parse()?;
    let part = msg.attachment(u32::try_from(part_index).ok()?)?;
    Some(mail.restore(original_bytes(&msg, part)))
}

fn is_token(value: &str) -> bool {
    !value.is_empty()
        && value.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}

/// The file as it was attached. The parser converts text to UTF-8, so decode that again.
fn original_bytes(msg: &Message<'_>, part: &MessagePart<'_>) -> Vec<u8> {
    let encoded = msg
        .raw_message()
        .get(part.offset_body as usize..part.offset_end as usize)
        .filter(|_| part.is_text());
    encoded
        .and_then(|raw| match part.encoding {
            Encoding::None => Some(raw.to_vec()),
            Encoding::QuotedPrintable => quoted_printable_decode(raw),
            Encoding::Base64 => base64_decode(raw),
        })
        .unwrap_or_else(|| part.contents().to_vec())
}

fn attachments(mail: &Prepared<'_>, msg: &Message<'_>) -> Vec<ParsedAttachment> {
    let has_html = msg
        .html_bodies()
        .any(|p| matches!(p.body, PartType::Html(_)));
    msg.attachments()
        .enumerate()
        .map(|(idx, part)| {
            let content_type = part
                .content_type()
                .map(|ct| match ct.subtype() {
                    Some(sub) => format!("{}/{}", ct.ctype(), sub),
                    None => ct.ctype().to_string(),
                })
                .map(|name| mail.restore_text(name).to_lowercase())
                .unwrap_or_else(|| "application/octet-stream".to_string());
            let filename = part.attachment_name().map(|name| clean(&mail.restore_text(name.to_string())));
            let filename = filename.unwrap_or_else(|| {
                if content_type == "message/rfc822" {
                    "forwarded-message.eml".to_string()
                } else {
                    "attachment.bin".to_string()
                }
            });
            let content_id = part.content_id().map(str::to_string);
            let marked_attachment = part
                .content_disposition()
                .is_some_and(|d| d.is_attachment());
            ParsedAttachment {
                part_index: idx as i64,
                filename,
                size_bytes: part.contents().len() as i64,
                // Images referenced from the HTML body, not files the sender attached.
                is_inline: has_html
                    && !marked_attachment
                    && content_id.is_some()
                    && content_type.starts_with("image/"),
                content_id,
                content_type,
            }
        })
        .collect()
}

/// The `Date` header is set by the sender and can be wrong or forged, so a date later than the
/// server received the message is replaced by the time it was received.
fn effective_date(header: Option<i64>, internal: Option<i64>, now: i64) -> i64 {
    let received = internal.unwrap_or(now);
    match header {
        Some(date) if date > 0 && date <= received + DAY => date,
        _ => received,
    }
}

fn clean(raw: &str) -> String {
    raw.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .trim()
        .to_string()
}

fn snippet(body: &str) -> String {
    let mut out = String::new();
    for word in body.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
        if out.chars().count() >= SNIPPET_CHARS {
            break;
        }
    }
    out.chars().take(SNIPPET_CHARS).collect()
}

fn normalize_id(raw: &str) -> Option<String> {
    let id = raw.trim().trim_matches(['<', '>']).trim();
    (!id.is_empty()).then(|| format!("<{id}>"))
}

fn ids(value: &HeaderValue<'_>) -> Vec<String> {
    match value {
        HeaderValue::Text(t) => normalize_id(t).into_iter().collect(),
        HeaderValue::TextList(list) => list.iter().filter_map(|t| normalize_id(t)).collect(),
        _ => Vec::new(),
    }
}

/// Formats one mailbox so it can be parsed again when replying, quoting names as needed.
pub fn format_mailbox(name: &str, addr: &str) -> String {
    let name = clean(name);
    let addr = clean(addr);
    if name.is_empty() || name.eq_ignore_ascii_case(&addr) {
        return addr;
    }
    if addr.is_empty() {
        return name;
    }
    let plain = name
        .chars()
        .all(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_' | '\''));
    if plain {
        format!("{name} <{addr}>")
    } else {
        let escaped = name.replace('\\', "\\\\").replace('"', "\\\"");
        format!("\"{escaped}\" <{addr}>")
    }
}

fn format_addresses(addr: Option<&Address<'_>>) -> String {
    let Some(addr) = addr else {
        return String::new();
    };
    addr.iter()
        .filter(|a| a.address.is_some())
        .map(|a| {
            format_mailbox(
                a.name.as_deref().unwrap_or(""),
                a.address.as_deref().unwrap_or(""),
            )
        })
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    const MULTIPART: &str = concat!(
        "From: \"Rivera, Sam\" <sam@example.com>\r\n",
        "To: Pat <pat@example.com>, \"Lee, Jo\" <jo@example.com>\r\n",
        "Cc: team@example.com\r\n",
        "Subject: =?UTF-8?Q?Caf=C3=A9_plans?=\r\n",
        "Date: Tue, 03 Mar 2026 10:00:00 +0000\r\n",
        "Message-ID: <c@example.com>\r\n",
        "In-Reply-To: <b@example.com>\r\n",
        "References: <a@example.com> <b@example.com>\r\n",
        "MIME-Version: 1.0\r\n",
        "Content-Type: multipart/mixed; boundary=mix\r\n\r\n",
        "--mix\r\nContent-Type: multipart/alternative; boundary=alt\r\n\r\n",
        "--alt\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nHello   there\r\nworld\r\n",
        "--alt\r\nContent-Type: text/html; charset=utf-8\r\n\r\n<p>Hello <b>there</b></p>\r\n--alt--\r\n",
        "--mix\r\nContent-Type: image/png\r\nContent-ID: <logo>\r\nContent-Disposition: inline; filename=logo.png\r\n",
        "Content-Transfer-Encoding: base64\r\n\r\nAAEC\r\n",
        "--mix\r\nContent-Type: application/pdf\r\nContent-Disposition: attachment; filename=plan.pdf\r\n",
        "Content-Transfer-Encoding: base64\r\n\r\naGVsbG8=\r\n--mix--\r\n",
    );

    #[test]
    fn text_files_keep_their_original_bytes() {
        let part = |encoding: &str, body: &[u8]| {
            let mut raw = b"From: a@example.com\r\nContent-Type: multipart/mixed; boundary=b\r\n\r\n\
                --b\r\nContent-Type: text/plain\r\n\r\nhi\r\n--b\r\n\
                Content-Type: text/csv; charset=iso-8859-1\r\n\
                Content-Disposition: attachment; filename=a.csv\r\n"
                .to_vec();
            raw.extend_from_slice(format!("Content-Transfer-Encoding: {encoding}\r\n\r\n").as_bytes());
            raw.extend_from_slice(body);
            raw.extend_from_slice(b"\r\n--b--\r\n");
            raw
        };
        for raw in [
            part("8bit", b"caf\xe9;1\r\nx"),
            part("quoted-printable", b"caf=E9;1\r\nx"),
            part("base64", b"Y2Fm6TsxDQp4"),
        ] {
            let files = attached_files(&raw).unwrap();
            assert_eq!(files[0].data, b"caf\xe9;1\r\nx");
            assert_eq!(files[0].content_type, "text/csv; charset=iso-8859-1");
            assert_eq!(attachment_bytes(&raw, 0).unwrap(), b"caf\xe9;1\r\nx");
        }
    }

    #[test]
    fn a_draft_from_another_app_keeps_its_files_and_warns_about_formatting() {
        let d = parse_draft(MULTIPART.as_bytes(), None).unwrap();
        assert!(d.loses_formatting);
        assert_eq!(d.files.len(), parse_message(MULTIPART.as_bytes(), None).attachments.len());

        let html = |body: &str| {
            let raw = format!("Subject: x\r\nContent-Type: text/html\r\n\r\n{body}\r\n");
            parse_draft(raw.as_bytes(), None).unwrap()
        };
        let plain = html("<div dir=\"ltr\">hello<div><br></div><div>there</div></div>");
        assert!(!plain.loses_formatting);
        assert!(plain.body_text.contains("hello") && plain.body_text.contains("there"));
        for plain in [
            "<body style=\"overflow-wrap: break-word; -webkit-nbsp-mode: space; \
             line-break: after-white-space;\">hi</body>",
            "<style>p { margin: 0 }</style><p style='margin:0px; padding: 0'>hi</p>",
            "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><title>x</title></head>\
             <body><!-- <b> --><p class=a data-x='>'>1 &lt; 2 < 3<br/></p></body></html>",
        ] {
            assert!(!html(plain).loses_formatting, "{plain}");
        }
        for formatted in [
            "<div>an <B>important</B> word</div>",
            "<div STYLE=\"font-weight:bold\">important</div>",
            "<div style = \"font-weight:bold\">important</div>",
            "<style>p { color: red }</style><p>important</p>",
            "<div style='letter-spacing:0.2em'>hello</div>",
            "<div style=color:red>hello</div>",
            "<div style=\"margin: 0 0 0 40px\">hello</div>",
            "<div style=\"-webkit-text-fill-color:red\">hello</div>",
            "<div data-style=\"\" style=\"font-weight:bold\">hello</div>",
            "<div style=\"font-weight:bold\" data-style=\"\">hello</div>",
            "<div title=\">\" style=\"font-weight:bold\">hello</div>",
            "<section>hello</section>",
            "<div><!--><b>important</b></div>",
            "<div><!---><b>important</b></div>",
            "<div><!-- x --!><b>important</b><!-- --></div>",
            "<div><!-- <b>important</b></div>",
            "<p\nalign =\n\"center\">hello</p>",
            "<p align=\"center\">hello</p>",
        ] {
            assert!(html(formatted).loses_formatting, "{formatted}");
        }
    }

    #[test]
    fn parses_headers_bodies_and_attachments() {
        let m = parse_message(MULTIPART.as_bytes(), None);
        assert_eq!(m.from_name, "Rivera, Sam");
        assert_eq!(m.from_addr, "sam@example.com");
        assert_eq!(
            m.to_addrs,
            "Pat <pat@example.com>, \"Lee, Jo\" <jo@example.com>"
        );
        assert_eq!(m.cc_addrs, "team@example.com");
        assert_eq!(m.subject, "Café plans");
        assert_eq!(m.message_id.as_deref(), Some("<c@example.com>"));
        assert_eq!(m.in_reply_to.as_deref(), Some("<b@example.com>"));
        assert_eq!(m.references, ["<a@example.com>", "<b@example.com>"]);
        assert_eq!(m.snippet, "Hello there world");
        assert!(m.body_html.as_deref().unwrap().contains("<b>there</b>"));
        assert_eq!(m.date, 1_772_532_000);
        assert!(m.has_attachments());

        let pdf = m
            .attachments
            .iter()
            .find(|a| a.filename == "plan.pdf")
            .unwrap();
        assert!(!pdf.is_inline);
        assert_eq!(pdf.content_type, "application/pdf");
        assert_eq!(
            attachment_bytes(MULTIPART.as_bytes(), pdf.part_index).unwrap(),
            b"hello"
        );
        let logo = m
            .attachments
            .iter()
            .find(|a| a.filename == "logo.png")
            .unwrap();
        assert!(logo.is_inline);
    }

    #[test]
    fn plain_text_mail_has_no_html_body() {
        let m = parse_message(b"From: a@example.com\r\nSubject: x\r\n\r\nplain <b>\r\n", None);
        assert!(m.body_html.is_none());
        assert_eq!(m.body_text.trim(), "plain <b>");
        assert!(!m.has_attachments());
    }

    #[test]
    fn future_dates_fall_back_to_the_received_time() {
        let raw = b"From: a@example.com\r\nDate: Fri, 01 Jan 2100 00:00:00 +0000\r\n\r\nx";
        assert_eq!(parse_message(raw, Some(1_700_000_000)).date, 1_700_000_000);
    }

    #[test]
    fn truncated_messages_still_yield_their_text() {
        let cut = MULTIPART.find("--mix\r\nContent-Type: application").unwrap();
        let m = parse_message(&MULTIPART.as_bytes()[..cut], None);
        assert_eq!(m.snippet, "Hello there world");
    }

    #[test]
    fn garbage_does_not_panic() {
        for raw in [&b""[..], b"\0\0\0", b"\r\n\r\n", b"Content-Type: multipart/mixed\r\n\r\n"] {
            let _ = parse_message(raw, Some(1));
        }
    }
}
