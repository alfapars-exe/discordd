//! multipart/form-data parsing as Go 1.27 runs it for an upload handler:
//! pkg.LimitedParseMultipartForm(N) (server/pkg/multipart.go) around
//! Request.ParseMultipartForm, mime/multipart's Reader and ReadForm,
//! textproto's MIME header reader and internal/mediatype.
//!
//! The body is read whole, through Go's MaxBytesReader cap, and then walked
//! with the reader's rules: the boundary from the Content-Type, the preamble,
//! LF-only bodies, the 4096-byte line buffer of the boundary lines, the part
//! header grammar, quoted-printable parts, the 1000-part and 10000-header
//! limits, parts without a form name skipped, and a part with a filename
//! kept as a file. Every failure is one error: the handlers answer it with
//! the same 400 whatever went wrong.

use crate::web::Ctx;
use futures_util::StreamExt;
use std::collections::HashMap;

/// pkg.multipartHeaderOverhead.
pub const HEADER_OVERHEAD: i64 = 1 << 20;
/// mime/multipart peekBufferSize (the bufio.Reader size).
const PEEK_BUFFER: usize = 4096;
const MAX_PARTS: usize = 1000;
const MAX_HEADERS: i64 = 10000;

/// One file part of the form (multipart.FileHeader with its content).
#[derive(Debug, Clone)]
pub struct FilePart {
    /// FileHeader.Filename: filepath.Base of the filename parameter.
    pub filename: String,
    /// The part's MIME header, canonical keys, values in order.
    pub header: Vec<(String, String)>,
    pub data: Vec<u8>,
}

impl FilePart {
    /// FileHeader.Size.
    pub fn size(&self) -> i64 {
        self.data.len() as i64
    }

    /// textproto.MIMEHeader.Get.
    pub fn header_get(&self, key: &str) -> &str {
        let key = canonical_key(key.as_bytes()).0;
        self.header
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v.as_str())
            .unwrap_or("")
    }
}

/// multipart.Form.
#[derive(Debug, Default)]
pub struct Form {
    pub values: HashMap<String, Vec<String>>,
    pub files: HashMap<String, Vec<FilePart>>,
    /// The first value of a key as the bytes Go keeps in its string, held
    /// only when they are not UTF-8 (`values` has them decoded lossily).
    pub raw_first: HashMap<String, Vec<u8>>,
}

impl Form {
    /// handlers.formField: the first body value of key, "" when absent.
    pub fn value(&self, key: &str) -> &str {
        self.values
            .get(key)
            .and_then(|v| v.first())
            .map(String::as_str)
            .unwrap_or("")
    }

    /// The first body value of key as Go's string holds it: the bytes as
    /// sent, which need not be UTF-8.
    pub fn value_bytes(&self, key: &str) -> &[u8] {
        match self.raw_first.get(key) {
            Some(raw) => raw,
            None => self.value(key).as_bytes(),
        }
    }

    /// r.FormFile(key): the first file of key.
    pub fn file(&self, key: &str) -> Option<&FilePart> {
        self.files.get(key).and_then(|v| v.first())
    }

    /// Every file of every field, as LimitedParseMultipartFormN counts them.
    pub fn file_count(&self) -> usize {
        self.files.values().map(Vec::len).sum()
    }
}

/// Why a parse failed. Handlers map both to their own text.
#[derive(Debug, PartialEq, Eq)]
pub enum ParseError {
    /// Anything ParseMultipartForm or the MaxBytesReader refused.
    Invalid,
    /// LimitedParseMultipartFormN: "too many files (max n)".
    TooManyFiles(usize),
}

/// pkg.LimitedParseMultipartForm(w, r, maxBytes).
pub async fn parse_limited(ctx: &mut Ctx, max_bytes: i64) -> Result<Form, ParseError> {
    parse(ctx, max_bytes.saturating_add(HEADER_OVERHEAD), max_bytes).await
}

#[allow(dead_code)] // for the multipart message sends
/// pkg.LimitedParseMultipartFormN(w, r, maxBytesPerFile, n): a cap of
/// per-file × n + 1 MiB, then the file count over every field name.
pub async fn parse_limited_n(
    ctx: &mut Ctx,
    max_bytes_per_file: i64,
    n: usize,
) -> Result<Form, ParseError> {
    let n = n.max(1);
    let cap = max_bytes_per_file
        .saturating_mul(n as i64)
        .saturating_add(HEADER_OVERHEAD);
    let form = parse(ctx, cap, max_bytes_per_file).await?;
    if form.file_count() > n {
        return Err(ParseError::TooManyFiles(n));
    }
    Ok(form)
}

async fn parse(ctx: &mut Ctx, cap: i64, max_memory: i64) -> Result<Form, ParseError> {
    let content_type = ctx
        .request
        .headers()
        .get("content-type")
        .map(|v| crate::gojson::go_lossy(v.as_bytes()))
        .unwrap_or_default();
    // ParseForm first: a bad query string is returned once the form parsed.
    let query_ok = query_parses(ctx.request.uri().query());
    let boundary = boundary_of(&content_type).ok_or(ParseError::Invalid)?;
    let (body, cut) = read_capped(ctx, cap).await.ok_or(ParseError::Invalid)?;
    let form = read_form(&body, boundary.as_bytes(), max_memory, cut).ok_or(ParseError::Invalid)?;
    if !query_ok {
        return Err(ParseError::Invalid);
    }
    Ok(form)
}

/// The body through http.MaxBytesReader(cap): at most `cap` bytes, and
/// whether more followed. The reader hands out the bytes under the cap
/// before its error, so a form that ends inside the cap still parses and
/// only a parser that needs more input fails. None is a failed read.
async fn read_capped(ctx: &mut Ctx, cap: i64) -> Option<(Vec<u8>, bool)> {
    let cap = usize::try_from(cap.max(0)).unwrap_or(usize::MAX);
    let body = std::mem::replace(ctx.request.body_mut(), axum::body::Body::empty());
    let mut stream = body.into_data_stream();
    let mut out = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.ok()?;
        if out.len() + chunk.len() > cap {
            let room = cap - out.len();
            out.extend_from_slice(&chunk[..room]);
            return Some((out, true));
        }
        out.extend_from_slice(&chunk);
    }
    Some((out, false))
}

/// url.ParseQuery's error: a ';' in a pair or a malformed escape.
fn query_parses(raw: Option<&str>) -> bool {
    let unescapes = |s: &str| {
        let b = s.as_bytes();
        let mut i = 0;
        while i < b.len() {
            if b[i] == b'%' {
                let ok =
                    b.len() > i + 2 && b[i + 1].is_ascii_hexdigit() && b[i + 2].is_ascii_hexdigit();
                if !ok {
                    return false;
                }
                i += 3;
            } else {
                i += 1;
            }
        }
        true
    };
    raw.unwrap_or("").split('&').all(|pair| {
        if pair.is_empty() {
            return true;
        }
        if pair.contains(';') {
            return false;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        unescapes(k) && unescapes(v)
    })
}

/// Request.multipartReader: multipart/form-data with a boundary parameter.
fn boundary_of(content_type: &str) -> Option<String> {
    if content_type.is_empty() {
        return None;
    }
    let (media, params) = media_parse(content_type)?;
    if media != "multipart/form-data" {
        return None;
    }
    let mut set = [Param::new("boundary", false)];
    parse_params(params, &mut set)?;
    if !set[0].is_set {
        return None;
    }
    Some(set[0].value.clone())
}

// ---------------------------------------------------------------- internal/mediatype

fn is_token_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`{|}~".contains(&c)
}

fn is_tspecial(c: u8) -> bool {
    b"()<>@,;:\\\"/[]?=".contains(&c)
}

fn consume_token(v: &str) -> (&str, &str) {
    let i = v.bytes().position(|c| !is_token_char(c)).unwrap_or(v.len());
    (&v[..i], &v[i..])
}

/// mediatype.Parse: the lower-cased type and the raw parameter text.
pub fn media_parse(v: &str) -> Option<(String, &str)> {
    let (base, params) = match v.find(';') {
        Some(i) => (&v[..i], &v[i..]),
        None => (v, ""),
    };
    let media = base.to_lowercase().trim().to_string();
    let (typ, rest) = consume_token(&media);
    if typ.is_empty() {
        return None;
    }
    if !rest.is_empty() {
        let rest = rest.strip_prefix('/')?;
        let (sub, rest) = consume_token(rest);
        if sub.is_empty() || !rest.is_empty() {
            return None;
        }
    }
    Some((media, params))
}

fn trim_left_space(s: &str) -> &str {
    s.trim_start()
}

fn consume_value(v: &str) -> (String, &str) {
    if v.is_empty() {
        return (String::new(), v);
    }
    if !v.starts_with('"') {
        let (t, rest) = consume_token(v);
        return (t.to_string(), rest);
    }
    let b = v.as_bytes();
    let mut out: Vec<u8> = Vec::new();
    let mut i = 1;
    while i < b.len() {
        let r = b[i];
        if r == b'"' {
            return (String::from_utf8_lossy(&out).into_owned(), &v[i + 1..]);
        }
        if r == b'\\' && i + 1 < b.len() && is_tspecial(b[i + 1]) {
            out.push(b[i + 1]);
            i += 2;
            continue;
        }
        if r == b'\r' || r == b'\n' {
            return (String::new(), v);
        }
        out.push(r);
        i += 1;
    }
    (String::new(), v)
}

/// consumeMediaParam: (name, value, rest); an empty name leaves v whole.
fn consume_param(v: &str) -> (String, String, &str) {
    let rest = trim_left_space(v);
    let Some(rest) = rest.strip_prefix(';') else {
        return (String::new(), String::new(), v);
    };
    let rest = trim_left_space(rest);
    let (param, rest) = consume_token(rest);
    let param = param.to_lowercase();
    if param.is_empty() {
        return (String::new(), String::new(), v);
    }
    let rest = trim_left_space(rest);
    let Some(rest) = rest.strip_prefix('=') else {
        return (String::new(), String::new(), v);
    };
    let rest = trim_left_space(rest);
    let (value, rest2) = consume_value(rest);
    if value.is_empty() && rest2.len() == rest.len() {
        return (String::new(), String::new(), v);
    }
    (param, value, rest2)
}

pub struct Param {
    name: &'static str,
    allow_ext: bool,
    pub is_set: bool,
    pub value: String,
    ext_value: String,
    ext_is_set: bool,
}

impl Param {
    pub fn new(name: &'static str, allow_ext: bool) -> Self {
        Param {
            name,
            allow_ext,
            is_set: false,
            value: String::new(),
            ext_value: String::new(),
            ext_is_set: false,
        }
    }
}

/// mediatype.ParseParams: None on a malformed or conflicting parameter.
pub fn parse_params(mut v: &str, params: &mut [Param]) -> Option<()> {
    loop {
        let t = trim_left_space(v);
        if t.is_empty() {
            break;
        }
        let (name, val, rest) = consume_param(t);
        if name.is_empty() {
            if rest.trim() == ";" {
                break;
            }
            return None;
        }
        v = rest;
        let (name, is_ext) = match name.strip_suffix('*') {
            Some(n) => (n.to_string(), true),
            None => (name, false),
        };
        if let Some(p) = params.iter_mut().find(|p| p.name == name) {
            if is_ext {
                if p.allow_ext {
                    if p.ext_is_set && p.ext_value != val {
                        return None;
                    }
                    p.ext_value = val;
                    p.ext_is_set = true;
                }
            } else {
                if p.is_set && p.value != val {
                    return None;
                }
                p.value = val;
                p.is_set = true;
            }
        }
    }
    for p in params.iter_mut() {
        if p.ext_is_set
            && let Some(dec) = decode_ext_value(&p.ext_value)
        {
            p.value = dec;
            p.is_set = true;
        }
    }
    Some(())
}

fn decode_ext_value(v: &str) -> Option<String> {
    let (charset, rest) = v.split_once('\'')?;
    let (_, value) = rest.split_once('\'')?;
    if !matches!(charset.to_lowercase().as_str(), "us-ascii" | "utf-8") {
        return None;
    }
    let b = value.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            if i + 2 >= b.len() || !b[i + 1].is_ascii_hexdigit() || !b[i + 2].is_ascii_hexdigit() {
                return None;
            }
            let hex = |c: u8| (c as char).to_digit(16).unwrap_or(0) as u8;
            out.push(hex(b[i + 1]) << 4 | hex(b[i + 2]));
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    Some(crate::gojson::go_lossy(&out))
}

// ---------------------------------------------------------------- path/filepath.Base

fn is_sep(c: u8) -> bool {
    c == b'/' || (cfg!(windows) && c == b'\\')
}

/// filepath.Base as the Go binary's platform runs it.
pub fn filepath_base(path: &str) -> String {
    if path.is_empty() {
        return ".".into();
    }
    let mut p = path;
    while let Some(&last) = p.as_bytes().last() {
        if !is_sep(last) {
            break;
        }
        p = &p[..p.len() - 1];
    }
    if cfg!(windows) {
        p = &p[volume_len(p)..];
    }
    if let Some(i) = p.bytes().rposition(is_sep) {
        p = &p[i + 1..];
    }
    if p.is_empty() {
        return if cfg!(windows) {
            "\\".into()
        } else {
            "/".into()
        };
    }
    p.to_string()
}

/// filepath.VolumeName's length on Windows: "C:" or a UNC \\host\share.
fn volume_len(p: &str) -> usize {
    let b = p.as_bytes();
    if b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic() {
        return 2;
    }
    if b.len() > 2 && is_sep(b[0]) && is_sep(b[1]) && !is_sep(b[2]) && b[2] != b'.' {
        // \\host\share
        let mut n = 3;
        while n < b.len() && !is_sep(b[n]) {
            n += 1;
        }
        if n < b.len() {
            n += 1;
            while n < b.len() && !is_sep(b[n]) {
                n += 1;
            }
            return n;
        }
    }
    0
}

// ---------------------------------------------------------------- textproto

fn valid_field_byte(c: u8) -> bool {
    c.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&c)
}

fn valid_value_byte(c: u8) -> bool {
    c >= 0x80 || (c >= 0x20 && c != 0x7f) || c == b'\t'
}

/// canonicalMIMEHeaderKey: (key, ok).
fn canonical_key(a: &[u8]) -> (String, bool) {
    if a.is_empty() {
        return (String::new(), false);
    }
    let mut no_canon = false;
    for &c in a {
        if valid_field_byte(c) {
            continue;
        }
        if c == b' ' {
            no_canon = true;
            continue;
        }
        return (String::from_utf8_lossy(a).into_owned(), false);
    }
    if no_canon {
        return (String::from_utf8_lossy(a).into_owned(), true);
    }
    let mut upper = true;
    let out: Vec<u8> = a
        .iter()
        .map(|&c| {
            let c = if upper {
                c.to_ascii_uppercase()
            } else {
                c.to_ascii_lowercase()
            };
            upper = c == b'-';
            c
        })
        .collect();
    (String::from_utf8_lossy(&out).into_owned(), true)
}

fn trim_sp(mut s: &[u8]) -> &[u8] {
    while let [b' ' | b'\t', rest @ ..] = s {
        s = rest;
    }
    while let [rest @ .., b' ' | b'\t'] = s {
        s = rest;
    }
    s
}

/// A cursor over the body, as the bufio.Reader the parser reads through.
struct Cursor<'a> {
    buf: &'a [u8],
    pos: usize,
    /// The body ran past the MaxBytesReader cap: what follows `buf` is the
    /// reader's error, not io.EOF.
    cut: bool,
}

impl<'a> Cursor<'a> {
    /// bufio.Reader.ReadSlice('\n') with the 4096-byte buffer: (line,
    /// hit_eof); None once a line overflows the buffer or the read fails.
    fn read_slice(&mut self) -> Option<(&'a [u8], bool)> {
        let rest = &self.buf[self.pos..];
        match rest.iter().position(|&c| c == b'\n') {
            Some(i) if i < PEEK_BUFFER => {
                self.pos += i + 1;
                Some((&rest[..=i], false))
            }
            Some(_) => None,
            None if rest.len() >= PEEK_BUFFER || self.cut => None,
            None => {
                self.pos = self.buf.len();
                Some((rest, true))
            }
        }
    }

    /// textproto readLineSlice: a line without its "\n" / "\r\n"; the last
    /// line may end at the end of the input. None once nothing is left.
    fn read_line(&mut self) -> Option<&'a [u8]> {
        let rest = &self.buf[self.pos..];
        if rest.is_empty() {
            return None;
        }
        let Some(i) = rest.iter().position(|&c| c == b'\n') else {
            self.pos = self.buf.len();
            return Some(rest);
        };
        self.pos += i + 1;
        let line = &rest[..i];
        Some(line.strip_suffix(b"\r").unwrap_or(line))
    }
}

/// How a part's header block failed to read.
#[derive(Debug, PartialEq, Eq)]
enum HeaderEnd {
    /// The input ended inside the block. textproto hands back io.EOF,
    /// which ReadForm takes for the end of the form: the parts read so far
    /// are the form.
    Eof,
    Refused,
}

/// textproto's per-entry cost of a header key and of a form field.
const MAP_ENTRY_OVERHEAD: i64 = 200;

/// readMIMEHeader(r, maxMemory, maxHeaders): `max_memory` is what is left
/// of ReadForm's memory budget, `max_headers` of its header budget.
fn read_mime_header(
    cur: &mut Cursor,
    max_memory: i64,
    max_headers: i64,
) -> Result<Vec<(String, String)>, HeaderEnd> {
    use HeaderEnd::Refused;
    if max_memory < 0 {
        return Err(Refused);
    }
    let mut out: Vec<(String, String)> = Vec::new();
    let mut memory = max_memory;
    let mut budget = max_headers;
    let lwsp_next = |cur: &Cursor| matches!(cur.buf.get(cur.pos), Some(b' ' | b'\t'));
    if lwsp_next(cur) {
        return Err(Refused);
    }
    loop {
        // readContinuedLineSlice(maxMemory, mustHaveFieldNameColon).
        let Some(first) = cur.read_line() else {
            // The cap's error is not io.EOF.
            return Err(if cur.cut { Refused } else { HeaderEnd::Eof });
        };
        if first.len() as i64 > memory {
            return Err(Refused);
        }
        if first.is_empty() {
            return Ok(out);
        }
        if !first.contains(&b':') {
            return Err(Refused);
        }
        let mut kv = trim_sp(first).to_vec();
        if lwsp_next(cur) {
            let lim = memory - kv.len() as i64;
            while lwsp_next(cur) {
                kv.push(b' ');
                if kv.len() as i64 >= lim {
                    return Err(Refused);
                }
                let Some(mut cont) = cur.read_line() else {
                    break;
                };
                // skipSpace, then readLineSlice with what is left of lim.
                while let [b' ' | b'\t', rest @ ..] = cont {
                    cont = rest;
                }
                if cont.len() as i64 > lim - kv.len() as i64 {
                    return Err(Refused);
                }
                kv.extend_from_slice(trim_sp(cont));
            }
        }
        let colon = kv.iter().position(|&c| c == b':').ok_or(Refused)?;
        let (k, v) = (&kv[..colon], &kv[colon + 1..]);
        let (key, ok) = canonical_key(k);
        if !ok || !v.iter().all(|&c| valid_value_byte(c)) {
            return Err(Refused);
        }
        budget -= 1;
        if budget < 0 {
            return Err(Refused);
        }
        let mut value = v;
        while let [b' ' | b'\t', rest @ ..] = value {
            value = rest;
        }
        if !out.iter().any(|(seen, _)| *seen == key) {
            memory -= key.len() as i64 + MAP_ENTRY_OVERHEAD;
        }
        memory -= value.len() as i64;
        if memory < 0 {
            return Err(Refused);
        }
        out.push((key, crate::gojson::go_lossy(value)));
    }
}

/// matchAfterPrefix over a whole body (the read error is EOF at the end).
fn match_after_prefix(buf: &[u8], prefix_len: usize) -> i8 {
    if buf.len() == prefix_len {
        return 1;
    }
    let c = buf[prefix_len];
    if matches!(c, b' ' | b'\t' | b'\r' | b'\n') {
        return 1;
    }
    if c == b'-' {
        if buf.len() == prefix_len + 1 {
            return -1;
        }
        if buf[prefix_len + 1] == b'-' {
            return 1;
        }
    }
    -1
}

/// partReader over the rest of the body: the part's raw data, or None when
/// the body ends inside the part.
fn part_data<'a>(cur: &mut Cursor<'a>, dash: &[u8], nl_dash: &[u8]) -> Option<&'a [u8]> {
    let buf = &cur.buf[cur.pos..];
    if buf.starts_with(dash) && match_after_prefix(buf, dash.len()) == 1 {
        return Some(&buf[..0]);
    }
    let mut from = 0;
    while let Some(off) = find(&buf[from..], nl_dash) {
        let i = from + off;
        if match_after_prefix(&buf[i..], nl_dash.len()) == 1 {
            cur.pos += i;
            return Some(&buf[..i]);
        }
        from = i + nl_dash.len();
    }
    None
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    hay.windows(needle.len()).position(|w| w == needle)
}

/// mime/quotedprintable.Reader: None on a malformed escape.
fn quoted_printable(data: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(data.len());
    for raw in data.split_inclusive(|&c| c == b'\n') {
        let has_lf = raw.ends_with(b"\n");
        let mut line = raw;
        if has_lf {
            line = &line[..line.len() - 1];
            if line.ends_with(b"\r") {
                line = &line[..line.len() - 1];
            }
        }
        let trimmed = {
            let mut l = line;
            while let [rest @ .., b' ' | b'\t'] = l {
                l = rest;
            }
            l
        };
        let soft = trimmed.ends_with(b"=");
        let body = if soft {
            &trimmed[..trimmed.len() - 1]
        } else {
            trimmed
        };
        let mut i = 0;
        while i < body.len() {
            let c = body[i];
            if c == b'=' {
                if i + 2 >= body.len() {
                    return None;
                }
                let hex = |c: u8| match c {
                    b'0'..=b'9' => Some(c - b'0'),
                    b'A'..=b'F' => Some(c - b'A' + 10),
                    b'a'..=b'f' => Some(c - b'a' + 10),
                    _ => None,
                };
                match (hex(body[i + 1]), hex(body[i + 2])) {
                    (Some(h), Some(l)) => out.push(h << 4 | l),
                    _ => return None,
                }
                i += 3;
                continue;
            }
            if c == b'\t' || c == b'\r' || c == b'\n' || (b' '..=b'~').contains(&c) || c >= 0x80 {
                out.push(c);
            } else {
                return None;
            }
            i += 1;
        }
        if has_lf && !soft {
            out.extend_from_slice(b"\r\n");
        }
    }
    Some(out)
}

/// mime/multipart mimeHeaderSize: what a file part's header costs the
/// memory budget.
fn mime_header_size(header: &[(String, String)]) -> i64 {
    let mut size = 400;
    for (i, (key, value)) in header.iter().enumerate() {
        if !header[..i].iter().any(|(seen, _)| seen == key) {
            size += key.len() as i64 + MAP_ENTRY_OVERHEAD;
        }
        size += value.len() as i64;
    }
    size
}

/// Reader.ReadForm(maxMemory) over the body. `cut` says the body went on
/// past the bytes given here (the MaxBytesReader cap).
///
/// The memory budget is Go's: `max_memory` plus 10 MiB for everything kept
/// in memory (field names, values, file headers and the files that fit in
/// `max_memory` together); a form that needs more is refused. Files past
/// `max_memory` go to disk in Go and cost nothing here.
fn read_form(body: &[u8], boundary: &[u8], max_memory: i64, cut: bool) -> Option<Form> {
    if boundary.is_empty() {
        return None;
    }
    let max_memory = max_memory.max(0);
    let mut max_file_memory = if max_memory == i64::MAX {
        max_memory - 1
    } else {
        max_memory
    };
    let mut max_memory_bytes = max_memory
        .checked_add(10 << 20)
        .filter(|v| *v > 0)
        .unwrap_or(i64::MAX);
    let mut nl: &[u8] = b"\r\n";
    let mut dash = b"--".to_vec();
    dash.extend_from_slice(boundary);
    let mut dash_dash = dash.clone();
    dash_dash.extend_from_slice(b"--");
    let mut cur = Cursor {
        buf: body,
        pos: 0,
        cut,
    };
    let mut form = Form::default();
    let mut parts_read = 0usize;
    let mut max_parts = MAX_PARTS;
    let mut max_headers = MAX_HEADERS;
    let skip_lwsp = |mut b: &[u8]| -> Vec<u8> {
        while let [b' ' | b'\t', rest @ ..] = b {
            b = rest;
        }
        b.to_vec()
    };
    loop {
        // nextPart
        let mut expect_new = false;
        let header = loop {
            let (line, eof) = cur.read_slice()?;
            let is_final = |line: &[u8], nl: &[u8]| {
                line.starts_with(&dash_dash) && {
                    let rest = skip_lwsp(&line[dash_dash.len()..]);
                    rest.is_empty() || rest == nl
                }
            };
            if eof && is_final(line, nl) {
                return Some(form);
            }
            if eof {
                return None;
            }
            if line.starts_with(&dash) {
                let rest = skip_lwsp(&line[dash.len()..]);
                if parts_read == 0 && rest == b"\n" {
                    nl = b"\n";
                }
                if rest == nl {
                    parts_read += 1;
                    match read_mime_header(&mut cur, max_memory_bytes, max_headers) {
                        Ok(h) => break h,
                        Err(HeaderEnd::Eof) => return Some(form),
                        Err(HeaderEnd::Refused) => return None,
                    }
                }
            }
            if is_final(line, nl) {
                return Some(form);
            }
            if expect_new {
                return None;
            }
            if parts_read == 0 {
                continue;
            }
            if line == nl {
                expect_new = true;
                continue;
            }
            return None;
        };
        if max_parts == 0 {
            return None;
        }
        max_parts -= 1;
        let get = |key: &str| {
            header
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.as_str())
                .unwrap_or("")
        };
        let quoted = get("Content-Transfer-Encoding").eq_ignore_ascii_case("quoted-printable");
        let (name, filename) = content_disposition(get("Content-Disposition"));
        if name.is_empty() {
            // The next nextPart closes the part: its data is skipped, and
            // a body that ends inside it fails there.
            let mut nl_dash = nl.to_vec();
            nl_dash.extend_from_slice(&dash);
            part_data(&mut cur, &dash, &nl_dash)?;
            continue;
        }
        max_memory_bytes -= name.len() as i64 + MAP_ENTRY_OVERHEAD;
        if max_memory_bytes < 0 {
            return None;
        }
        let mut header_out = header.clone();
        if quoted {
            header_out.retain(|(k, _)| k != "Content-Transfer-Encoding");
        }
        if !filename.is_empty() {
            max_memory_bytes -= mime_header_size(&header_out) + MAP_ENTRY_OVERHEAD + 100;
            if max_memory_bytes < 0 {
                return None;
            }
        }
        let mut nl_dash = nl.to_vec();
        nl_dash.extend_from_slice(&dash);
        let raw = part_data(&mut cur, &dash, &nl_dash)?;
        let data = if quoted {
            quoted_printable(raw)?
        } else {
            raw.to_vec()
        };
        let size = data.len() as i64;
        if filename.is_empty() {
            // io.CopyN(&b, p, maxMemoryBytes+1): one byte past the budget
            // refuses the form.
            if size > max_memory_bytes {
                return None;
            }
            max_memory_bytes -= size;
            let values = form.values.entry(name.clone()).or_default();
            if values.is_empty() && std::str::from_utf8(&data).is_err() {
                form.raw_first.insert(name, data.clone());
            }
            values.push(crate::gojson::go_lossy(&data));
            continue;
        }
        max_headers -= header_out.len() as i64;
        if size <= max_file_memory {
            max_file_memory -= size;
            max_memory_bytes -= size;
        }
        form.files.entry(name).or_default().push(FilePart {
            filename,
            header: header_out,
            data,
        });
    }
}

/// Part.parseContentDisposition: (form name, file name).
fn content_disposition(v: &str) -> (String, String) {
    let Some((d, params)) = media_parse(v) else {
        return (String::new(), String::new());
    };
    let mut set = [Param::new("name", false), Param::new("filename", true)];
    if parse_params(params, &mut set).is_none() {
        return (String::new(), String::new());
    }
    let name = if d == "form-data" {
        set[0].value.clone()
    } else {
        String::new()
    };
    let file = if set[1].value.is_empty() {
        String::new()
    } else {
        filepath_base(&set[1].value)
    };
    (name, file)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form(body: &str) -> Option<Form> {
        read_form(body.as_bytes(), b"XB", 1 << 20, false)
    }

    #[test]
    fn reads_values_and_files() {
        let f = form(concat!(
            "preamble\r\n--XB\r\n",
            "Content-Disposition: form-data; name=\"display_name\"\r\n\r\n",
            "Party\r\n--XB\r\n",
            "Content-Disposition: form-data; name=\"file\"; filename=\"C:\\\\x\\\\a.png\"\r\n",
            "Content-Type: image/png\r\n\r\n",
            "PNG\r\n--XBnot\r\n--XB--\r\n",
        ))
        .unwrap();
        assert_eq!(f.value("display_name"), "Party");
        let file = f.file("file").unwrap();
        assert_eq!(file.data, b"PNG\r\n--XBnot");
        assert_eq!(file.header_get("content-type"), "image/png");
        if cfg!(windows) {
            assert_eq!(file.filename, "a.png");
        }
    }

    #[test]
    fn lf_only_and_refusals() {
        let f = form("--XB\nContent-Disposition: form-data; name=a\n\nv\n--XB--\n").unwrap();
        assert_eq!(f.value("a"), "v");
        assert!(form("--XB\r\nContent-Disposition: form-data; name=a\r\n\r\nv").is_none());
        assert!(form("--XB\r\nbad header\r\n\r\nv\r\n--XB--").is_none());
        // A part without a name is skipped.
        let f = form("--XB\r\nX-A: 1\r\n\r\nv\r\n--XB--").unwrap();
        assert!(f.values.is_empty());
        assert_eq!(
            boundary_of("multipart/form-data; boundary=\"a b\""),
            Some("a b".into())
        );
        assert_eq!(boundary_of("multipart/form-data"), None);
        assert_eq!(boundary_of("application/json; boundary=x"), None);
        assert_eq!(
            boundary_of("multipart/form-data; boundary=x; boundary=y"),
            None
        );
    }

    #[test]
    fn memory_budget_is_gos() {
        let field = |name: &str, len: usize| {
            format!(
                "--XB\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{}\r\n",
                "v".repeat(len)
            )
        };
        let file = |len: usize| {
            format!(
                "--XB\r\nContent-Disposition: form-data; name=\"f\"; filename=\"a\"\r\n\r\n{}\r\n",
                "d".repeat(len)
            )
        };
        let ten_mib = 10usize << 20;
        let read = |body: String, max: i64| read_form(body.as_bytes(), b"XB", max, false);
        // A value costs its name, 200 and its bytes out of max + 10 MiB.
        let fits = ten_mib + 100 - 1 - 200;
        assert!(read(field("a", fits) + "--XB--\r\n", 100).is_some());
        assert!(read(field("a", fits + 1) + "--XB--\r\n", 100).is_none());
        // Two values share the budget, and the second part's header must
        // fit what is left when it is read: its key, 200 and its value
        // (19 + 200 + 19), though only the name and 200 are then charged.
        let second = |first: usize| read(field("a", first) + &field("b", 0) + "--XB--\r\n", 100);
        assert!(second(fits - 238).is_some());
        assert!(second(fits - 237).is_none());
        // A file that fits in max_memory is charged, with its header
        // (400 + key 19 + 200 + value) and 300 more; a larger one goes to
        // disk in Go and costs only the header.
        let header_cost = 400 + 19 + 200 + "form-data; name=\"f\"; filename=\"a\"".len();
        let after_file = ten_mib + 100 - (1 + 200) - (header_cost + 300);
        // In memory (100 bytes fit max_memory 100): they leave the budget.
        let room = after_file - 100 - (1 + 200);
        assert!(read(file(100) + &field("a", room) + "--XB--\r\n", 100).is_some());
        assert!(read(file(100) + &field("a", room + 1) + "--XB--\r\n", 100).is_none());
        // On disk (101 bytes): they do not.
        let room = after_file - (1 + 200);
        assert!(read(file(101) + &field("a", room) + "--XB--\r\n", 100).is_some());
        assert!(read(file(101) + &field("a", room + 1) + "--XB--\r\n", 100).is_none());
        // A header block larger than what is left is refused.
        let big = format!(
            "--XB\r\nContent-Disposition: form-data; name=a\r\nX-Pad: {}\r\n\r\nv\r\n--XB--\r\n",
            "p".repeat(ten_mib + 200)
        );
        assert!(read(big, 100).is_none());
    }

    #[test]
    fn input_that_ends_in_a_header_block_ends_the_form() {
        let one = "--XB\r\nContent-Disposition: form-data; name=a\r\n\r\nv\r\n";
        let read = |body: String, cut: bool| read_form(body.as_bytes(), b"XB", 1 << 20, cut);
        // io.EOF from the header reader is ReadForm's end of the form.
        for tail in [
            "--XB\r\n",
            "--XB\r\nContent-Disposition: form-data; name=b",
            "--XB\r\nContent-Disposition: form-data; name=b\r\n",
            "--XB\r\nContent-Disposition: form-data; name=b\r\n continued",
        ] {
            let f = read(format!("{one}{tail}"), false).unwrap_or_else(|| panic!("{tail:?}"));
            assert_eq!(f.value("a"), "v");
            assert!(!f.values.contains_key("b"));
            // The same bytes followed by the cap's error are refused.
            assert!(read(format!("{one}{tail}"), true).is_none(), "{tail:?}");
        }
        // A part's data that ends without its boundary is an error.
        assert!(
            read(
                format!("{one}--XB\r\nContent-Disposition: form-data; name=b\r\n\r\nv"),
                false
            )
            .is_none()
        );
        // The final boundary inside the cap: what follows is never read.
        let f = read(format!("{one}--XB--\r\n"), true).unwrap();
        assert_eq!(f.value("a"), "v");
        // Without its line end the final boundary needs io.EOF.
        assert!(read(format!("{one}--XB--"), false).is_some());
        assert!(read(format!("{one}--XB--"), true).is_none());
    }

    #[test]
    fn keeps_the_bytes_of_a_value_that_is_not_utf8() {
        let mut body = b"--XB\r\nContent-Disposition: form-data; name=a\r\n\r\nx\xffy\r\n".to_vec();
        body.extend_from_slice(b"--XB\r\nContent-Disposition: form-data; name=a\r\n\r\n\xfe\r\n");
        body.extend_from_slice(
            b"--XB\r\nContent-Disposition: form-data; name=b\r\n\r\nok\r\n--XB--\r\n",
        );
        let f = read_form(&body, b"XB", 1 << 20, false).unwrap();
        assert_eq!(f.value("a"), "x\u{fffd}y");
        assert_eq!(f.value_bytes("a"), b"x\xffy");
        assert_eq!(f.value_bytes("b"), b"ok");
        assert_eq!(f.value_bytes("none"), b"");
        assert_eq!(f.raw_first.len(), 1);
    }

    #[test]
    fn extended_filename_and_qp() {
        let (n, f) = content_disposition("form-data; name=file; filename*=UTF-8''%C3%A7a.png");
        assert_eq!((n.as_str(), f.as_str()), ("file", "ça.png"));
        assert_eq!(quoted_printable(b"a=3Db=\r\nc").unwrap(), b"a=bc");
        assert!(quoted_printable(b"a=ZZ").is_none());
    }
}
