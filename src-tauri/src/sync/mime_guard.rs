//! Keeps hostile mail from using up memory, time or the stack in the MIME parser.
//!
//! The parser has no limits of its own: it follows attached messages to any depth, copies the
//! whole of an encoded attached message for each message inside it, and searches the rest of the
//! mail for every boundary. So mail is checked with one pass over its bytes first.

use std::borrow::Cow;

use mail_parser::{Message, MessageParser};

/// Attached messages (or digests) in one mail. Each can be nested in the previous one.
const MAX_NESTED: usize = 500;
/// Bytes the parser may look at while searching for boundaries.
const MAX_SEARCH: u64 = 4_000_000_000;
/// Limits the sum of the squared lengths of headers with parameters, as the parser's work grows
/// with the square of their length.
const MAX_PARAMETER_WORK: u64 = 1 << 38;
/// How much is read of mail that is too complex: enough for its headers.
const HEADERS_ONLY: usize = 64 * 1024;

const TYPE: &[u8] = b"message";
/// What the type of encoded attached messages is replaced with, so that they are left unopened
/// like any other file. Has the same length, to keep positions in the mail the same.
const UNOPENED_TYPE: &[u8] = b"x-email";

/// Mail that is safe to parse.
pub struct Prepared<'a> {
    raw: Cow<'a, [u8]>,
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
}

/// The type of a file as it was sent, undoing the replacement made here.
pub fn original_type(content_type: String) -> String {
    match content_type.strip_prefix("x-email/") {
        Some(subtype) => format!("message/{subtype}"),
        None => content_type,
    }
}

pub fn prepare(raw: &[u8]) -> Prepared<'_> {
    match scan(raw) {
        Some(encoded_messages) if encoded_messages.is_empty() => Prepared {
            raw: Cow::Borrowed(raw),
            is_too_complex: false,
        },
        Some(encoded_messages) => {
            let mut changed = raw.to_vec();
            for at in encoded_messages {
                changed[at..at + TYPE.len()].copy_from_slice(UNOPENED_TYPE);
            }
            Prepared {
                raw: Cow::Owned(changed),
                is_too_complex: false,
            }
        }
        None => Prepared {
            raw: Cow::Borrowed(&raw[..raw.len().min(HEADERS_ONLY)]),
            is_too_complex: true,
        },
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
                    let value = header_value(raw, i + 1);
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
                    let value = header_value(raw, i + 1).trim_ascii();
                    // Anything else might be decoded.
                    block.is_encoded |= ![&b"7bit"[..], b"8bit", b"binary", b""]
                        .iter()
                        .any(|plain| value.eq_ignore_ascii_case(plain));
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

/// The value starting at `from`, with its continuation lines.
fn header_value(raw: &[u8], from: usize) -> &[u8] {
    let rest = &raw[from..];
    let end = rest
        .iter()
        .enumerate()
        .find(|(i, b)| **b == b'\n' && !matches!(rest.get(i + 1), Some(b' ' | b'\t')))
        .map_or(rest.len(), |(i, _)| i);
    &rest[..end]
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
    use crate::sync::mime::{attached_files, parse_message};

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
                let files = attached_files(raw.as_bytes());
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
