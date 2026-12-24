//! Checks what an IMAP server sends before the parser sees it.
//!
//! The parser calls itself for each nested list, so deep nesting would overflow the stack and end
//! the app. This also matters before encryption starts, when anyone on the network can answer.

use std::io;

/// Nothing that the app asks for nests more than twice.
const MAX_DEPTH: u32 = 10;
/// The largest message or other value that is downloaded.
const MAX_LITERAL: u64 = 256 * 1024 * 1024;
/// A line without the values it contains. Lists of all UIDs of a folder are the longest.
const MAX_LINE: u64 = 32 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Text {
    /// The first characters don't tell yet.
    Unknown,
    /// For people to read: `* OK done (really)`, `A1 NO sorry` or `+ go ahead`. Never nested.
    Yes,
    No,
}

#[derive(Debug)]
pub struct ResponseGuard {
    start: [u8; 9],
    line: u64,
    text: Text,
    depth: u32,
    is_quoted: bool,
    is_escaped: bool,
    /// The size in a possible `{123}\r\n` that has been read so far.
    size: Size,
    literal: u64,
}

#[derive(Debug, Clone, Copy)]
enum Size {
    None,
    Digits(u64),
    Closed(u64),
}

impl Default for ResponseGuard {
    fn default() -> Self {
        Self {
            start: [0; 9],
            line: 0,
            text: Text::Unknown,
            depth: 0,
            is_quoted: false,
            is_escaped: false,
            size: Size::None,
            literal: 0,
        }
    }
}

fn refuse(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("the server sent {what}"))
}

impl ResponseGuard {
    /// Checks the next bytes of the connection.
    pub fn check(&mut self, mut bytes: &[u8]) -> io::Result<()> {
        while let Some((&byte, rest)) = bytes.split_first() {
            if self.literal > 0 {
                let skipped = self.literal.min(bytes.len() as u64);
                self.literal -= skipped;
                bytes = &bytes[skipped as usize..];
                continue;
            }
            self.check_byte(byte)?;
            bytes = rest;
        }
        Ok(())
    }

    fn check_byte(&mut self, byte: u8) -> io::Result<()> {
        if byte == b'\n' {
            return self.end_line();
        }
        if let Some(slot) = self.start.get_mut(self.line as usize) {
            *slot = byte;
        }
        self.line += 1;
        if self.line > MAX_LINE {
            return Err(refuse("a line that is too long"));
        }
        if self.text == Text::Unknown {
            self.text = kind(&self.start[..self.start.len().min(self.line as usize)]);
        }
        self.size = match (self.size, byte) {
            (_, b'{') => Size::Digits(0),
            (Size::Digits(n), b'0'..=b'9') => {
                Size::Digits(n.saturating_mul(10).saturating_add(u64::from(byte - b'0')))
            }
            (Size::Digits(n), b'}') => Size::Closed(n),
            (Size::Closed(n), b'\r') => Size::Closed(n),
            _ => Size::None,
        };
        if self.text == Text::Yes {
            return Ok(());
        }
        if self.is_quoted {
            match byte {
                _ if self.is_escaped => self.is_escaped = false,
                b'\\' => self.is_escaped = true,
                b'"' => self.is_quoted = false,
                _ => {}
            }
            return Ok(());
        }
        match byte {
            b'"' => self.is_quoted = true,
            b'(' => {
                self.depth += 1;
                if self.depth > MAX_DEPTH {
                    return Err(refuse("lists that are nested too deeply"));
                }
            }
            b')' => self.depth = self.depth.saturating_sub(1),
            _ => {}
        }
        Ok(())
    }

    fn end_line(&mut self) -> io::Result<()> {
        if let (Size::Closed(size), false) = (self.size, self.is_quoted) {
            // Whether the parser would read a value here is unclear, and disagreeing with it
            // would let the server hide what follows.
            if self.text != Text::No {
                return Err(refuse("a value where text belongs"));
            }
            if size > MAX_LITERAL {
                return Err(refuse("a message that is too large"));
            }
            // The same line continues after the value.
            self.literal = size;
            self.size = Size::None;
            return Ok(());
        }
        *self = Self::default();
        Ok(())
    }
}

fn kind(start: &[u8]) -> Text {
    const STATUSES: [&[u8]; 5] = [b"OK", b"NO", b"BAD", b"BYE", b"PREAUTH"];
    let Some(word) = start.strip_prefix(b"* ") else {
        return if b"* ".starts_with(start) { Text::Unknown } else { Text::Yes };
    };
    let is_prefix = |a: &[u8], b: &[u8]| a.len() <= b.len() && a.eq_ignore_ascii_case(&b[..a.len()]);
    if STATUSES.iter().any(|status| is_prefix(status, word)) {
        Text::Yes
    } else if STATUSES.iter().any(|status| is_prefix(word, status)) {
        Text::Unknown
    } else {
        Text::No
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(input: &[u8]) -> io::Result<()> {
        let whole = ResponseGuard::default().check(input);
        // The network can split it anywhere.
        let mut guard = ResponseGuard::default();
        let split = input.iter().try_for_each(|b| guard.check(&[*b]));
        assert_eq!(whole.is_ok(), split.is_ok());
        whole
    }

    #[test]
    fn accepts_real_responses() {
        let parens = "(".repeat(200);
        for ok in [
            "* OK [CAPABILITY IMAP4rev1 IDLE] ready (\"\r\n".to_string(),
            format!("* OK {parens}\r\nA1 NO {parens}\r\n+ {parens}\r\n"),
            format!("* LIST (\\HasNoChildren) \"/\" \"a \\\" {parens}\"\r\n"),
            format!("* 1 FETCH (UID 5 BODY[] {{200}}\r\n{parens} FLAGS (\\Seen))\r\n"),
            format!("* 1 FETCH (X-GM-LABELS (\"\\\\Inbox\" {{202}}\r\n\r\n{parens}) UID 1)\r\n"),
            "* 1 FETCH (UID 1)\r\n".repeat(1000),
        ] {
            check(ok.as_bytes()).unwrap();
        }
    }

    #[test]
    fn refuses_deep_nesting_however_it_is_hidden() {
        let deep = format!("* 1 FETCH (BODYSTRUCTURE {}", "(".repeat(100));
        for before in [
            "",
            "* 1 FETCH (UID 1)\r\n",
            "* OK it's 5\" wide\r\n",
            "* LIST () \"/\" \"\\\\\"\r\n",
            "* LIST () \"/\" {3}\r\nabc\r\n",
            "* OK {9999}\r\n",
            "* ok {9999}\r\n",
            "+ {9999}\r\n",
            "A1 OK {9999}\r\n",
        ] {
            assert!(check(format!("{before}{deep}").as_bytes()).is_err(), "{before}");
        }
    }

    #[test]
    fn refuses_huge_values() {
        assert!(check(b"* 1 FETCH (BODY[] {99999999999999999999999}\r\n").is_err());
        assert!(check(b"* 1 FETCH (BODY[] {300000000}\r\n").is_err());
        let long = [b"* SEARCH ".to_vec(), vec![b'1'; MAX_LINE as usize]].concat();
        assert!(ResponseGuard::default().check(&long).is_err());
    }

    #[test]
    fn the_parser_handles_the_deepest_allowed_nesting() {
        // As on the app's own threads.
        let parse = || {
            for (open, close) in [
                ("(", " \"MIXED\")".to_string()),
                (
                    "(\"MESSAGE\" \"RFC822\" NIL NIL NIL \"7BIT\" 1 (NIL NIL NIL NIL NIL NIL NIL NIL NIL NIL) ",
                    " 1)".to_string(),
                ),
            ] {
                let depth = MAX_DEPTH as usize - 3;
                let part = "(\"TEXT\" \"PLAIN\" NIL NIL NIL \"7BIT\" 1 1)";
                let response = format!(
                    "* 1 FETCH (BODYSTRUCTURE {}{part}{})\r\n",
                    open.repeat(depth),
                    close.repeat(depth)
                );
                ResponseGuard::default().check(response.as_bytes()).unwrap();
                async_imap::imap_proto::Response::parse(response.as_bytes()).unwrap();
            }
        };
        std::thread::Builder::new().stack_size(2 * 1024 * 1024).spawn(parse).unwrap().join().unwrap();
    }
}
