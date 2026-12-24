//! Keeps hostile mail from using up memory, time or the stack in the MIME parser.
//!
//! The parser has no limits of its own: it follows attached messages to any depth, copies the
//! whole of an encoded attached message for each message inside it, and searches the rest of the
//! mail for every boundary. So mail is checked with one pass over its bytes first.

use std::borrow::Cow;

use mail_parser::{Message, MessageParser};
use rand::Rng;

/// Attached messages (or digests) in one mail. Each can be nested in the previous one.
const MAX_NESTED: usize = 500;
/// Bytes the parser may look at while searching for boundaries.
const MAX_SEARCH: u64 = 4_000_000_000;
/// Limits the sum of the squared lengths of headers with parameters, as the parser's work grows
/// with the square of their length.
const MAX_PARAMETER_WORK: u64 = 1 << 38;
/// How much is read of mail that is too complex: enough for its headers.
pub const HEADERS_ONLY: usize = 64 * 1024;

const TYPE: &[u8] = b"message";
/// Length of what replaces the start of that type, see `Prepared::marker`.
const MARKER: usize = 5;

/// Mail that is safe to parse.
pub struct Prepared<'a> {
    raw: Cow<'a, [u8]>,
    /// Set if types of encoded attached messages were replaced, so that they are left unopened
    /// like any other file. They now start with this, which appears nowhere else in the mail. Two
    /// hexadecimal digits follow, which tell what letters were capitals, so that it can be undone
    /// where it isn't a type but text. The length stays the same, to keep positions in the mail.
    marker: Option<[u8; MARKER]>,
    /// Only the headers can be read.
    pub is_too_complex: bool,
}

impl Prepared<'_> {
    pub fn parse(&self) -> Option<Message<'_>> {
        let parser = MessageParser::default();
        if self.is_too_complex {
            parser.parse_headers(self.raw.as_ref())
        } else {
            parser.parse(self.raw.as_ref())
        }
    }

    /// Undoes the replacements in something that was read from the mail.
    pub fn restore(&self, mut content: Vec<u8>) -> Vec<u8> {
        let Some(marker) = &self.marker else {
            return content;
        };
        let mut at = 0;
        while at + TYPE.len() <= content.len() {
            let found = &mut content[at..at + TYPE.len()];
            let capitals = found
                .strip_prefix(marker)
                .and_then(|digits| std::str::from_utf8(digits).ok())
                .and_then(|digits| u8::from_str_radix(digits, 16).ok());
            let Some(capitals) = capitals else {
                at += 1;
                continue;
            };
            for (i, (to, from)) in found.iter_mut().zip(TYPE).enumerate() {
                let is_capital = capitals >> (TYPE.len() - 1 - i) & 1 == 1;
                *to = if is_capital { from.to_ascii_uppercase() } else { *from };
            }
            at += TYPE.len();
        }
        content
    }

    pub fn restore_text(&self, text: String) -> String {
        if self.marker.is_none() {
            return text;
        }
        // Only replaces ASCII characters by others.
        String::from_utf8(self.restore(text.into_bytes())).unwrap_or_default()
    }
}

/// Finds a marker that the mail doesn't contain. It's random, as encoded parts could contain it too.
fn unused_marker(raw: &[u8]) -> Option<[u8; MARKER]> {
    (0..20)
        .map(|_| {
            let mut marker = [b'x'; MARKER];
            for byte in &mut marker[1..] {
                *byte = rand::thread_rng().gen_range(b'a'..=b'z');
            }
            marker
        })
        .find(|marker| !raw.windows(MARKER).any(|part| part.eq_ignore_ascii_case(marker)))
}

fn unopened_type(original: &[u8], marker: &[u8; MARKER]) -> Vec<u8> {
    let capitals = original
        .iter()
        .fold(0u8, |bits, b| bits << 1 | u8::from(b.is_ascii_uppercase()));
    [&marker[..], format!("{capitals:02x}").as_bytes()].concat()
}

pub fn prepare(raw: &[u8]) -> Prepared<'_> {
    let plain = |raw, is_too_complex| Prepared {
        raw: Cow::Borrowed(raw),
        marker: None,
        is_too_complex,
    };
    let too_complex = || plain(&raw[..raw.len().min(HEADERS_ONLY)], true);
    let Some(encoded_messages) = scan(raw) else {
        return too_complex();
    };
    if encoded_messages.is_empty() {
        return plain(raw, false);
    }
    let Some(marker) = unused_marker(raw) else {
        return too_complex();
    };
    let mut changed = raw.to_vec();
    for at in encoded_messages {
        let unopened = unopened_type(&raw[at..at + TYPE.len()], &marker);
        changed[at..at + TYPE.len()].copy_from_slice(&unopened);
    }
    Prepared {
        raw: Cow::Owned(changed),
        marker: Some(marker),
        is_too_complex: false,
    }
}

/// What was found since the last empty line, which may include more than one header block.
#[derive(Default)]
struct Block {
    has_type: bool,
    is_encoded: bool,
    messages: Vec<usize>,
}

/// Returns where the types of encoded attached messages are, or `None` if the mail is too
/// complex. Text that only looks like headers counts too: the parser can be made to see it as
/// headers.
fn scan(raw: &[u8]) -> Option<Vec<usize>> {
    let mut encoded_messages = Vec::new();
    let mut block = Block::default();
    let mut has_digest = false;
    let mut has_encoded_without_type = false;
    let (mut nested, mut multiparts, mut dashes) = (0, 0u64, 0u64);
    let mut longest_multipart = 0u64;
    let mut parameter_work = 0u64;
    let mut finish = |block: Block| {
        if block.is_encoded {
            has_encoded_without_type |= !block.has_type;
            encoded_messages.extend(block.messages);
        }
    };

    // Where the last header value ended. Others can start in it, which shouldn't be searched again.
    let mut value_end = 0;
    let mut line_start = 0;
    for (i, &byte) in raw.iter().enumerate() {
        match byte {
            b'-' if i > 0 && raw[i - 1] == b'-' => dashes += 1,
            b'\n' => {
                if raw[line_start..i].iter().all(|b| matches!(b, b'\r' | b'\x0c')) {
                    finish(std::mem::take(&mut block));
                }
                line_start = i + 1;
            }
            b':' => {
                let is_type = ends_with_name(&raw[..i], b"content-type");
                let is_disposition = ends_with_name(&raw[..i], b"content-disposition");
                if is_type || is_disposition {
                    let value = &raw[i + 1..end_of_value(raw, i + 1, &mut value_end)];
                    let length = value.len() as u64;
                    parameter_work = parameter_work.saturating_add(length * length);
                    if parameter_work > MAX_PARAMETER_WORK {
                        return None;
                    }
                    if is_type {
                        block.has_type = true;
                        let messages = tokens(value, TYPE);
                        let is_digest = !tokens(value, b"digest").is_empty();
                        has_digest |= is_digest;
                        nested += usize::from(is_digest || !messages.is_empty());
                        block.messages.extend(messages.iter().map(|at| i + 1 + at));
                        if !tokens(value, b"multipart").is_empty() {
                            multiparts += 1;
                            longest_multipart = longest_multipart.max(length);
                        }
                    }
                } else if ends_with_name(&raw[..i], b"content-transfer-encoding") {
                    let value = &raw[i + 1..end_of_value(raw, i + 1, &mut value_end)];
                    // Anything else might be decoded.
                    block.is_encoded |= !is_plain_encoding(value);
                }
            }
            _ => {}
        }
    }
    finish(block);

    // At each "--", the parser compares what follows with the boundary.
    let search = dashes
        .saturating_mul(longest_multipart)
        .saturating_add(raw.len() as u64)
        .saturating_mul(multiparts);
    let is_too_complex = nested > MAX_NESTED
        || multiparts > 1 && search > MAX_SEARCH
        // Messages in a digest need no type, so there is nothing to replace.
        || has_digest && has_encoded_without_type;
    (!is_too_complex).then_some(encoded_messages)
}

/// Whether a header name is at the end of `before`. The parser ignores spaces inside names.
fn ends_with_name(before: &[u8], name: &[u8]) -> bool {
    let mut found = before.iter().rev().filter(|b| !b.is_ascii_whitespace());
    name.iter().rev().all(|expected| found.next().is_some_and(|b| b.eq_ignore_ascii_case(expected)))
}

/// Where the value starting at `from` ends, with its continuation lines. `last` is the previous
/// result, which is the same for everything before it.
fn end_of_value(raw: &[u8], from: usize, last: &mut usize) -> usize {
    if from > *last {
        *last = (from..raw.len())
            .find(|&i| raw[i] == b'\n' && !matches!(raw.get(i + 1), Some(b' ' | b'\t')))
            .unwrap_or(raw.len());
    }
    *last
}

fn is_plain_encoding(value: &[u8]) -> bool {
    let value = value.trim_ascii_start();
    // Looks only at the start, as the value can be long.
    [&b"7bit"[..], b"8bit", b"binary", b""].iter().any(|plain| {
        value.get(..plain.len()).is_some_and(|start| start.eq_ignore_ascii_case(plain))
            && value[plain.len()..].iter().all(u8::is_ascii_whitespace)
    })
}

/// Where a header value contains `word` other than as part of a longer word or file name.
fn tokens(value: &[u8], word: &[u8]) -> Vec<usize> {
    let in_word = |b: Option<&u8>| {
        b.is_some_and(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
    };
    (0..(value.len() + 1).saturating_sub(word.len()))
        .filter(|&at| {
            value[at..at + word.len()].eq_ignore_ascii_case(word)
                && !in_word(value.get(at + word.len()))
                && !in_word(at.checked_sub(1).and_then(|before| value.get(before)))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::mime::{attached_files, attachment_bytes, parse_draft, parse_message};

    const TOP: &str = "From: a@example.com\r\nSubject: hi\r\n";

    /// As on the app's own threads.
    fn with_small_stack(f: impl FnOnce() + Send + 'static) {
        std::thread::Builder::new().stack_size(2 * 1024 * 1024).spawn(f).unwrap().join().unwrap();
    }

    fn nested(count: usize, name: &str) -> String {
        format!("{TOP}{}Subject: end\r\n\r\ntext\r\n", format!("{name}: message/rfc822\r\n\r\n").repeat(count))
    }

    #[test]
    fn deeply_nested_messages_are_not_opened() {
        with_small_stack(|| {
            let m = parse_message(nested(MAX_NESTED, "Content-Type").as_bytes(), None);
            assert_eq!(m.attachments.len(), 1);
            for name in ["Content-Type", "content-TYPE ", "Con tent\t-Type", ":Content-Type"] {
                let raw = nested(200_000, name);
                assert!(prepare(raw.as_bytes()).is_too_complex, "{name}");
                assert!(attached_files(raw.as_bytes()).is_err());
                let m = parse_message(raw.as_bytes(), None);
                assert_eq!((m.subject.as_str(), m.from_addr.as_str()), ("hi", "a@example.com"));
                assert!(m.body_text.contains("too complex"), "{}", m.body_text);
            }
            let digest = "Content-Type: multipart/digest; boundary=b\r\n\r\n--b\r\n\r\n";
            assert!(prepare(digest.repeat(1000).as_bytes()).is_too_complex);
        });
    }

    #[test]
    fn encoded_messages_stay_whole() {
        let inner = "Subject: inner\r\n\r\nhello\r\n";
        let encoded = {
            use base64::Engine;
            base64::engine::general_purpose::STANDARD.encode(inner)
        };
        for (kind, encoding) in [
            ("Content-Type: Message/RFC822; name=\"message.eml\"", "Content-Transfer-Encoding: base64"),
            ("Content-Type: (x)\r\n message (y) /rfc822; name=message.eml", "Content-Transfer-Encoding: =?utf-8?q?base64?="),
        ] {
            for headers in [format!("{kind}\r\n{encoding}"), format!("{encoding}\r\n{kind}")] {
                let raw = format!(
                    "{TOP}Content-Type: multipart/mixed; boundary=b\r\n\r\n--b\r\n\r\nhi\r\n\
                     --b\r\n{headers}\r\n\r\n{encoded}\r\n--b--\r\n"
                );
                let m = parse_message(raw.as_bytes(), None);
                assert_eq!(m.body_text.trim(), "hi");
                assert_eq!(m.attachments[0].filename, "message.eml");
                assert_eq!(m.attachments[0].content_type, "message/rfc822");
                let files = attached_files(raw.as_bytes()).unwrap();
                assert_eq!(files.len(), 1);
                assert_eq!(files[0].data, inner.as_bytes(), "{headers}");
                assert_eq!(files[0].content_type, "message/rfc822");
            }
        }
        let digest = format!(
            "{TOP}Content-Type: multipart/digest; boundary=b\r\n\r\n--b\r\n\
             Content-Transfer-Encoding: base64\r\n\r\n{encoded}\r\n--b--\r\n"
        );
        assert!(prepare(digest.as_bytes()).is_too_complex);
    }

    #[test]
    fn messages_that_are_not_encoded_are_still_opened() {
        let raw = format!(
            "{TOP}Content-Type: multipart/mixed; boundary=b\r\n\r\n--b\r\n\r\nhi\r\n--b\r\n\
             Content-Type: message/rfc822\r\nContent-Transfer-Encoding: 7bit\r\n\r\n\
             Subject: inner\r\n\r\nhello\r\n--b--\r\n"
        );
        let prepared = prepare(raw.as_bytes());
        assert!(matches!(prepared.raw, Cow::Borrowed(_)));
        assert!(prepared.parse().unwrap().attachments().next().unwrap().is_message());
    }

    #[test]
    fn quoted_headers_stay_as_they_were() {
        let quoted = "x-mai00 xabcd00\nContent-Type: MESSAGE/rfc822\nContent-Transfer-Encoding: base64\n";
        let raw = format!("{TOP}Content-Type: text/plain\r\n\r\n{quoted}");
        assert_eq!(parse_message(raw.as_bytes(), None).body_text, quoted);
        assert_eq!(parse_draft(raw.as_bytes(), None).unwrap().body_text, quoted.trim_end());
        let raw = format!(
            "{TOP}Content-Type: multipart/mixed; boundary=b\r\n\r\n--b\r\n\r\nhi\r\n--b\r\n\
             Content-Type: text/x-log; name=a.log\r\nContent-Disposition: attachment\r\n\r\n\
             {quoted}\r\n--b--\r\n"
        );
        assert_eq!(attached_files(raw.as_bytes()).unwrap()[0].data, quoted.as_bytes());
        assert_eq!(attachment_bytes(raw.as_bytes(), 0).unwrap(), quoted.as_bytes());

        let raw = format!(
            "{TOP}Content-Type: multipart/mixed; boundary=b\r\n\r\n--b\r\n\r\nhi\r\n--b\r\n\
             Content-Type: application/octet-stream; name=\"Message 1.txt\"\r\n\
             Content-Transfer-Encoding: base64\r\n\r\naGk=\r\n--b--\r\n"
        );
        let file = &attached_files(raw.as_bytes()).unwrap()[0];
        assert_eq!((file.filename.as_str(), &file.data[..]), ("Message 1.txt", &b"hi"[..]));
        assert_eq!(parse_message(raw.as_bytes(), None).attachments[0].filename, "Message 1.txt");
    }

    #[test]
    fn repeated_header_names_in_text_are_read_once() {
        for text in [
            "Content-Transfer-Encoding:".repeat(400_000),
            "Content-Transfer-Encoding: ".repeat(200_000) + &" ".repeat(5_000_000),
        ] {
            let raw = format!("{TOP}\r\n{text}\r\n");
            let started = std::time::Instant::now();
            assert!(!prepare(raw.as_bytes()).is_too_complex);
            assert!(started.elapsed().as_secs() < 20);
        }
    }

    #[test]
    fn drafts_that_are_too_complex_are_refused() {
        let raw = format!("{TOP}\r\n{}", "Content-Type: message/rfc822\r\n".repeat(MAX_NESTED + 1));
        assert!(parse_draft(raw.as_bytes(), None).is_err());
    }

    #[test]
    fn missing_boundaries_and_long_headers_are_limited() {
        let missing: String = (0..100_000)
            .map(|i| format!("Content-Type: multipart/mixed; boundary=b{i}\r\n\r\n--b{i}\r\n"))
            .collect();
        assert!(prepare(missing.as_bytes()).is_too_complex);
        let dashes = format!(
            "Content-Type: multipart/mixed; boundary=\"{}\"\r\n\r\n{}",
            "-".repeat(1000),
            "Content-Type: multipart/mixed\r\n".repeat(5) + &"-".repeat(2_000_000)
        );
        assert!(prepare(dashes.as_bytes()).is_too_complex);
        let parameters: String = (0..100_000).map(|i| format!("a*{i}=x;")).collect();
        let long = format!("{TOP}Content-Type: text/plain;{parameters}\r\n\r\nx");
        assert!(prepare(long.as_bytes()).is_too_complex);
        assert_eq!(parse_message(long.as_bytes(), None).subject, "hi");
    }
}
