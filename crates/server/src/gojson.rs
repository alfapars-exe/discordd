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

use crate::goresp::json_string;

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
///
/// A value may be [`MAX_DEPTH`] containers deep, where Go's stacks grow and
/// a thread's here does not. Nothing in this module uses a stack frame per
/// level: the containers take themselves apart from a list when dropped,
/// and a copy, a comparison and the debug form go over [`Value::steps`].
/// Code that follows a value down does the same; a function that calls
/// itself for a member needs a bound of its own.
pub enum Value {
    Null,
    Bool(bool),
    Str(String),
    Num(String),
    Array(Items),
    Object(Members),
}

/// The elements of an array, as a `Vec` (see [`Value`] for why it is not
/// one).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Items(Vec<Value>);

/// The members of an object in document order, as a `Vec`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Members(Vec<(String, Value)>);

/// Drops values with what is nested in them, the containers from a list.
fn dismantle(values: impl Iterator<Item = Value>) {
    let holds = |v: &Value| match v {
        Value::Array(items) => !items.is_empty(),
        Value::Object(members) => !members.is_empty(),
        _ => false,
    };
    // What `filter` leaves out has nothing nested and is dropped there.
    let mut rest: Vec<Value> = values.filter(holds).collect();
    while let Some(mut v) = rest.pop() {
        match &mut v {
            Value::Array(items) => rest.extend(items.0.drain(..).filter(holds)),
            Value::Object(members) => {
                rest.extend(members.0.drain(..).map(|(_, v)| v).filter(holds))
            }
            _ => {}
        }
    }
}

impl Drop for Items {
    fn drop(&mut self) {
        dismantle(self.0.drain(..));
    }
}

impl Drop for Members {
    fn drop(&mut self) {
        dismantle(self.0.drain(..).map(|(_, v)| v));
    }
}

macro_rules! vec_like {
    ($name:ident, $item:ty) => {
        impl From<Vec<$item>> for $name {
            fn from(v: Vec<$item>) -> Self {
                $name(v)
            }
        }
        impl std::ops::Deref for $name {
            type Target = Vec<$item>;
            fn deref(&self) -> &Vec<$item> {
                &self.0
            }
        }
        impl std::ops::DerefMut for $name {
            fn deref_mut(&mut self) -> &mut Vec<$item> {
                &mut self.0
            }
        }
        impl IntoIterator for $name {
            type Item = $item;
            type IntoIter = std::vec::IntoIter<$item>;
            fn into_iter(mut self) -> Self::IntoIter {
                std::mem::take(&mut self.0).into_iter()
            }
        }
        impl<'a> IntoIterator for &'a $name {
            type Item = &'a $item;
            type IntoIter = std::slice::Iter<'a, $item>;
            fn into_iter(self) -> Self::IntoIter {
                self.0.iter()
            }
        }
    };
}
vec_like!(Items, Value);
vec_like!(Members, (String, Value));

/// One step of [`Value::steps`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Step<'a> {
    Null,
    Bool(bool),
    Str(&'a str),
    Num(&'a str),
    Array,
    EndArray,
    Object,
    /// A member's name; its value follows.
    Key(&'a str),
    EndObject,
}

enum Level<'a> {
    Array(std::slice::Iter<'a, Value>),
    Object(std::slice::Iter<'a, (String, Value)>),
}

/// See [`Value::steps`].
pub struct Steps<'a> {
    value: Option<&'a Value>,
    open: Vec<Level<'a>>,
}

impl<'a> Iterator for Steps<'a> {
    type Item = Step<'a>;

    fn next(&mut self) -> Option<Step<'a>> {
        loop {
            if let Some(v) = self.value.take() {
                return Some(match v {
                    Value::Null => Step::Null,
                    Value::Bool(b) => Step::Bool(*b),
                    Value::Str(s) => Step::Str(s),
                    Value::Num(n) => Step::Num(n),
                    Value::Array(items) => {
                        self.open.push(Level::Array(items.iter()));
                        Step::Array
                    }
                    Value::Object(members) => {
                        self.open.push(Level::Object(members.iter()));
                        Step::Object
                    }
                });
            }
            let end = match self.open.last_mut()? {
                Level::Array(rest) => {
                    self.value = rest.next();
                    Step::EndArray
                }
                Level::Object(rest) => {
                    if let Some((key, v)) = rest.next() {
                        self.value = Some(v);
                        return Some(Step::Key(key));
                    }
                    Step::EndObject
                }
            };
            if self.value.is_none() {
                self.open.pop();
                return Some(end);
            }
        }
    }
}

impl Value {
    /// The value and all that is in it, in document order: a scalar is one
    /// step, a container opens, gives its content and ends.
    pub fn steps(&self) -> Steps<'_> {
        Steps {
            value: Some(self),
            open: Vec::new(),
        }
    }

    /// The value as Go's `any` holds it: a map per object, so the last of
    /// equal keys stays, and the keys sorted, as json.Marshal writes them.
    pub fn into_any(mut self) -> Value {
        let mut rest = vec![&mut self];
        while let Some(v) = rest.pop() {
            match v {
                Value::Array(items) => rest.extend(items.iter_mut()),
                Value::Object(members) => {
                    members.sort_by(|a, b| a.0.cmp(&b.0));
                    members.dedup_by(|later, kept| {
                        let same = later.0 == kept.0;
                        if same {
                            std::mem::swap(later, kept);
                        }
                        same
                    });
                    rest.extend(members.iter_mut().map(|(_, v)| v));
                }
                _ => {}
            }
        }
        self
    }

    /// json.Marshal's text of the value, its keys in the order they have.
    /// `number` writes a literal; None from it is the result.
    pub fn to_text(&self, number: impl Fn(&str) -> Option<String>) -> Option<String> {
        let mut out = String::new();
        // Whether what comes next in its container follows something.
        let mut after = false;
        for step in self.steps() {
            if after && !matches!(step, Step::EndArray | Step::EndObject) {
                out.push(',');
            }
            after = !matches!(step, Step::Array | Step::Object | Step::Key(_));
            match step {
                Step::Null => out.push_str("null"),
                Step::Bool(b) => out.push_str(if b { "true" } else { "false" }),
                Step::Str(s) => out.push_str(&json_string(s)),
                Step::Num(n) => out.push_str(&number(n)?),
                Step::Array => out.push('['),
                Step::EndArray => out.push(']'),
                Step::Object => out.push('{'),
                Step::Key(k) => {
                    out.push_str(&json_string(k));
                    out.push(':');
                }
                Step::EndObject => out.push('}'),
            }
        }
        Some(out)
    }
}

impl std::fmt::Debug for Value {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.steps()).finish()
    }
}

impl PartialEq for Value {
    fn eq(&self, other: &Value) -> bool {
        self.steps().eq(other.steps())
    }
}

impl Clone for Value {
    fn clone(&self) -> Value {
        let mut open: Vec<Open> = Vec::new();
        for step in self.steps() {
            let done = match step {
                Step::Null => Value::Null,
                Step::Bool(b) => Value::Bool(b),
                Step::Str(s) => Value::Str(s.to_string()),
                Step::Num(n) => Value::Num(n.to_string()),
                Step::Array => {
                    open.push(Open::Array(Vec::new()));
                    continue;
                }
                Step::Object => {
                    open.push(Open::Object(Vec::new(), String::new()));
                    continue;
                }
                Step::Key(k) => {
                    if let Some(Open::Object(_, key)) = open.last_mut() {
                        *key = k.to_string();
                    }
                    continue;
                }
                Step::EndArray | Step::EndObject => match open.pop() {
                    Some(Open::Array(items)) => Value::Array(Items(items)),
                    Some(Open::Object(members, _)) => Value::Object(Members(members)),
                    None => break,
                },
            };
            match open.last_mut() {
                None => return done,
                Some(Open::Array(items)) => items.push(done),
                Some(Open::Object(members, key)) => members.push((std::mem::take(key), done)),
            }
        }
        unreachable!("the steps of a value end with it")
    }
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

/// How many containers `raw` has open at its deepest point, as the scanner
/// counts them: brackets outside strings. One pass, no allocation.
pub fn nesting(raw: &[u8]) -> usize {
    let (mut depth, mut deepest, mut i) = (0usize, 0usize, 0usize);
    while i < raw.len() {
        match raw[i] {
            b'"' => {
                i += 1;
                while i < raw.len() && raw[i] != b'"' {
                    i += if raw[i] == b'\\' { 2 } else { 1 };
                }
            }
            b'{' | b'[' => {
                depth += 1;
                deepest = deepest.max(depth);
            }
            b'}' | b']' => depth = depth.saturating_sub(1),
            _ => {}
        }
        i += 1;
    }
    deepest
}

/// Whether json.Marshal writes the RawMessage `raw` inside `open` containers
/// of its own: the encoder counts both against the limit ("exceeded max
/// depth", encoding/json/jsontext/encode.go reformatObject, reformatArray).
pub fn marshals_within(raw: &[u8], open: usize) -> bool {
    open + nesting(raw) <= MAX_DEPTH
}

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
                        Value::Object(Members::default())
                    } else {
                        if !self.eat(b']') {
                            open.push(Open::Array(Vec::new()));
                            continue;
                        }
                        Value::Array(Items::default())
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
                        Value::Array(Items(items))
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
                        Value::Object(Members(members))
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
            self.cut_inside(|rest| word.starts_with(rest));
            false
        }
    }

    /// Moves to the end of the input when all that is left there passes: it is
    /// then the start of a token the input stops inside of, and a decoder
    /// would read on rather than report a syntax error.
    fn cut_inside(&mut self, starts: impl Fn(&[u8]) -> bool) {
        if starts(&self.b[self.i.min(self.b.len())..]) {
            self.i = self.b.len();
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
                    self.i += 1;
                    let e = *self.b.get(self.i)?;
                    self.i += 1;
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
                            let Some(r) = self.hex4(self.i) else {
                                self.cut_inside(|rest| {
                                    rest.len() < 4 && rest.iter().all(u8::is_ascii_hexdigit)
                                });
                                return None;
                            };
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
                        _ => {
                            self.i -= 1;
                            return None;
                        }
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
pub(crate) mod tests {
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

    /// A stack no function that calls itself once a level gets 10000 levels
    /// out of, optimized or not: an eighth of a runtime worker's.
    pub(crate) const SMALL: usize = 256 << 10;

    pub(crate) fn on_small_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
        std::thread::Builder::new()
            .stack_size(SMALL)
            .spawn(f)
            .unwrap()
            .join()
            .expect("the thread")
    }

    pub(crate) const SHAPES: [&str; 6] = [
        "arrays",
        "arrays-scalar",
        "objects",
        "objects-scalar",
        "mixed",
        "escapes",
    ];

    /// `depth` containers in each other: nest() in
    /// tools/gojson-depth-vectors.go.
    pub(crate) fn nested(shape: &str, depth: usize) -> String {
        let around = |open: &str, inner: &str, end: &str, n: usize| {
            format!("{}{inner}{}", open.repeat(n), end.repeat(n))
        };
        match shape {
            "arrays" => around("[", "", "]", depth),
            "arrays-scalar" => around("[", "1", "]", depth),
            "objects" => around("{\"a\":", "{}", "}", depth - 1),
            "objects-scalar" => around("{\"a\":", "1", "}", depth),
            "mixed" => {
                let level = |i: usize, array: &'static str, object: &'static str| {
                    if i.is_multiple_of(2) { array } else { object }
                };
                let open = (0..depth).map(|i| level(i, "[0,\"]\",", "{\"b\":\"[\",\"a\":"));
                let end = (0..depth).rev().map(|i| level(i, "]", "}"));
                open.chain(["null"]).chain(end).collect()
            }
            "escapes" => {
                let odd = around("[", r#""\ud83d\ude00\n{""#, "]", depth % 2);
                around(r#"{"\u005b\"[":["\\\"]}","#, &odd, "]}", depth / 2)
            }
            "unclosed" => "[".repeat(depth),
            other => panic!("{other}"),
        }
    }

    /// 10000 open containers and not one more, as encoding/json has it, for
    /// every reader here; what they parsed is dropped on the same stack.
    #[test]
    fn nesting_ends_where_gos_does() {
        const VECTORS: &str = include_str!("../tests/gojson_depth_go_vectors.txt");
        let (mut read, mut written) = (0, 0);
        for line in VECTORS.lines() {
            let f: Vec<&str> = line.split('\t').collect();
            let depth: usize = f[2].parse().unwrap();
            if f[0] == "marshal" {
                let raw = nested("mixed", depth);
                let fits = marshals_within(raw.as_bytes(), f[1].parse().unwrap());
                assert_eq!(fits, f[3] == "ok", "{line}");
                written += 1;
                continue;
            }
            // "login" and "within" put one level less inside the request's
            // own object.
            let body = match f[1] {
                "top" => nested(f[0], depth),
                "login" => format!("{{\"username\":\"u\",\"zz\":{}}}", nested(f[0], depth - 1)),
                "within" => format!(
                    "{{\"username\":\"u\",\"p\":[1,{{\"k\":[\"v\"]}}],\"zz\":{},\"password\":\"p\",\"q\":{{\"b\":[true]}}}} ",
                    nested(f[0], depth - 1)
                ),
                other => panic!("{other}"),
            };
            assert_eq!(nesting(body.as_bytes()), depth, "{line}");
            let end = body.trim_end().len();
            let (first, whole, spans, scan, login) = on_small_stack(move || {
                let b = body.as_bytes();
                (
                    first_value(b).is_ok(),
                    parse_document(b).is_some(),
                    object_spans(b).is_some(),
                    scan_first(b) == Scan::Complete(end),
                    decode(b, &[("username", Kind::Str), ("password", Kind::Str)]),
                )
            });
            assert_eq!((first, whole), (f[3] == "ok", f[4] == "ok"), "{line}");
            assert_eq!((spans, scan), (f[5] == "ok", f[3] == "ok"), "{line}");
            if f[1] != "top" {
                assert_eq!(login.1.is_ok(), f[3] == "ok", "{line}");
                let user = if f[3] == "ok" { "u" } else { "" };
                assert_eq!(login.0[0].string(), user, "{line}");
            }
            read += 1;
        }
        assert_eq!((read, written), (152, 24));
    }

    /// Whatever is done with a value as deep as Go takes one, on a small
    /// stack: a function here or in the callers that used a frame a level
    /// would end the test process.
    #[test]
    fn deep_values_need_no_stack() {
        for shape in SHAPES {
            let body = nested(shape, MAX_DEPTH);
            on_small_stack(move || {
                let v = parse_document(body.as_bytes()).unwrap();
                let copy = v.clone();
                assert!(v == copy);
                assert!(!format!("{v:?}").is_empty());
                let mut other = parse_document(body.as_bytes()).unwrap();
                match &mut other {
                    Value::Array(items) => items.push(Value::Null),
                    Value::Object(members) => members.push(("z".into(), Value::Null)),
                    _ => unreachable!(),
                }
                assert!(v != other);
                drop(copy);
                // Members taken out, the rest left to the iterator.
                if let Value::Array(items) = other {
                    let mut items = items.into_iter();
                    drop(items.next());
                }
                let plain = |n: &str| Some(n.to_string());
                let text = v.clone().into_any().to_text(plain).unwrap();
                assert!(parse_document(text.as_bytes()).unwrap() == v.into_any());
                assert_eq!(crate::game::wire::remarshal(Some(&body)), Some(text));
            });
        }
    }

    /// Input that stops inside a token is unfinished, not wrong: a body past
    /// its limit is then a 413 (jsontext/decode.go: io.ErrUnexpectedEOF).
    #[test]
    fn input_cut_anywhere_is_incomplete() {
        let whole = br#"{"a\u00e9\n":[true,false,null,-1.5e+3,"\ud83d\ude00\\\"x"],"b":{}}"#;
        assert_eq!(scan_first(whole), Scan::Complete(whole.len()));
        for n in 1..whole.len() {
            let cut = String::from_utf8_lossy(&whole[..n]);
            assert_eq!(scan_first(&whole[..n]), Scan::Incomplete, "{cut}");
        }
        for wrong in [
            r#"["\u00g"#,
            r#"["\u00g0"]"#,
            r#"["\x"#,
            "[tru]",
            "[trx",
            "[nul ",
        ] {
            assert_eq!(scan_first(wrong.as_bytes()), Scan::Syntax, "{wrong}");
        }
    }

    #[test]
    fn any_keeps_the_last_of_equal_keys_and_sorts() {
        let v =
            parse_document(br#"{"b":1,"a":{"y":[],"x":2,"y":[{"k":1,"k":2}]},"b":[3,{}],"":null}"#)
                .unwrap()
                .into_any();
        assert_eq!(
            v.to_text(|n| Some(n.into())).unwrap(),
            r#"{"":null,"a":{"x":2,"y":[{"k":2}]},"b":[3,{}]}"#
        );
        assert_eq!(v.to_text(|n| (n != "2").then(|| n.into())), None);
        assert!(v == v.clone());
        for (a, b) in [
            ("[]", "{}"),
            ("[1]", "[1.0]"),
            ("[[],1]", "[[1]]"),
            ("\"1\"", "1"),
        ] {
            assert!(parse_document(a.as_bytes()) != parse_document(b.as_bytes()));
        }
    }

    #[test]
    fn lossy_replaces_each_bad_byte() {
        assert_eq!(go_lossy(b"\xe2\x82a"), "\u{FFFD}\u{FFFD}a");
        assert_eq!(go_lossy("ü".as_bytes()), "ü");
    }
}
