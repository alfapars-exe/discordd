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

/// jsontext's maxNestingDepth: the 10001st open bracket is refused.
const MAX_DEPTH: usize = 10_000;

/// What `Stream::feed` has seen so far.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fed {
    /// The value goes on: the decoder reads again.
    More,
    /// The value ended before this offset of the stream; nothing after it
    /// is read.
    Done(usize),
    /// A byte the grammar refuses: the decoder stops reading there.
    Syntax,
    /// More than 10000 nested arrays and objects.
    TooDeep,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Num {
    /// After '-': a digit must follow.
    Minus,
    /// A leading 0: complete, a digit may not follow.
    Zero,
    /// Integer digits: complete.
    Int,
    /// After '.': a digit must follow.
    Dot,
    /// Fraction digits: complete.
    Frac,
    /// After 'e': a sign or a digit.
    E,
    /// After the exponent's sign: a digit.
    ESign,
    /// Exponent digits: complete.
    Exp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum St {
    /// A value must start (white space first).
    Value,
    /// After '[': a value or ']'.
    ValueOrClose,
    /// After '{': a name or '}'.
    NameOrClose,
    /// After ',' in an object: a name.
    Name,
    /// After a name: ':'.
    Colon,
    /// After a value inside an array or object: ',' or the close.
    After,
    /// Inside a string; `name` for an object's member name. `esc` counts
    /// the bytes of an escape seen so far (1 after the backslash, 2..=5
    /// inside `\uXXXX`).
    Str {
        name: bool,
        esc: u8,
    },
    Lit {
        word: &'static [u8],
        k: usize,
    },
    Num(Num),
    End(Fed),
}

/// json.Decoder.Decode's reading as jsontext.Decoder.ReadValue does it in
/// Go 1.27 (encoding/json over v2): the bytes are checked as they arrive,
/// each once, and reading stops at the first byte the grammar refuses or
/// where the first value ends: at its closing bracket, quote or literal's
/// last letter, or, for a number, at the byte after it (or the end of the
/// input). It agrees with `decode_error` on every prefix: a prefix that
/// ends inside the value is `More` here and `unexpected EOF` there, and a
/// refused byte is `Syntax` here and that byte's error there.
pub struct Stream {
    st: St,
    /// true for an object, false for an array.
    stack: Vec<bool>,
    at: usize,
}

impl Default for Stream {
    fn default() -> Self {
        Stream {
            st: St::Value,
            stack: Vec::new(),
            at: 0,
        }
    }
}

impl Stream {
    /// Feeds the bytes that arrived; stops at the first that settles it.
    pub fn feed(&mut self, bytes: &[u8]) -> Fed {
        for &c in bytes {
            if let St::End(f) = self.st {
                return f;
            }
            self.byte(c);
            self.at = self.at.saturating_add(1);
        }
        match self.st {
            St::End(f) => f,
            _ => Fed::More,
        }
    }

    /// What the end of the input makes of the value: complete for a number
    /// that may end there, otherwise as it was.
    pub fn at_eof(&self) -> Fed {
        match self.st {
            St::End(f) => f,
            St::Num(Num::Zero | Num::Int | Num::Frac | Num::Exp) if self.stack.is_empty() => {
                Fed::Done(self.at)
            }
            _ => Fed::More,
        }
    }

    /// A value ended after the current byte.
    fn value_done(&mut self) {
        self.st = if self.stack.is_empty() {
            St::End(Fed::Done(self.at.saturating_add(1)))
        } else {
            St::After
        };
    }

    fn open(&mut self, object: bool) {
        if self.stack.len() >= MAX_DEPTH {
            self.st = St::End(Fed::TooDeep);
            return;
        }
        self.stack.push(object);
        self.st = if object {
            St::NameOrClose
        } else {
            St::ValueOrClose
        };
    }

    fn start_value(&mut self, c: u8) {
        self.st = match c {
            b'{' => return self.open(true),
            b'[' => return self.open(false),
            b'"' => St::Str {
                name: false,
                esc: 0,
            },
            b't' => St::Lit {
                word: b"true",
                k: 1,
            },
            b'f' => St::Lit {
                word: b"false",
                k: 1,
            },
            b'n' => St::Lit {
                word: b"null",
                k: 1,
            },
            b'-' => St::Num(Num::Minus),
            b'0' => St::Num(Num::Zero),
            b'1'..=b'9' => St::Num(Num::Int),
            _ => St::End(Fed::Syntax),
        };
    }

    fn byte(&mut self, c: u8) {
        let space = matches!(c, b' ' | b'\t' | b'\r' | b'\n');
        match self.st {
            St::End(_) => {}
            St::Value if space => {}
            St::Value => self.start_value(c),
            St::ValueOrClose if space => {}
            St::ValueOrClose if c == b']' => {
                self.stack.pop();
                self.value_done();
            }
            St::ValueOrClose => self.start_value(c),
            St::NameOrClose | St::Name | St::Colon | St::After if space => {}
            St::NameOrClose if c == b'}' => {
                self.stack.pop();
                self.value_done();
            }
            St::NameOrClose | St::Name if c == b'"' => self.st = St::Str { name: true, esc: 0 },
            St::NameOrClose | St::Name => self.st = St::End(Fed::Syntax),
            St::Colon if c == b':' => self.st = St::Value,
            St::Colon => self.st = St::End(Fed::Syntax),
            St::After => {
                let object = self.stack.last().copied().unwrap_or(false);
                match c {
                    b',' => self.st = if object { St::Name } else { St::Value },
                    b'}' if object => {
                        self.stack.pop();
                        self.value_done();
                    }
                    b']' if !object => {
                        self.stack.pop();
                        self.value_done();
                    }
                    _ => self.st = St::End(Fed::Syntax),
                }
            }
            St::Str { name, esc: 0 } => match c {
                b'"' if name => self.st = St::Colon,
                b'"' => self.value_done(),
                b'\\' => self.st = St::Str { name, esc: 1 },
                c if c < 0x20 => self.st = St::End(Fed::Syntax),
                _ => {}
            },
            St::Str { name, esc: 1 } => match c {
                b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't' => {
                    self.st = St::Str { name, esc: 0 }
                }
                b'u' => self.st = St::Str { name, esc: 2 },
                _ => self.st = St::End(Fed::Syntax),
            },
            St::Str { name, esc } => {
                self.st = if !c.is_ascii_hexdigit() {
                    St::End(Fed::Syntax)
                } else if esc >= 5 {
                    St::Str { name, esc: 0 }
                } else {
                    St::Str { name, esc: esc + 1 }
                };
            }
            St::Lit { word, k } => {
                if word.get(k) != Some(&c) {
                    self.st = St::End(Fed::Syntax);
                } else if k + 1 == word.len() {
                    self.value_done();
                } else {
                    self.st = St::Lit { word, k: k + 1 };
                }
            }
            St::Num(n) => {
                let digit = c.is_ascii_digit();
                let next = match (n, c) {
                    (Num::Minus, b'0') => Some(Num::Zero),
                    (Num::Minus, _) if digit => Some(Num::Int),
                    (Num::Int, _) if digit => Some(Num::Int),
                    (Num::Zero | Num::Int, b'.') => Some(Num::Dot),
                    (Num::Dot | Num::Frac, _) if digit => Some(Num::Frac),
                    (Num::Zero | Num::Int | Num::Frac, b'e' | b'E') => Some(Num::E),
                    (Num::E, b'+' | b'-') => Some(Num::ESign),
                    (Num::E | Num::ESign | Num::Exp, _) if digit => Some(Num::Exp),
                    _ => None,
                };
                match next {
                    Some(n) => self.st = St::Num(n),
                    // A number that may end here ends before this byte,
                    // which the next state reads.
                    None if matches!(n, Num::Zero | Num::Int | Num::Frac | Num::Exp) => {
                        if self.stack.is_empty() {
                            self.st = St::End(Fed::Done(self.at));
                        } else {
                            self.st = St::After;
                            self.byte(c);
                        }
                    }
                    None => self.st = St::End(Fed::Syntax),
                }
            }
        }
    }
}

/// The error of a Decode that stopped as `fed` says over `payload`.
pub fn stream_error(payload: &[u8], fed: Fed) -> Option<String> {
    match fed {
        Fed::TooDeep => Some("exceeded max depth".into()),
        Fed::Done(end) => decode_error(&payload[..end.min(payload.len())]),
        Fed::Syntax | Fed::More => decode_error(payload),
    }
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

    /// The stream agrees with the whole-input decoder on every vector, fed
    /// in pieces of every size: a value that ends is the decoder's value,
    /// a refused byte its syntax error, and a value cut short its
    /// "unexpected EOF" (or "EOF" before any value).
    #[test]
    fn stream_matches_decode_error() {
        use super::{Fed, Stream, stream_error};
        let mut seen = 0;
        for line in VECTORS.lines().filter(|l| l.starts_with("decode\t")) {
            let f: Vec<&str> = line.split('\t').collect();
            let (body, want) = (unhex(f[1]), String::from_utf8(unhex(f[3])).expect("utf8"));
            for piece in [1usize, 2, 3, 7, 64, 4096] {
                let mut s = Stream::default();
                let mut fed = Fed::More;
                let mut have = 0;
                for chunk in body.chunks(piece) {
                    have += chunk.len();
                    fed = s.feed(chunk);
                    let prefix = super::decode_error(&body[..have]);
                    let short = matches!(prefix.as_deref(), Some("unexpected EOF" | "EOF"));
                    match fed {
                        // Still inside the value: the prefix is cut short
                        // (a number that may end there aside).
                        Fed::More if s.at_eof() == Fed::More => assert!(short, "{prefix:?}"),
                        // A refused byte: the prefix has a syntax error.
                        Fed::Syntax => assert!(
                            !short && prefix.as_ref().is_some_and(|p| !p.starts_with("json: ")),
                            "{prefix:?}"
                        ),
                        _ => {}
                    }
                    if fed != Fed::More {
                        break;
                    }
                }
                if fed == Fed::More {
                    fed = s.at_eof();
                }
                if let Fed::Done(end) = fed {
                    assert!(end <= have, "{end} > {have}");
                }
                let got = stream_error(&body[..have], fed).unwrap_or_default();
                // A refused byte is worded from what the reads brought in
                // (Go words a cut `\\u` escape from the bytes it holds).
                let whole = if matches!(fed, Fed::Syntax) {
                    super::decode_error(&body[..have]).unwrap_or_default()
                } else {
                    want.clone()
                };
                assert_eq!(
                    got,
                    whole,
                    "piece {piece} body {:?}",
                    String::from_utf8_lossy(&body)
                );
                if have == body.len() {
                    assert_eq!(
                        got,
                        want,
                        "piece {piece} body {:?}",
                        String::from_utf8_lossy(&body)
                    );
                }
            }
            seen += 1;
        }
        assert!(seen >= 80);
        // Every prefix of a valid value is More (or Done for a number at
        // its end), and each byte is looked at once.
        let body = br#" {"id":"x\u00e9","n":[1,-0.5e+3,true,false,null,{}]} "#;
        let mut s = Stream::default();
        assert_eq!(s.feed(&body[..body.len() - 2]), Fed::More);
        assert_eq!(s.feed(&body[body.len() - 2..]), Fed::Done(body.len() - 1));
        let mut n = Stream::default();
        assert_eq!(n.feed(b"12"), Fed::More);
        assert_eq!(n.at_eof(), Fed::Done(2));
        assert_eq!(n.feed(b"3 "), Fed::Done(3));
        let mut deep = Stream::default();
        assert_eq!(deep.feed(&[b'['; 10_000]), Fed::More);
        assert_eq!(deep.feed(b"["), Fed::TooDeep);
        assert_eq!(
            stream_error(b"[", Fed::TooDeep).unwrap(),
            "exceeded max depth"
        );
    }
}
