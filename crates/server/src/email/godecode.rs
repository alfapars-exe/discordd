//! The error of `json.NewDecoder(body).Decode(&resend.SendEmailResponse{})`
//! as Go 1.27.5 words it, for the bytes the decoder has read. resend-go
//! returns that error as it is, so it is the text of a failed send whose
//! provider answered 2xx with something other than `{"id": "..."}`.
//!
//! Vectors from Go itself: the `decode` lines of
//! tests/outbound_go_vectors.txt (tools/outbound-vectors.go).

use crate::gojson::Value;

enum Stop {
    /// The input ended inside the value: io.ErrUnexpectedEOF.
    Short,
    Syntax(String),
}

/// None when the decode succeeds.
pub fn decode_error(payload: &[u8]) -> Option<String> {
    let mut s = Scanner {
        b: payload,
        i: 0,
        depth: 0,
    };
    s.space();
    if s.i >= payload.len() {
        return Some("EOF".into());
    }
    match s.value() {
        Err(Stop::Short) => return Some("unexpected EOF".into()),
        Err(Stop::Syntax(text)) => return Some(text),
        Ok(()) => {}
    }
    // The value alone: what follows it is not the decoder's business.
    let Ok(value) = crate::gojson::first_value(&payload[..s.i]) else {
        return Some("unexpected EOF".into());
    };
    // A value of the wrong type is reported once the whole value is read;
    // the first such report is the error.
    let kind = |v: &Value| match v {
        Value::Bool(_) => Some("bool"),
        Value::Num(_) => Some("number"),
        Value::Str(_) => Some("string"),
        Value::Array(_) => Some("array"),
        Value::Object(_) => Some("object"),
        Value::Null => None,
    };
    match &value {
        Value::Null => None,
        Value::Object(members) => members
            .iter()
            .filter(|(k, _)| crate::gojson::field_index(&["id"], k).is_some())
            .find_map(|(_, v)| match v {
                Value::Str(_) => None,
                other => kind(other),
            })
            .map(|k| {
                format!(
                    "json: cannot unmarshal {k} into Go struct field SendEmailResponse.id of type string"
                )
            }),
        other => kind(other).map(|k| {
            format!("json: cannot unmarshal {k} into Go value of type resend.SendEmailResponse")
        }),
    }
}

struct Scanner<'a> {
    b: &'a [u8],
    i: usize,
    /// Containers open around `i`.
    depth: usize,
}

impl Scanner<'_> {
    fn space(&mut self) {
        while matches!(self.b.get(self.i), Some(b' ' | b'\t' | b'\r' | b'\n')) {
            self.i += 1;
        }
    }

    /// The next byte after white space; the end of the input is Short.
    fn peek(&mut self) -> Result<u8, Stop> {
        self.space();
        self.b.get(self.i).copied().ok_or(Stop::Short)
    }

    fn bad(&self, at: usize, wher: &str) -> Stop {
        Stop::Syntax(format!(
            "invalid character {} {wher}",
            quote_rune(&self.b[at..])
        ))
    }

    /// One value; the recursion ends where encoding/json's nesting does,
    /// which the worker threads' stack holds (gojson::WORKER_STACK).
    fn value(&mut self) -> Result<(), Stop> {
        let container = matches!(self.peek()?, b'{' | b'[');
        if container && self.depth >= crate::gojson::MAX_DEPTH {
            return Err(Stop::Syntax("exceeded max depth".into()));
        }
        self.depth += usize::from(container);
        self.value_inside()?;
        self.depth -= usize::from(container);
        Ok(())
    }

    fn value_inside(&mut self) -> Result<(), Stop> {
        match self.peek()? {
            b'{' => {
                self.i += 1;
                if self.peek()? == b'}' {
                    self.i += 1;
                    return Ok(());
                }
                loop {
                    if self.peek()? != b'"' {
                        return Err(self.bad(self.i, "looking for beginning of object key string"));
                    }
                    self.string()?;
                    if self.peek()? != b':' {
                        return Err(self.bad(self.i, "after object key"));
                    }
                    self.i += 1;
                    self.value()?;
                    match self.peek()? {
                        b',' => self.i += 1,
                        b'}' => {
                            self.i += 1;
                            return Ok(());
                        }
                        _ => return Err(self.bad(self.i, "after object key:value pair")),
                    }
                }
            }
            b'[' => {
                self.i += 1;
                if self.peek()? == b']' {
                    self.i += 1;
                    return Ok(());
                }
                loop {
                    self.value()?;
                    match self.peek()? {
                        b',' => self.i += 1,
                        b']' => {
                            self.i += 1;
                            return Ok(());
                        }
                        _ => return Err(self.bad(self.i, "after array element")),
                    }
                }
            }
            b'"' => self.string(),
            b't' => self.literal("true"),
            b'f' => self.literal("false"),
            b'n' => self.literal("null"),
            b'-' | b'0'..=b'9' => self.number(),
            _ => Err(self.bad(self.i, "looking for beginning of value")),
        }
    }

    fn literal(&mut self, word: &str) -> Result<(), Stop> {
        for (k, want) in word.bytes().enumerate() {
            match self.b.get(self.i + k) {
                None => return Err(Stop::Short),
                Some(&c) if c != want => {
                    let wher = format!("in literal {word} (expecting '{}')", want as char);
                    return Err(self.bad(self.i + k, &wher));
                }
                Some(_) => {}
            }
        }
        self.i += word.len();
        Ok(())
    }

    /// At least one digit, then every digit that follows.
    fn digits(&mut self) -> Result<(), Stop> {
        match self.b.get(self.i) {
            None => return Err(Stop::Short),
            Some(c) if !c.is_ascii_digit() => return Err(self.bad(self.i, "in numeric literal")),
            Some(_) => {}
        }
        while self.b.get(self.i).is_some_and(u8::is_ascii_digit) {
            self.i += 1;
        }
        Ok(())
    }

    fn number(&mut self) -> Result<(), Stop> {
        if self.b[self.i] == b'-' {
            self.i += 1;
        }
        if self.b.get(self.i) == Some(&b'0') {
            self.i += 1;
        } else {
            self.digits()?;
        }
        if self.b.get(self.i) == Some(&b'.') {
            self.i += 1;
            self.digits()?;
        }
        if matches!(self.b.get(self.i), Some(b'e' | b'E')) {
            self.i += 1;
            if matches!(self.b.get(self.i), Some(b'+' | b'-')) {
                self.i += 1;
            }
            self.digits()?;
        }
        Ok(())
    }

    /// From the opening quote to past the closing one. Bytes that are not
    /// UTF-8 pass (the decoder replaces them).
    fn string(&mut self) -> Result<(), Stop> {
        let b = self.b;
        let mut n = self.i + 1;
        loop {
            let Some(&c) = b.get(n) else {
                return Err(Stop::Short);
            };
            match c {
                b'"' => {
                    self.i = n + 1;
                    return Ok(());
                }
                b'\\' => {
                    let Some(&e) = b.get(n + 1) else {
                        return Err(Stop::Short);
                    };
                    match e {
                        b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't' => n += 2,
                        b'u' => {
                            let rest = &b[n..];
                            if rest.len() < 6 {
                                // Still the start of an escape: more input
                                // could complete it.
                                if rest[2..].iter().all(u8::is_ascii_hexdigit) {
                                    return Err(Stop::Short);
                                }
                                return Err(escape(rest));
                            }
                            if !rest[2..6].iter().all(u8::is_ascii_hexdigit) {
                                return Err(escape(&rest[..6]));
                            }
                            n += 6;
                        }
                        // Two bytes, wherever a rune ends.
                        _ => return Err(escape(&b[n..n + 2])),
                    }
                }
                c if c < 0x20 => return Err(self.bad(n, "in string")),
                c if c < 0x80 => n += 1,
                _ => {
                    let len = rune_len(&b[n..]);
                    if len == 0 {
                        // A rune cut by the end of the input is waited for.
                        if !full_rune(&b[n..]) {
                            return Err(Stop::Short);
                        }
                        n += 1;
                    } else {
                        n += len;
                    }
                }
            }
        }
    }
}

/// The length of the valid UTF-8 sequence `b` starts with, 0 for none.
fn rune_len(b: &[u8]) -> usize {
    (1..=4.min(b.len()))
        .find(|&n| std::str::from_utf8(&b[..n]).is_ok())
        .unwrap_or(0)
}

/// utf8.FullRune: false only when `b` is the start of a sequence that more
/// bytes could complete.
fn full_rune(b: &[u8]) -> bool {
    match std::str::from_utf8(b) {
        Ok(_) => true,
        Err(e) => e.valid_up_to() > 0 || e.error_len().is_some(),
    }
}

/// strconv's escape of one character inside the quote `q`.
fn quoted(c: char, q: char) -> String {
    if c == '"' || c == '\'' {
        return if c == q {
            format!("\\{c}")
        } else {
            c.to_string()
        };
    }
    let whole = crate::social::go_quote(c.encode_utf8(&mut [0; 4]));
    whole[1..whole.len() - 1].to_string()
}

/// jsonwire.QuoteRune of the first rune of `b`.
fn quote_rune(b: &[u8]) -> String {
    match rune_len(b) {
        0 => format!("'\\x{:x}'", b[0]),
        n => {
            let c = std::str::from_utf8(&b[..n])
                .ok()
                .and_then(|s| s.chars().next())
                .unwrap_or('\u{fffd}');
            format!("'{}'", quoted(c, '\''))
        }
    }
}

/// jsonwire's "invalid escape sequence" for the bytes `what`.
fn escape(what: &[u8]) -> Stop {
    let mut plain = String::new();
    let mut escaped = String::from("\"");
    let mut need = false;
    let mut i = 0;
    while i < what.len() {
        match rune_len(&what[i..]) {
            0 => {
                need = true;
                escaped.push_str(&format!("\\x{:02x}", what[i]));
                i += 1;
            }
            n => {
                let c = std::str::from_utf8(&what[i..i + n])
                    .ok()
                    .and_then(|s| s.chars().next())
                    .unwrap_or('\u{fffd}');
                let q = quoted(c, '"');
                // A back quote, U+FFFD, white space or anything not printable
                // takes strconv's quoting.
                let unprintable = q != c.to_string() && c != '\\' && c != '"';
                need |= c == '`' || c == '\u{fffd}' || c.is_whitespace() || unprintable;
                plain.push(c);
                escaped.push_str(&q);
                i += n;
            }
        }
    }
    escaped.push('"');
    let what = if need { escaped } else { format!("`{plain}`") };
    Stop::Syntax(format!("invalid escape sequence {what} in string"))
}

#[cfg(test)]
mod tests {
    use crate::gohttp::testwire::{VECTORS, unhex};

    /// The 10001st open container, as Go 1.27.5 refuses it.
    #[test]
    fn nesting_ends_where_gos_does() {
        let run = |n: usize| {
            std::thread::Builder::new()
                .stack_size(crate::gojson::WORKER_STACK)
                .spawn(move || {
                    let body = format!("{{\"a\":{}{}}}", "[".repeat(n), "]".repeat(n));
                    super::decode_error(body.as_bytes())
                })
                .unwrap()
                .join()
                .unwrap()
        };
        assert_eq!(run(9_999), None);
        assert_eq!(run(10_000).as_deref(), Some("exceeded max depth"));
        assert_eq!(run(200_000).as_deref(), Some("exceeded max depth"));
    }

    #[test]
    fn decode_errors_match_go() {
        let mut seen = 0;
        for line in VECTORS.lines().filter(|l| l.starts_with("decode\t")) {
            let f: Vec<&str> = line.split('\t').collect();
            let (body, want) = (unhex(f[1]), String::from_utf8(unhex(f[3])).expect("utf8"));
            let got = super::decode_error(&body).unwrap_or_default();
            assert_eq!(got, want, "body {:?}", String::from_utf8_lossy(&body));
            if want.is_empty() || want.starts_with("json: ") {
                let (fields, _) = crate::gojson::decode(&body, &[("id", crate::gojson::Kind::Str)]);
                let id = String::from_utf8(unhex(f[2])).expect("utf8");
                assert_eq!(
                    fields[0].string(),
                    id,
                    "id of {:?}",
                    String::from_utf8_lossy(&body)
                );
            }
            seen += 1;
        }
        assert!(seen >= 80, "{seen} decode vectors");
    }
}
