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
use std::sync::{Arc, OnceLock};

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
/// Only what is looked at is built. Parsing checks the whole text and keeps
/// it; a container reads its own members from there the first time it is
/// asked for them, and those that are containers wait in turn. So a field no
/// caller knows, and a container where a caller wants a scalar, costs its
/// text, as in Go, which steps over both.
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

/// The elements of an array, as a `Vec`.
pub type Items = Nested<Value>;

/// The members of an object in document order, as a `Vec`.
pub type Members = Nested<(String, Value)>;

/// What a container holds: a `Vec` once it is used as one, until then the
/// place in the text to read it from.
pub struct Nested<T: Part> {
    /// Boxed, so that a value that is not a container stays small.
    #[expect(clippy::box_collection)]
    list: OnceLock<Box<Vec<T>>>,
    /// None when the list did not come from a text, or was changed.
    place: Option<Place>,
}

/// An element of an array or a member of an object.
pub trait Part: Sized {
    /// Reads one from checked text; without `keep` the result is empty.
    fn read(p: &mut Parser, within: &Place, keep: bool) -> Self;
    fn into_value(self) -> Value;
}

impl Part for Value {
    fn read(p: &mut Parser, within: &Place, keep: bool) -> Value {
        p.ws();
        let at = p.i;
        let place = || Place {
            doc: within.doc.clone(),
            at: at as u32,
            depth: within.depth + 1,
        };
        let open = p.b[at];
        if !matches!(open, b'{' | b'[') {
            return p.scalar(keep).expect(CHECKED);
        }
        p.i = within.doc.end(at, within.depth + 1);
        match open {
            _ if !keep => Value::Null,
            b'{' => Value::Object(Nested::unread(place())),
            _ => Value::Array(Nested::unread(place())),
        }
    }
    fn into_value(self) -> Value {
        self
    }
}

impl Part for (String, Value) {
    fn read(p: &mut Parser, within: &Place, keep: bool) -> (String, Value) {
        let mut key = String::new();
        p.key(keep.then_some(&mut key)).expect(CHECKED);
        (key, Value::read(p, within, keep))
    }
    fn into_value(self) -> Value {
        self.1
    }
}

const CHECKED: &str = "a value whose text was checked";

/// The text of a parsed document.
struct Document {
    text: Box<[u8]>,
    /// Start and end of the containers whose depth is a multiple of
    /// [`MARKED`], but for short ones, in the order they start. Without them
    /// a walk down n levels would read the text of the last n times.
    marks: Vec<(u32, u32)>,
}

const MARKED: usize = 16;
/// A container shorter than this holds no marked one.
const SHORT: u32 = 2 * MARKED as u32;

impl Document {
    /// Where the container that starts at `at` ends; `depth` counts it.
    fn end(&self, at: usize, depth: u16) -> usize {
        let (mut i, mut open) = (at, 0);
        loop {
            match self.text[i] {
                b'"' => {
                    i += 1;
                    while self.text[i] != b'"' {
                        i += if self.text[i] == b'\\' { 2 } else { 1 };
                    }
                }
                b'{' | b'[' => {
                    let marked = (depth as usize + open)
                        .is_multiple_of(MARKED)
                        .then(|| self.marks.binary_search_by_key(&(i as u32), |m| m.0))
                        .and_then(Result::ok);
                    if let Some(m) = marked {
                        i = self.marks[m].1 as usize - 1;
                    } else {
                        open += 1;
                    }
                }
                b'}' | b']' => open -= 1,
                _ => {}
            }
            i += 1;
            if open == 0 {
                return i;
            }
        }
    }
}

/// Where in a document a container starts, and how many are open there with
/// it.
#[derive(Clone)]
pub struct Place {
    doc: Arc<Document>,
    at: u32,
    depth: u16,
}

impl Place {
    /// What the container holds at the offset `at` (0: its first), and the
    /// offset after it; None at the end.
    fn part<T: Part>(&self, at: usize, keep: bool) -> Option<(T, usize)> {
        let mut p = Parser {
            b: &self.doc.text,
            i: at.max(self.at as usize + 1),
        };
        p.ws();
        if matches!(p.b[p.i], b'}' | b']') {
            return None;
        }
        // Not before the first; the text was checked.
        p.eat(b',');
        Some((T::read(&mut p, self, keep), p.i))
    }

    fn parts<T: Part>(&self, keep: bool) -> impl Iterator<Item = T> {
        let mut at = 0;
        std::iter::from_fn(move || {
            let (part, next) = self.part(at, keep)?;
            at = next;
            Some(part)
        })
    }
}

impl<T: Part> Nested<T> {
    fn unread(place: Place) -> Self {
        Nested {
            list: OnceLock::new(),
            place: Some(place),
        }
    }

    /// Without reading the list for it.
    pub fn is_empty(&self) -> bool {
        match (self.list.get(), &self.place) {
            (Some(list), _) => list.is_empty(),
            (None, Some(place)) => place.part::<T>(0, false).is_none(),
            (None, None) => true,
        }
    }

    fn list(&self) -> &Vec<T> {
        self.list.get_or_init(|| {
            let mut list = Vec::new();
            if let Some(place) = &self.place {
                // Counted first: a list that grows holds up to three times
                // its size.
                list.reserve_exact(place.parts::<T>(false).count());
                list.extend(place.parts(true));
            }
            Box::new(list)
        })
    }

    /// The list if it was read and is not empty: what a drop has to visit.
    fn held(&mut self) -> Option<&mut Vec<T>> {
        let list = self.list.get_mut()?;
        (!list.is_empty()).then_some(&mut **list)
    }
}

/// Drops values with what is nested in them, the containers from a list.
fn dismantle(values: impl Iterator<Item = Value>) {
    let holds = |v: &mut Value| match v {
        Value::Array(items) => items.held().is_some(),
        Value::Object(members) => members.held().is_some(),
        _ => false,
    };
    // What is left out has nothing nested and is dropped there.
    let keep = |mut v: Value| holds(&mut v).then_some(v);
    let mut rest: Vec<Value> = values.filter_map(keep).collect();
    while let Some(mut v) = rest.pop() {
        match &mut v {
            Value::Array(items) => {
                if let Some(list) = items.held() {
                    rest.extend(list.drain(..).filter_map(keep));
                }
            }
            Value::Object(members) => {
                if let Some(list) = members.held() {
                    rest.extend(list.drain(..).map(|(_, v)| v).filter_map(keep));
                }
            }
            _ => {}
        }
    }
}

impl<T: Part> Drop for Nested<T> {
    fn drop(&mut self) {
        if let Some(list) = self.held() {
            dismantle(list.drain(..).map(T::into_value));
        }
    }
}

impl<T: Part> Default for Nested<T> {
    fn default() -> Self {
        Vec::new().into()
    }
}

impl<T: Part> From<Vec<T>> for Nested<T> {
    fn from(v: Vec<T>) -> Self {
        Nested {
            list: OnceLock::from(Box::new(v)),
            place: None,
        }
    }
}

impl<T: Part> std::ops::Deref for Nested<T> {
    type Target = Vec<T>;
    fn deref(&self) -> &Vec<T> {
        self.list()
    }
}

impl<T: Part> std::ops::DerefMut for Nested<T> {
    fn deref_mut(&mut self) -> &mut Vec<T> {
        self.list();
        // From here on the text may say something else.
        self.place = None;
        self.list.get_mut().expect("just read")
    }
}

/// The parts of a container one by one, straight from the text if no one
/// asked for the list before.
pub struct Parts<T> {
    list: std::vec::IntoIter<T>,
    unread: Option<(Place, usize)>,
}

impl<T: Part> Iterator for Parts<T> {
    type Item = T;
    fn next(&mut self) -> Option<T> {
        let Some((place, at)) = &mut self.unread else {
            return self.list.next();
        };
        let (part, next) = place.part(*at, true)?;
        *at = next;
        Some(part)
    }
}

impl<T: Part> IntoIterator for Nested<T> {
    type Item = T;
    type IntoIter = Parts<T>;
    fn into_iter(mut self) -> Parts<T> {
        let list = self.list.get_mut().map(|list| std::mem::take(&mut **list));
        let unread = match list {
            Some(_) => None,
            None => self.place.take().map(|place| (place, 0)),
        };
        Parts {
            list: list.unwrap_or_default().into_iter(),
            unread,
        }
    }
}

impl<'a, T: Part> IntoIterator for &'a Nested<T> {
    type Item = &'a T;
    type IntoIter = std::slice::Iter<'a, T>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<T: Part + Clone> Clone for Nested<T> {
    fn clone(&self) -> Self {
        match &self.place {
            Some(place) => Nested::unread(place.clone()),
            None => self.list().clone().into(),
        }
    }
}

impl<T: Part + PartialEq> PartialEq for Nested<T> {
    fn eq(&self, other: &Self) -> bool {
        self.list() == other.list()
    }
}

impl<T: Part + std::fmt::Debug> std::fmt::Debug for Nested<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.list().fmt(f)
    }
}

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
        // Unchanged since it was parsed: a second reader of the same text.
        match self {
            Value::Array(items) if items.place.is_some() => return Value::Array(items.clone()),
            Value::Object(members) if members.place.is_some() => {
                return Value::Object(members.clone());
            }
            _ => {}
        }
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
                    Some(Open::Array(items)) => Value::Array(items.into()),
                    Some(Open::Object(members, _)) => Value::Object(members.into()),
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
    p.value().ok_or(DecodeError::Syntax)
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
    let value = p.value()?;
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
    match p.skip(0, None) {
        Some(()) => Scan::Complete(p.i),
        None if p.i >= body.len() => Scan::Incomplete,
        None => Scan::Syntax,
    }
}

/// The members of a top-level object document with each value's byte span,
/// as json.Unmarshal into map[string]json.RawMessage reads them (keys
/// unquoted, in document order, duplicates kept). None unless the whole
/// document is one object (`null` included: the map stays nil).
pub fn object_spans(body: &[u8]) -> Option<Vec<(String, std::ops::Range<usize>)>> {
    let mut p = Parser { b: body, i: 0 };
    p.skip(0, None)?;
    p.ws();
    if p.i != body.len() {
        return None;
    }
    p.i = 0;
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
        let mut key = String::new();
        p.key(Some(&mut key))?;
        p.ws();
        let start = p.i;
        p.skip(1, None)?;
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
    // Go too reads the value to its end before it fills anything.
    let start = p.i;
    if p.skip(0, None).is_none() {
        d.result = Err(DecodeError::Syntax);
        return d;
    }
    d.end = p.i;
    p.i = start;
    match body[start] {
        b'n' => return d,
        b'{' => p.i += 1,
        _ => {
            d.result = Err(DecodeError::Type);
            return d;
        }
    }
    p.ws();
    if p.eat(b'}') {
        return d;
    }
    let names: Vec<&str> = spec.iter().map(|(name, _)| *name).collect();
    loop {
        let mut key = String::new();
        p.key(Some(&mut key)).expect(CHECKED);
        p.ws();
        let index = field_index(&names, &key);
        d.unknown |= index.is_none();
        match index {
            // Every kind is a scalar: a container has no use but as an error.
            Some(index) if !matches!(p.b[p.i], b'{' | b'[') => {
                let value = p.scalar(true).expect(CHECKED);
                match fill(&mut d.fields[index], spec[index].1, value) {
                    Err(e) if d.result.is_ok() => d.result = Err(e),
                    _ => {}
                }
            }
            _ => {
                p.skip(1, None).expect(CHECKED);
                if index.is_some() && d.result.is_ok() {
                    d.result = Err(DecodeError::Type);
                }
            }
        }
        p.ws();
        if !p.eat(b',') {
            return d;
        }
    }
}

fn fill(field: &mut Field, kind: Kind, value: Value) -> Result<(), DecodeError> {
    match (kind, value) {
        (Kind::OptInt | Kind::OptStr | Kind::OptBool, Value::Null) => *field = Field::Unset,
        (_, Value::Null) => {}
        (Kind::OptInt | Kind::Int, Value::Num(n)) => {
            *field = Field::Int(go_int(&n).ok_or(DecodeError::Type)?)
        }
        (Kind::Str | Kind::OptStr, Value::Str(s)) => *field = Field::Str(s),
        (Kind::Bool | Kind::OptBool, Value::Bool(b)) => *field = Field::Bool(b),
        _ => return Err(DecodeError::Type),
    }
    Ok(())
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

pub struct Parser<'a> {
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

/// A container that has not ended, as [`Value::clone`] rebuilds it: an object
/// with the key its next value belongs to.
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

    /// The value here, all of it checked and what it holds left unread.
    /// Nothing but whitespace may stand before it.
    fn value(&mut self) -> Option<Value> {
        self.ws();
        let start = self.i;
        let mut marks = Vec::new();
        self.skip(0, Some(&mut marks))?;
        let open = self.b[start];
        if !matches!(open, b'{' | b'[') {
            self.i = start;
            return self.scalar(true);
        }
        marks.shrink_to_fit();
        let place = Place {
            doc: Arc::new(Document {
                text: self.b[start..self.i].into(),
                marks,
            }),
            at: 0,
            depth: 1,
        };
        Some(if open == b'{' {
            Value::Object(Nested::unread(place))
        } else {
            Value::Array(Nested::unread(place))
        })
    }

    /// Goes over one value, inside `depth` open containers, and builds
    /// nothing. The one reader of the grammar: whatever else reads a
    /// container reads what passed here. The containers opened are kept on a
    /// list, a byte each, not on the stack: encoding/json follows 10000 of
    /// them, more than a thread's stack holds. `marks` is filled as
    /// [`Document`] has it, from the start of the value.
    fn skip(&mut self, depth: usize, mut marks: Option<&mut Vec<(u32, u32)>>) -> Option<()> {
        self.ws();
        let start = self.i;
        // The offsets of a Document.
        if marks.is_some() && u32::try_from(self.b.len()).is_err() {
            return None;
        }
        let mut open: Vec<u8> = Vec::new();
        // The marks whose containers are open.
        let mut marked: Vec<usize> = Vec::new();
        loop {
            self.ws();
            match *self.b.get(self.i)? {
                c @ (b'{' | b'[') => {
                    // scanner.pushParseState: the 10001st is refused, empty
                    // or not.
                    if depth + open.len() >= MAX_DEPTH {
                        return None;
                    }
                    let end = c + 2;
                    open.push(end);
                    if let Some(marks) = &mut marks
                        && open.len().is_multiple_of(MARKED)
                    {
                        marked.push(marks.len());
                        marks.push(((self.i - start) as u32, 0));
                    }
                    self.i += 1;
                    self.ws();
                    if self.b.get(self.i) != Some(&end) {
                        if c == b'{' {
                            self.key(None)?;
                        }
                        continue;
                    }
                }
                _ => {
                    self.scalar(false)?;
                }
            }
            // The value ends its container as often as the text says so.
            loop {
                let Some(&end) = open.last() else {
                    return Some(());
                };
                self.ws();
                if self.eat(end) {
                    if let Some(marks) = &mut marks
                        && open.len().is_multiple_of(MARKED)
                    {
                        let m = marked.pop()?;
                        marks[m].1 = (self.i - start) as u32;
                        if marks[m].1 - marks[m].0 < SHORT {
                            marks.truncate(m);
                        }
                    }
                    open.pop();
                    continue;
                }
                if !self.eat(b',') {
                    return None;
                }
                if end == b'}' {
                    self.key(None)?;
                }
                break;
            }
        }
    }

    /// An object member's key and its colon.
    fn key(&mut self, out: Option<&mut String>) -> Option<()> {
        self.ws();
        if self.b.get(self.i) != Some(&b'"') {
            return None;
        }
        self.string(out)?;
        self.ws();
        self.eat(b':').then_some(())
    }

    /// A value that is no container; Null for all of them without `keep`.
    fn scalar(&mut self, keep: bool) -> Option<Value> {
        match *self.b.get(self.i)? {
            b'"' => {
                let mut s = String::new();
                self.string(keep.then_some(&mut s))?;
                Some(if keep { Value::Str(s) } else { Value::Null })
            }
            b't' => self.literal(b"true").then_some(Value::Bool(true)),
            b'f' => self.literal(b"false").then_some(Value::Bool(false)),
            b'n' => self.literal(b"null").then_some(Value::Null),
            b'-' | b'0'..=b'9' => {
                let start = self.i;
                self.number().then(|| match keep {
                    true => {
                        Value::Num(String::from_utf8_lossy(&self.b[start..self.i]).into_owned())
                    }
                    false => Value::Null,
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

    /// A string at self.i (an opening quote), unquoted like encoding/json
    /// into `out` if there is one.
    fn string(&mut self, mut out: Option<&mut String>) -> Option<()> {
        self.i += 1;
        // Where the bytes begin that stand for themselves.
        let mut plain = self.i;
        loop {
            let c = *self.b.get(self.i)?;
            match c {
                b'"' | b'\\' => {
                    if let Some(out) = &mut out {
                        push_lossy(out, &self.b[plain..self.i]);
                    }
                    self.i += 1;
                    if c == b'"' {
                        return Some(());
                    }
                    let c = self.escape()?;
                    if let Some(out) = &mut out {
                        out.push(c);
                    }
                    plain = self.i;
                }
                0..=0x1F => return None,
                _ => self.i += 1,
            }
        }
    }

    /// The rest of an escape after its backslash.
    fn escape(&mut self) -> Option<char> {
        let e = *self.b.get(self.i)?;
        self.i += 1;
        Some(match e {
            b'"' | b'\\' | b'/' => e as char,
            b'b' => '\u{8}',
            b'f' => '\u{c}',
            b'n' => '\n',
            b'r' => '\r',
            b't' => '\t',
            b'u' => {
                let Some(r) = self.hex4(self.i) else {
                    self.cut_inside(|rest| {
                        rest.len() < 4 && rest.iter().all(u8::is_ascii_hexdigit)
                    });
                    return None;
                };
                self.i += 4;
                if !(0xD800..0xE000).contains(&r) {
                    return char::from_u32(r);
                }
                // utf16.DecodeRune with the next \u escape, if any.
                let next = self.b.get(self.i..self.i + 2) == Some(b"\\u");
                match next.then(|| self.hex4(self.i + 2)).flatten() {
                    Some(lo) if r < 0xDC00 && (0xDC00..0xE000).contains(&lo) => {
                        self.i += 6;
                        char::from_u32(0x10000 + ((r - 0xD800) << 10) + (lo - 0xDC00))?
                    }
                    _ => '\u{FFFD}',
                }
            }
            _ => {
                self.i -= 1;
                return None;
            }
        })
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
                let any = v.into_any();
                // Changed, so the copy is built and not read again.
                assert!(any.clone() == any);
                assert!(parse_document(text.as_bytes()).unwrap() == any);
                assert_eq!(crate::game::wire::remarshal(Some(&body)), Some(text));
            });
        }
    }

    /// An eighth of the bodies of 8 MiB that cost a login up to 600 MiB when
    /// all of a body was built: values at the nesting limit, and as many containers as fit.
    fn heavy() -> [String; 3] {
        const LIMIT: usize = 1 << 20;
        let filled = |item: &str| {
            let n = LIMIT / (item.len() + 1);
            format!("[{}]", vec![item; n].join(","))
        };
        [
            filled(&nested("arrays", MAX_DEPTH - 2)),
            filled("[1]"),
            filled("[]"),
        ]
    }

    /// What no field takes is not built, wherever it stands: Go steps over
    /// it.
    #[test]
    fn a_body_costs_no_more_than_its_text() {
        use crate::ops::heap::peak;
        let spec = [("username", Kind::Str), ("password", Kind::Str)];
        for value in heavy() {
            let near = format!(r#"{{"zz":{value},"password":"p"}}"#);
            let known = format!(r#"{{"username":{value},"password":"p"}}"#);
            for (body, want) in [
                (&near, Ok(())),
                (&known, Err(DecodeError::Type)),
                (&value, Err(DecodeError::Type)),
            ] {
                let b = body.as_bytes();
                let small = |what: &str, bytes: usize| {
                    assert!(bytes < 64 << 10, "{what} {}...: {bytes}", &body[..20]);
                };
                let ((fields, got), bytes) = peak::of(|| decode(b, &spec));
                assert_eq!(got, want);
                let object = b[0] == b'{';
                assert_eq!(fields[1].string(), if object { "p" } else { "" });
                small("decode", bytes);
                small("scan", peak::of(|| scan_first(b)).1);
                small("spans", peak::of(|| object_spans(b)).1);
                // A parsed value holds the text, and what a caller looks at.
                let (v, bytes) = peak::of(|| {
                    let v = parse_document(b).unwrap();
                    if let Value::Object(members) = &v {
                        assert!(matches!(&members[0].1, Value::Array(_)));
                    }
                    v
                });
                assert!(bytes < b.len() * 3 / 2, "parsed: {bytes}");
                assert!(peak::of(|| v.clone()).1 < 1 << 10);
            }
        }
        assert!(size_of::<Value>() <= 40);
        // One by one, a list is never there as a whole either.
        let v = parse_document(heavy()[1].as_bytes()).unwrap();
        let Value::Array(items) = v else {
            unreachable!()
        };
        let (n, bytes) = peak::of(|| (!items.is_empty()).then(|| items.into_iter().count()));
        assert_eq!(n, Some((1 << 20) / 4));
        assert!(bytes < 1 << 10, "one by one: {bytes}");
    }

    /// The values a text is read as, level by level, against a reader that
    /// builds them at once.
    #[test]
    fn a_value_is_what_its_text_says() {
        // Whole documents of one-letter tokens; None at its end.
        fn read(b: &[u8], i: &mut usize) -> Value {
            let c = b[*i];
            *i += 1;
            match c {
                b'[' => {
                    let mut items = Vec::new();
                    while b[*i] != b']' {
                        items.push(read(b, i));
                        *i += (b[*i] == b',') as usize;
                    }
                    *i += 1;
                    Value::Array(items.into())
                }
                b'{' => {
                    let mut members = Vec::new();
                    while b[*i] != b'}' {
                        let key = b[*i + 1] as char;
                        *i += 4;
                        members.push((key.to_string(), read(b, i)));
                        *i += (b[*i] == b',') as usize;
                    }
                    *i += 1;
                    Value::Object(members.into())
                }
                b'"' => {
                    *i += 2;
                    Value::Str((b[*i - 2] as char).into())
                }
                digit => Value::Num((digit as char).into()),
            }
        }
        // Random trees about as deep as the marks are apart, a few times.
        let mut seed = 7u32;
        let mut rand = move |n: u32| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            (seed >> 16) % n
        };
        let mut deepest = 0;
        for _ in 0..300 {
            let mut text = String::new();
            let mut open: Vec<char> = Vec::new();
            loop {
                if open.last() == Some(&'}') {
                    text.push_str(["\"[\":", "\"}\":", "\"a\":"][rand(3) as usize]);
                }
                match rand(12) {
                    0..7 if open.len() < 70 => {
                        let end = [']', '}'][rand(2) as usize];
                        text.push(if end == ']' { '[' } else { '{' });
                        if rand(5) == 0 {
                            text.push(end);
                        } else {
                            open.push(end);
                            continue;
                        }
                    }
                    7..10 => text.push_str(["\"]\"", "\"{\"", "\"b\""][rand(3) as usize]),
                    _ => text.push('5'),
                }
                deepest = deepest.max(open.len());
                while let Some(end) = open.last() {
                    if rand(5) < 3 && text.len() < 3000 {
                        text.push(',');
                        break;
                    }
                    text.push(*end);
                    open.pop();
                }
                if open.is_empty() {
                    break;
                }
            }
            let whole = read(text.as_bytes(), &mut 0);
            let v = parse_document(text.as_bytes()).unwrap();
            // The copy is a reader of its own, then one of a changed value.
            assert!(v.clone() == whole, "{text}");
            assert!(v == whole, "{text}");
            // Taken apart unread.
            let parts = |v: Value| match v {
                Value::Array(items) => {
                    let none = items.is_empty();
                    let all: Vec<Value> = items.into_iter().collect();
                    assert_eq!(all.is_empty(), none, "{text}");
                    all
                }
                Value::Object(members) => members.into_iter().map(|m| m.1).collect(),
                v => vec![v],
            };
            assert!(parts(parse_document(text.as_bytes()).unwrap()) == parts(whole.clone()));
            assert_eq!(v.to_text(|n| Some(n.into())).unwrap(), text);
            assert!(v.clone().into_any() == whole.into_any().clone(), "{text}");
        }
        assert!(deepest > 3 * MARKED, "{deepest}");
    }

    /// The marks that keep a walk down from reading the text once a level:
    /// every sixteenth level has one, and short containers have none.
    #[test]
    fn deep_values_are_marked_and_short_ones_not() {
        let marks = |body: &str| match parse_document(body.as_bytes()).unwrap() {
            Value::Array(items) => {
                let doc = items.place.as_ref().unwrap().doc.clone();
                assert!(doc.marks.iter().all(|m| m.1 - m.0 >= SHORT));
                doc.marks.len()
            }
            _ => unreachable!(),
        };
        // The one at 10000 is empty, so short.
        assert_eq!(marks(&nested("arrays", MAX_DEPTH)), MAX_DEPTH / MARKED - 1);
        let siblings = format!(
            "{}{}[]{}",
            "[".repeat(15),
            "[],".repeat(999),
            "]".repeat(15)
        );
        assert_eq!(marks(&siblings), 0);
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
