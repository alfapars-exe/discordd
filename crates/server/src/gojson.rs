//! `json.NewDecoder(r.Body).Decode(&req)` for HiChat's flat request structs,
//! with encoding/json v1's exact behaviour:
//!
//! - only the first JSON value is read; whatever follows it is ignored;
//! - an empty or all-whitespace body is io.EOF;
//! - a syntax error anywhere in that first value decodes nothing;
//! - `null` (top level or for a field) leaves the zero value;
//! - keys match the exact field name first, then case-insensitively with
//!   simple case folding (strings.EqualFold: 'ſ' matches 's' and the Kelvin
//!   sign 'k', but neither Turkish i matches 'i'); the last occurrence of a
//!   key wins;
//! - a value of the wrong type is a type error, but decoding goes on, so the
//!   other fields are still filled;
//! - invalid UTF-8 and lone surrogate escapes become U+FFFD, one per bad byte.
//!
//! Vectors from Go itself: tools/gojson-vectors.go and, for the nesting
//! limit, tools/gojson-depth-vectors.go.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodeError {
    Eof,
    Syntax,
    Type,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Str,
    Bool,
    /// A `*int64` field: `null` resets it to nil, a number literal must
    /// parse with strconv.ParseInt (no fraction, no exponent, in range).
    OptInt,
    /// A `*string` field: `null` resets it to nil.
    OptStr,
    /// An `int64` field: `null` leaves it, a number must parse as for OptInt.
    Int,
    /// A `*bool` field: `null` resets it to nil.
    OptBool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Field {
    Unset,
    Str(String),
    Bool(bool),
    Int(i64),
}

impl Field {
    pub fn string(&self) -> String {
        match self {
            Field::Str(s) => s.clone(),
            _ => String::new(),
        }
    }
    pub fn boolean(&self) -> bool {
        matches!(self, Field::Bool(true))
    }
    pub fn int(&self) -> Option<i64> {
        match self {
            Field::Int(n) => Some(*n),
            _ => None,
        }
    }
}

/// A parsed JSON value. Object members keep their order and duplicates, as
/// Go's decoder walks them; numbers keep their literal text (json.Number).
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Str(String),
    Num(String),
    Array(Vec<Value>),
    Object(Vec<(String, Value)>),
}

/// The first JSON value of `body` as json.Decoder.Decode reads it: io.EOF for
/// an empty body, a syntax error anywhere in the value, and whatever follows
/// the value ignored.
pub fn first_value(body: &[u8]) -> Result<Value, DecodeError> {
    let mut p = Parser { b: body, i: 0 };
    p.ws();
    if p.i >= body.len() {
        return Err(DecodeError::Eof);
    }
    p.value(0).ok_or(DecodeError::Syntax)
}

/// The struct field a JSON key fills: the exact name first, then the first
/// field equal under simple case folding.
pub fn field_index(names: &[&str], key: &str) -> Option<usize> {
    names.iter().position(|name| *name == key).or_else(|| {
        let folded = fold(key);
        names.iter().position(|name| fold(name) == folded)
    })
}

/// A JSON number literal into a Go int (strconv.ParseInt): no fraction, no
/// exponent, in range.
pub fn go_int(literal: &str) -> Option<i64> {
    literal.parse::<i64>().ok()
}

/// Decodes `body` into the fields `spec` names, in Go's struct order.
pub fn decode(body: &[u8], spec: &[(&str, Kind)]) -> (Vec<Field>, Result<(), DecodeError>) {
    let d = decode_full(body, spec);
    (d.fields, d.result)
}

/// The handlers that decode with DisallowUnknownFields (when `strict`) and
/// then require a second Decode to return io.EOF: true only if both hold.
/// `body` must be the whole body (a body cut at a MaxBytesReader limit never
/// reaches io.EOF, so callers refuse it before calling this).
pub fn decode_single(body: &[u8], spec: &[(&str, Kind)], strict: bool) -> (Vec<Field>, bool) {
    let d = decode_full(body, spec);
    let rest_is_space = body[d.end..]
        .iter()
        .all(|b| matches!(b, b' ' | b'\t' | b'\n' | b'\r'));
    let ok = d.result.is_ok() && rest_is_space && !(strict && d.unknown);
    (d.fields, ok)
}

/// json.Unmarshal's view of a whole document: one value and nothing but
/// whitespace after it, else None.
pub fn parse_document(body: &[u8]) -> Option<Value> {
    let mut p = Parser { b: body, i: 0 };
    let value = p.value(0)?;
    p.ws();
    (p.i == body.len()).then_some(value)
}

/// How far the first JSON value in `body` goes, as json.Decoder sees it
/// while it still has input to read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scan {
    /// Only whitespace.
    Empty,
    /// A whole value ending at this offset.
    Complete(usize),
    /// A syntax error inside the input.
    Syntax,
    /// The input ended inside the value.
    Incomplete,
}

/// The first value of `body` (whitespace before it skipped). A failure at the
/// very end of the input is `Incomplete`: the decoder would read on.
pub fn scan_first(body: &[u8]) -> Scan {
    let mut p = Parser { b: body, i: 0 };
    p.ws();
    if p.i >= body.len() {
        return Scan::Empty;
    }
    match p.value(0) {
        Some(_) => Scan::Complete(p.i),
        None if p.i >= body.len() => Scan::Incomplete,
        None => Scan::Syntax,
    }
}

/// The members of a top-level object document with each value's byte span,
/// as json.Unmarshal into map[string]json.RawMessage reads them (keys
/// unquoted, in document order, duplicates kept). None unless the whole
/// document is one object (`null` included: the map stays nil).
pub fn object_spans(body: &[u8]) -> Option<Vec<(String, std::ops::Range<usize>)>> {
    parse_document(body)?;
    let mut p = Parser { b: body, i: 0 };
    p.ws();
    if !p.eat(b'{') {
        return None;
    }
    let mut out = Vec::new();
    p.ws();
    if p.eat(b'}') {
        return Some(out);
    }
    loop {
        p.ws();
        let key = p.string()?;
        p.ws();
        p.eat(b':');
        p.ws();
        let start = p.i;
        p.value(1)?;
        out.push((key, start..p.i));
        p.ws();
        if p.eat(b',') {
            continue;
        }
        p.eat(b'}');
        return Some(out);
    }
}

/// json.Compact with HTML escaping, as json.Marshal writes a RawMessage:
/// whitespace outside strings goes, `<`, `>`, `&`, U+2028 and U+2029 are
/// escaped, everything else is kept byte for byte.
pub fn compact_html(raw: &[u8]) -> String {
    let mut out: Vec<u8> = Vec::with_capacity(raw.len());
    let mut in_str = false;
    let mut i = 0;
    while i < raw.len() {
        let c = raw[i];
        if in_str {
            match c {
                b'\\' => {
                    out.push(c);
                    if let Some(n) = raw.get(i + 1) {
                        out.push(*n);
                        i += 1;
                    }
                }
                b'"' => {
                    in_str = false;
                    out.push(c);
                }
                b'<' => out.extend_from_slice(b"\\u003c"),
                b'>' => out.extend_from_slice(b"\\u003e"),
                b'&' => out.extend_from_slice(b"\\u0026"),
                0xE2 if raw.get(i + 1) == Some(&0x80)
                    && matches!(raw.get(i + 2), Some(0xA8 | 0xA9)) =>
                {
                    out.extend_from_slice(if raw[i + 2] == 0xA8 {
                        b"\\u2028"
                    } else {
                        b"\\u2029"
                    });
                    i += 2;
                }
                _ => out.push(c),
            }
        } else if c == b'"' {
            in_str = true;
            out.push(c);
        } else if !matches!(c, b' ' | b'\t' | b'\n' | b'\r') {
            out.push(c);
        }
        i += 1;
    }
    go_lossy(&out)
}

struct Decoded {
    fields: Vec<Field>,
    result: Result<(), DecodeError>,
    /// Where the first value ended.
    end: usize,
    /// A key matched no field.
    unknown: bool,
}

fn decode_full(body: &[u8], spec: &[(&str, Kind)]) -> Decoded {
    let mut d = Decoded {
        fields: vec![Field::Unset; spec.len()],
        result: Ok(()),
        end: body.len(),
        unknown: false,
    };
    let mut p = Parser { b: body, i: 0 };
    p.ws();
    if p.i >= body.len() {
        d.result = Err(DecodeError::Eof);
        return d;
    }
    let value = match p.value(0) {
        Some(v) => v,
        None => {
            d.result = Err(DecodeError::Syntax);
            return d;
        }
    };
    d.end = p.i;
    let members = match value {
        Value::Null => return d,
        Value::Object(m) => m,
        _ => {
            d.result = Err(DecodeError::Type);
            return d;
        }
    };
    for (key, value) in members {
        let names: Vec<&str> = spec.iter().map(|(name, _)| *name).collect();
        let index = field_index(&names, &key);
        let Some(index) = index else {
            d.unknown = true;
            continue;
        };
        match (spec[index].1, value) {
            (Kind::OptInt | Kind::OptStr | Kind::OptBool, Value::Null) => {
                d.fields[index] = Field::Unset
            }
            (_, Value::Null) => {}
            (Kind::OptInt | Kind::Int, Value::Num(n)) => match n.parse::<i64>() {
                Ok(v) => d.fields[index] = Field::Int(v),
                Err(_) => {
                    if d.result.is_ok() {
                        d.result = Err(DecodeError::Type);
                    }
                }
            },
            (Kind::Str | Kind::OptStr, Value::Str(s)) => d.fields[index] = Field::Str(s),
            (Kind::Bool | Kind::OptBool, Value::Bool(b)) => d.fields[index] = Field::Bool(b),
            _ => {
                if d.result.is_ok() {
                    d.result = Err(DecodeError::Type);
                }
            }
        }
    }
    d
}

/// A key for strings.EqualFold against ASCII field names: ASCII lower case,
/// plus the only two non-ASCII letters whose simple case-folding orbit holds
/// an ASCII letter.
pub fn fold(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            'ſ' => 's',
            '\u{212A}' => 'k',
            c => c.to_ascii_lowercase(),
        })
        .collect()
}

struct Parser<'a> {
    b: &'a [u8],
    i: usize,
}

/// encoding/json maxNestingDepth: containers open at once.
pub const MAX_DEPTH: usize = 10_000;

/// The stack of the server's worker threads. A [`Value`] this deep is
/// dropped, copied and walked by recursion (one frame a level, about 1 KiB
/// at most: `deep_values_fit_the_worker_stack`), where Go's stacks grow.
pub const WORKER_STACK: usize = 32 << 20;

/// A container that has not ended: an object with the key its next value
/// belongs to.
enum Open {
    Array(Vec<Value>),
    Object(Vec<(String, Value)>, String),
}

impl Parser<'_> {
    fn ws(&mut self) {
        while self.i < self.b.len() && matches!(self.b[self.i], b' ' | b'\t' | b'\n' | b'\r') {
            self.i += 1;
        }
    }

    fn eat(&mut self, c: u8) -> bool {
        if self.b.get(self.i) == Some(&c) {
            self.i += 1;
            true
        } else {
            false
        }
    }

    /// One value, inside `depth` open containers. The containers opened here
    /// are kept on a list of their own, not on the stack: encoding/json
    /// follows 10000 of them, more than a thread's stack holds.
    fn value(&mut self, depth: usize) -> Option<Value> {
        let mut open: Vec<Open> = Vec::new();
        loop {
            self.ws();
            let mut done = match *self.b.get(self.i)? {
                c @ (b'{' | b'[') => {
                    // scanner.pushParseState: the 10001st is refused, empty
                    // or not.
                    if depth + open.len() >= MAX_DEPTH {
                        return None;
                    }
                    self.i += 1;
                    self.ws();
                    if c == b'{' {
                        if !self.eat(b'}') {
                            open.push(Open::Object(Vec::new(), self.key()?));
                            continue;
                        }
                        Value::Object(Vec::new())
                    } else {
                        if !self.eat(b']') {
                            open.push(Open::Array(Vec::new()));
                            continue;
                        }
                        Value::Array(Vec::new())
                    }
                }
                _ => self.scalar()?,
            };
            // The value ends its container as often as the text says so.
            loop {
                let Some(top) = open.pop() else {
                    return Some(done);
                };
                self.ws();
                let more = self.eat(b',');
                done = match top {
                    Open::Array(mut items) => {
                        items.push(done);
                        if more {
                            open.push(Open::Array(items));
                            break;
                        }
                        if !self.eat(b']') {
                            return None;
                        }
                        Value::Array(items)
                    }
                    Open::Object(mut members, key) => {
                        members.push((key, done));
                        if more {
                            open.push(Open::Object(members, self.key()?));
                            break;
                        }
                        if !self.eat(b'}') {
                            return None;
                        }
                        Value::Object(members)
                    }
                };
            }
        }
    }

    /// An object member's key and its colon.
    fn key(&mut self) -> Option<String> {
        self.ws();
        if self.b.get(self.i) != Some(&b'"') {
            return None;
        }
        let key = self.string()?;
        self.ws();
        self.eat(b':').then_some(key)
    }

    fn scalar(&mut self) -> Option<Value> {
        match *self.b.get(self.i)? {
            b'"' => self.string().map(Value::Str),
            b't' => self.literal(b"true").then_some(Value::Bool(true)),
            b'f' => self.literal(b"false").then_some(Value::Bool(false)),
            b'n' => self.literal(b"null").then_some(Value::Null),
            b'-' | b'0'..=b'9' => {
                let start = self.i;
                self.number().then(|| {
                    Value::Num(String::from_utf8_lossy(&self.b[start..self.i]).into_owned())
                })
            }
            _ => None,
        }
    }

    fn literal(&mut self, word: &[u8]) -> bool {
        if self.b[self.i..].starts_with(word) {
            self.i += word.len();
            true
        } else {
            false
        }
    }

    fn digits(&mut self) -> usize {
        let start = self.i;
        while self.i < self.b.len() && self.b[self.i].is_ascii_digit() {
            self.i += 1;
        }
        self.i - start
    }

    fn number(&mut self) -> bool {
        self.eat(b'-');
        if self.eat(b'0') {
            // a leading zero is a whole integer part
        } else if self.digits() == 0 {
            return false;
        }
        if self.eat(b'.') && self.digits() == 0 {
            return false;
        }
        if self.b.get(self.i).is_some_and(|c| *c == b'e' || *c == b'E') {
            self.i += 1;
            if !self.eat(b'+') {
                self.eat(b'-');
            }
            if self.digits() == 0 {
                return false;
            }
        }
        // A number must be followed by a delimiter or the end of input.
        !self
            .b
            .get(self.i)
            .is_some_and(|c| !matches!(c, b' ' | b'\t' | b'\n' | b'\r' | b',' | b'}' | b']'))
    }

    fn hex4(&self, at: usize) -> Option<u32> {
        let s = self.b.get(at..at + 4)?;
        let mut v = 0u32;
        for c in s {
            v = v * 16 + (*c as char).to_digit(16)?;
        }
        Some(v)
    }

    /// A string at self.i (an opening quote), unquoted like encoding/json.
    fn string(&mut self) -> Option<String> {
        self.i += 1;
        let mut out = String::new();
        let mut raw: Vec<u8> = Vec::new();
        loop {
            let c = *self.b.get(self.i)?;
            match c {
                b'"' => {
                    self.i += 1;
                    push_lossy(&mut out, &raw);
                    return Some(out);
                }
                b'\\' => {
                    push_lossy(&mut out, &raw);
                    raw.clear();
                    let e = *self.b.get(self.i + 1)?;
                    self.i += 2;
                    match e {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{8}'),
                        b'f' => out.push('\u{c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let r = self.hex4(self.i)?;
                            self.i += 4;
                            if (0xD800..0xE000).contains(&r) {
                                // utf16.DecodeRune with the next \u escape, if any.
                                let pair = if self.b.get(self.i..self.i + 2) == Some(b"\\u") {
                                    self.hex4(self.i + 2)
                                } else {
                                    None
                                };
                                match pair {
                                    Some(lo)
                                        if (0xD800..0xDC00).contains(&r)
                                            && (0xDC00..0xE000).contains(&lo) =>
                                    {
                                        let c = 0x10000 + ((r - 0xD800) << 10) + (lo - 0xDC00);
                                        out.push(char::from_u32(c)?);
                                        self.i += 6;
                                    }
                                    _ => out.push('\u{FFFD}'),
                                }
                            } else {
                                out.push(char::from_u32(r)?);
                            }
                        }
                        _ => return None,
                    }
                }
                0..=0x1F => return None,
                _ => {
                    raw.push(c);
                    self.i += 1;
                }
            }
        }
    }
}

/// Appends bytes as Go's string conversion through utf8.DecodeRune would:
/// every byte that does not start a valid sequence becomes one U+FFFD.
pub fn push_lossy(out: &mut String, bytes: &[u8]) {
    let mut i = 0;
    while i < bytes.len() {
        let mut taken = false;
        for len in 1..=4.min(bytes.len() - i) {
            if let Ok(s) = std::str::from_utf8(&bytes[i..i + len]) {
                out.push_str(s);
                i += len;
                taken = true;
                break;
            }
        }
        if !taken {
            out.push('\u{FFFD}');
            i += 1;
        }
    }
}

/// `string(bytes)` ranged over as runes: the lossy decoding above.
pub fn go_lossy(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len());
    push_lossy(&mut s, bytes);
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    const GO_VECTORS: &str = include_str!("../tests/gojson_go_vectors.txt");

    fn unhex(s: &str) -> Vec<u8> {
        hex::decode(s).unwrap()
    }

    #[test]
    fn decodes_like_go() {
        let create = [
            ("username", Kind::Str),
            ("password", Kind::Str),
            ("display_name", Kind::Str),
            ("email", Kind::Str),
            ("invite_code", Kind::Str),
        ];
        let login = [
            ("username", Kind::Str),
            ("password", Kind::Str),
            ("mfa_code", Kind::Str),
            ("reactivate", Kind::Bool),
        ];
        let mut n = 0;
        for line in GO_VECTORS.lines().filter(|l| !l.is_empty()) {
            let f: Vec<&str> = line.split('\t').collect();
            let body = unhex(f[1]);
            let spec: &[(&str, Kind)] = if f[0] == "create" { &create } else { &login };
            let (fields, err) = decode(&body, spec);
            let class = match err {
                Ok(()) => "ok",
                Err(DecodeError::Eof) => "eof",
                Err(DecodeError::Syntax) => "syntax",
                Err(DecodeError::Type) => "type",
            };
            assert_eq!(class, f[2], "{line}");
            for (i, (_, kind)) in spec.iter().enumerate() {
                match kind {
                    Kind::Str => assert_eq!(
                        fields[i].string().as_bytes(),
                        unhex(f[3 + i]),
                        "{line} field {i}"
                    ),
                    Kind::Bool => {
                        assert_eq!(fields[i].boolean(), f[3 + i] == "1", "{line} field {i}")
                    }
                    Kind::OptInt | Kind::OptStr | Kind::Int | Kind::OptBool => {
                        unreachable!("no pointers or ints in these structs")
                    }
                }
            }
            n += 1;
        }
        assert_eq!(n, 96);
    }

    fn on_stack<T: Send + 'static>(size: usize, f: impl FnOnce() -> T + Send + 'static) -> T {
        std::thread::Builder::new()
            .stack_size(size)
            .spawn(f)
            .unwrap()
            .join()
            .expect("the thread")
    }

    /// 10000 open containers and not one more, as encoding/json has it, on
    /// a stack no recursive parser could do it with.
    #[test]
    fn nesting_ends_where_gos_does() {
        const VECTORS: &str = include_str!("../tests/gojson_depth_go_vectors.txt");
        let mut n = 0;
        for line in VECTORS.lines() {
            let f: Vec<&str> = line.split('\t').collect();
            let depth: usize = f[2].parse().unwrap();
            let (open, inner, end, levels) = match f[0] {
                "arrays" => ("[", "", "]", depth),
                "arrays-scalar" => ("[", "1", "]", depth),
                "objects" => ("{\"a\":", "{}", "}", depth - 1),
                "objects-scalar" => ("{\"a\":", "1", "}", depth),
                "unclosed" => ("[", "", "", depth),
                other => panic!("{other}"),
            };
            // "login" puts one level less inside the request's own object.
            let nested = |n: usize| format!("{}{inner}{}", open.repeat(n), end.repeat(n));
            let body = match f[1] {
                "top" => nested(levels),
                _ => format!("{{\"username\":\"u\",\"zz\":{}}}", nested(levels - 1)),
            };
            let deep = depth > MAX_DEPTH;
            let got = on_stack(256 << 10, move || {
                let b = body.as_bytes();
                // Dropping what was parsed is not this test's.
                let keep = std::mem::forget::<Option<Value>>;
                let first = first_value(b).ok();
                let whole = parse_document(b);
                let class = |ok: bool| if ok { "ok" } else { "refused" };
                let (first_ok, whole_ok) = (class(first.is_some()), class(whole.is_some()));
                keep(first);
                keep(whole);
                (first_ok, whole_ok)
            });
            assert_eq!((got.0, got.1), (f[3], f[4]), "{}: {depth}", f[0]);
            n += 1;
            if f[1] == "login" {
                let body = format!("{{\"username\":\"u\",\"zz\":{}}}", nested(levels - 1));
                let (fields, spans, scan) = on_stack(WORKER_STACK, move || {
                    let b = body.as_bytes();
                    let d = decode(b, &[("username", Kind::Str)]);
                    let end = b.len();
                    (
                        d,
                        object_spans(b).is_some(),
                        scan_first(b) == Scan::Complete(end),
                    )
                });
                assert_eq!(fields.1.is_ok(), f[3] == "ok");
                assert_eq!(spans, f[5] == "ok");
                assert_eq!(scan, !deep);
            }
        }
        assert_eq!(n, 72);
    }

    /// What is left to recursion fits [`WORKER_STACK`] with room to spare:
    /// the drop, a copy, a comparison and the largest walker's frames.
    #[test]
    fn deep_values_fit_the_worker_stack() {
        let shapes = [("[", "]"), ("{\"a\":", "}"), ("[{\"a\":", "}]")];
        for (open, end) in shapes {
            let n = if open.len() > 5 {
                MAX_DEPTH / 2
            } else {
                MAX_DEPTH
            };
            let body = format!("{}1{}", open.repeat(n), end.repeat(n));
            on_stack(WORKER_STACK / 2, move || {
                let v = parse_document(body.as_bytes()).unwrap();
                assert!(v == v.clone());
                let a = crate::users::prefs::Any::from(v);
                assert!(!crate::users::prefs::marshal(&a).is_empty());
                assert!(crate::game::wire::remarshal(Some(&body)).is_some());
            });
        }
    }

    #[test]
    fn lossy_replaces_each_bad_byte() {
        assert_eq!(go_lossy(b"\xe2\x82a"), "\u{FFFD}\u{FFFD}a");
        assert_eq!(go_lossy("ü".as_bytes()), "ü");
    }
}
