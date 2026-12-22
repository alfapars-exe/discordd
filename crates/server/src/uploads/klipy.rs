//! The Klipy client of handlers/gif.go: `klipyHTTPClient` and
//! `fetchKlipyResults`, with net/http's client and default transport as that
//! code drives them.
//!
//! What Go does and this does too:
//!
//! - one `GET` over TLS to `api.klipy.com:443`, HTTP/1.1, with the three
//!   headers Go's transport writes (`Host`, `User-Agent: Go-http-client/1.1`,
//!   `Accept-Encoding: gzip`) and a gzip answer inflated;
//! - 10 seconds for the whole call: resolving, connecting, redirects and
//!   reading the body;
//! - at most two redirects (301, 302, 303, 307, 308 with a Location), each
//!   only to `https://api.klipy.com`, with the `Referer` Go adds and the
//!   `Authorization: Basic` it derives from a Location's userinfo;
//! - only a 200 counts; its body is read through a 1 MiB limit and only up
//!   to the end of the first JSON value, as json.Decoder does, with a
//!   syntax error known at the byte that makes it;
//! - the body reaches the decoder in the pieces Go's readers give it: a
//!   chunked body in reads that wait for a chunk to end or the decoder's
//!   buffer to fill, a gzip body in flate's 32 KiB windows with the tail of
//!   a member held until its trailer and what follows have been read. A
//!   read the timeout cuts still hands on what it holds, so a whole value
//!   inside a body that never ends is answered with a 200 after 10 seconds,
//!   as in Go;
//! - the value is decoded as encoding/json decodes into klipyAPIResponse
//!   (key matching, null handling, duplicate keys merging, type errors);
//! - connections are kept and reused as http.DefaultTransport keeps them:
//!   two idle ones at most, 90 seconds idle, a response left unread drained
//!   for up to 256 KiB and 50 ms, a request that fails on a reused
//!   connection before any answer byte sent again on another one;
//! - `HTTPS_PROXY` / `NO_PROXY` (http.ProxyFromEnvironment): a CONNECT
//!   tunnel through an `http://` proxy, with Go's CONNECT request.
//!
//! What differs is listed in parity-notes/w8-gif.md. The one that shows on
//! the wire: Go offers HTTP/2 and speaks it when Klipy picks it; this
//! client offers and speaks HTTP/1.1 only, which is what Go sends to a
//! server without HTTP/2. Also: the roots are webpki-roots rather than the
//! system store, addresses are tried one after another, and proxies with
//! credentials or another scheme are refused.
//!
//! The socket work is blocking; `fetch` runs it on the blocking pool.
//! Recorded Go behaviour: tests/klipy_go_golden.json, written by
//! tools/klipy_golden_test.go from tests/klipy_scenarios.json.

use crate::gojson::{self, Value};
use crate::msgextras::gourl::{self, Url};
use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

/// klipyBaseURL.
pub const BASE_URL: &str = "https://api.klipy.com";
const HOST: &str = "api.klipy.com";
const PORT: u16 = 443;
/// klipyHTTPClient.Timeout.
pub const TIMEOUT: Duration = Duration::from_secs(10);
/// The user agent net/http writes when the request sets none.
const USER_AGENT: &str = "Go-http-client/1.1";
/// io.LimitReader(resp.Body, 1<<20) in front of the JSON decoder.
const BODY_LIMIT: usize = 1 << 20;
/// io.LimitReader(resp.Body, 1024) for a non-200 answer's body.
const ERROR_BODY: usize = 1024;
/// client.go maxBodySlurpSize: read of a redirect's body before it is closed.
const REDIRECT_SLURP: usize = 2 << 10;
/// transport.go maxPostCloseReadBytes and maxPostCloseReadTime.
const DRAIN_BYTES: u64 = 256 << 10;
const DRAIN_TIME: Duration = Duration::from_millis(50);
/// http.DefaultMaxIdleConnsPerHost and DefaultTransport.IdleConnTimeout.
const MAX_IDLE: usize = 2;
const IDLE_TIMEOUT: Duration = Duration::from_secs(90);
/// Transport.maxHeaderResponseSize: all response heads of one request.
const MAX_HEAD: usize = 10 << 20;
/// bufio's buffer in front of a connection: the longest chunk-size line and
/// the longest trailer block the chunked reader accepts.
const LINE_BUFFER: usize = 4096;
/// Heads up to this size are checked line by line while they arrive.
const EARLY_HEAD_CHECK: usize = 64 << 10;

/// GifResult.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GifResult {
    pub id: String,
    pub title: String,
    pub preview_url: String,
    pub url: String,
    pub width: i64,
    pub height: i64,
}

/// fetchKlipyResults's results and has_next.
pub type Page = (Vec<GifResult>, bool);

// ---------------------------------------------------------------- JSON
// klipyAPIResponse and its parts, decoded as encoding/json does: a field is
// found by its exact name, else case-insensitively; `null` leaves a value
// alone and clears a pointer or slice; a second occurrence of a key decodes
// into what the first left (structs merge, a slice reuses its elements); a
// value of the wrong type fails the decode.

#[derive(Debug, Default, Clone)]
struct Media {
    url: String,
    width: i64,
    height: i64,
    size: i64,
}

#[derive(Debug, Default, Clone)]
struct Formats {
    gif: Option<Media>,
    webp: Option<Media>,
    mp4: Option<Media>,
}

#[derive(Debug, Default, Clone)]
struct Files {
    hd: Formats,
    md: Formats,
    sm: Formats,
    xs: Formats,
}

#[derive(Debug, Default, Clone)]
struct Item {
    id: i64,
    slug: String,
    title: String,
    file: Files,
}

/// klipyDataWrap. `items` is the slice's backing array: json's array decode
/// sets the length without clearing what an earlier, longer array left
/// behind, so elements past `len` are kept until the slice is reset.
#[derive(Debug, Default)]
struct DataWrap {
    items: Vec<Item>,
    len: usize,
    has_next: bool,
}

#[derive(Debug, Default)]
struct ApiResponse {
    result: bool,
    data: DataWrap,
}

type Decoded = Result<(), ()>;

fn set_string(v: &Value, to: &mut String) -> Decoded {
    match v {
        Value::Null => Ok(()),
        Value::Str(s) => {
            to.clone_from(s);
            Ok(())
        }
        _ => Err(()),
    }
}

fn set_int(v: &Value, to: &mut i64) -> Decoded {
    match v {
        Value::Null => Ok(()),
        Value::Num(literal) => {
            *to = gojson::go_int(literal).ok_or(())?;
            Ok(())
        }
        _ => Err(()),
    }
}

fn set_bool(v: &Value, to: &mut bool) -> Decoded {
    match v {
        Value::Null => Ok(()),
        Value::Bool(b) => {
            *to = *b;
            Ok(())
        }
        _ => Err(()),
    }
}

/// A struct value: `null` is a no-op, an object fills the named fields in
/// document order, anything else is a type error.
fn object<'a>(v: &'a Value, names: &[&str]) -> Result<Vec<(usize, &'a Value)>, ()> {
    match v {
        Value::Null => Ok(Vec::new()),
        Value::Object(members) => Ok(members
            .iter()
            .filter_map(|(k, val)| gojson::field_index(names, k).map(|i| (i, val)))
            .collect()),
        _ => Err(()),
    }
}

fn set_media(v: &Value, to: &mut Option<Media>) -> Decoded {
    if matches!(v, Value::Null) {
        *to = None;
        return Ok(());
    }
    let fields = object(v, &["url", "width", "height", "size"])?;
    let media = to.get_or_insert_with(Media::default);
    for (i, val) in fields {
        match i {
            0 => set_string(val, &mut media.url)?,
            1 => set_int(val, &mut media.width)?,
            2 => set_int(val, &mut media.height)?,
            _ => set_int(val, &mut media.size)?,
        }
    }
    Ok(())
}

fn set_formats(v: &Value, to: &mut Formats) -> Decoded {
    for (i, val) in object(v, &["gif", "webp", "mp4"])? {
        match i {
            0 => set_media(val, &mut to.gif)?,
            1 => set_media(val, &mut to.webp)?,
            _ => set_media(val, &mut to.mp4)?,
        }
    }
    Ok(())
}

fn set_files(v: &Value, to: &mut Files) -> Decoded {
    for (i, val) in object(v, &["hd", "md", "sm", "xs"])? {
        match i {
            0 => set_formats(val, &mut to.hd)?,
            1 => set_formats(val, &mut to.md)?,
            2 => set_formats(val, &mut to.sm)?,
            _ => set_formats(val, &mut to.xs)?,
        }
    }
    Ok(())
}

fn set_item(v: &Value, to: &mut Item) -> Decoded {
    for (i, val) in object(v, &["id", "slug", "title", "file"])? {
        match i {
            0 => set_int(val, &mut to.id)?,
            1 => set_string(val, &mut to.slug)?,
            2 => set_string(val, &mut to.title)?,
            _ => set_files(val, &mut to.file)?,
        }
    }
    Ok(())
}

fn set_items(v: &Value, to: &mut DataWrap) -> Decoded {
    match v {
        Value::Null => {
            to.items.clear();
            to.len = 0;
            Ok(())
        }
        Value::Array(values) => {
            for (i, val) in values.iter().enumerate() {
                if i >= to.items.len() {
                    to.items.push(Item::default());
                }
                set_item(val, &mut to.items[i])?;
            }
            to.len = values.len();
            if values.is_empty() {
                // reflect.MakeSlice(.., 0, 0): a fresh, empty slice.
                to.items.clear();
            }
            Ok(())
        }
        _ => Err(()),
    }
}

fn set_data(v: &Value, to: &mut DataWrap) -> Decoded {
    for (i, val) in object(v, &["data", "has_next"])? {
        match i {
            0 => set_items(val, to)?,
            _ => set_bool(val, &mut to.has_next)?,
        }
    }
    Ok(())
}

fn first_url(options: [Option<&Media>; 3]) -> &str {
    options
        .into_iter()
        .flatten()
        .map(|m| m.url.as_str())
        .find(|u| !u.is_empty())
        .unwrap_or("")
}

/// The tail of fetchKlipyResults: the decoded document into results.
fn page_of(document: &Value) -> Result<Page, String> {
    let mut resp = ApiResponse::default();
    let decoded = match document {
        Value::Null => Ok(()),
        Value::Object(_) => object(document, &["result", "data"]).and_then(|fields| {
            for (i, val) in fields {
                match i {
                    0 => set_bool(val, &mut resp.result)?,
                    _ => set_data(val, &mut resp.data)?,
                }
            }
            Ok(())
        }),
        _ => Err(()),
    };
    if decoded.is_err() {
        return Err("klipy response decode failed".into());
    }
    if !resp.result {
        return Err("klipy returned result=false".into());
    }
    let mut results = Vec::with_capacity(resp.data.len);
    for item in &resp.data.items[..resp.data.len] {
        let file = &item.file;
        // md for the message, then sm, then hd.
        let url = first_url([
            file.md.gif.as_ref(),
            file.sm.gif.as_ref(),
            file.hd.gif.as_ref(),
        ]);
        if url.is_empty() {
            continue;
        }
        // xs for the picker thumbnail, then sm, then the message URL.
        let mut preview = first_url([file.xs.gif.as_ref(), file.sm.gif.as_ref(), None]);
        if preview.is_empty() {
            preview = url;
        }
        let (width, height) = file.md.gif.as_ref().map_or((0, 0), |m| (m.width, m.height));
        results.push(GifResult {
            id: item.id.to_string(),
            title: item.title.clone(),
            preview_url: preview.to_string(),
            url: url.to_string(),
            width,
            height,
        });
    }
    Ok((results, resp.data.has_next))
}

/// encoding/json's scanner, as json.Decoder steps it over the body: a syntax
/// error is known at the byte that makes it, not at the end of the value.
#[derive(Clone, Copy)]
enum Js {
    BeginValue,
    BeginValueOrEmpty,
    BeginStringOrEmpty,
    BeginString,
    InString,
    Escape,
    EscapeHex(u8),
    EndValue,
    Neg,
    Zero,
    Int,
    Dot,
    Frac,
    Exp,
    ExpSign,
    ExpDigits,
    Literal(&'static [u8], usize),
}

enum Scan {
    Continue,
    /// An object or array closed at this byte and nothing is open.
    Closed,
    /// A number, string or literal at the top level ended before this byte.
    End,
    Error,
}

/// What is open: an object waiting for a key, an object waiting for a value
/// or its end, an array.
const OPEN_KEY: u8 = 0;
const OPEN_VALUE: u8 = 1;
const OPEN_ARRAY: u8 = 2;
/// scanner.maxNestingDepth.
const MAX_DEPTH: usize = 10_000;

struct Scanner {
    state: Js,
    open: Vec<u8>,
}

impl Scanner {
    fn new() -> Self {
        Scanner {
            state: Js::BeginValue,
            open: Vec::new(),
        }
    }

    fn go(&mut self, state: Js) -> Scan {
        self.state = state;
        Scan::Continue
    }

    fn push(&mut self, kind: u8, state: Js) -> Scan {
        self.open.push(kind);
        if self.open.len() > MAX_DEPTH {
            return Scan::Error;
        }
        self.go(state)
    }

    fn begin_value(&mut self, c: u8) -> Scan {
        match c {
            b'{' => self.push(OPEN_KEY, Js::BeginStringOrEmpty),
            b'[' => self.push(OPEN_ARRAY, Js::BeginValueOrEmpty),
            b'"' => self.go(Js::InString),
            b'-' => self.go(Js::Neg),
            b'0' => self.go(Js::Zero),
            b'1'..=b'9' => self.go(Js::Int),
            b't' => self.go(Js::Literal(b"true", 1)),
            b'f' => self.go(Js::Literal(b"false", 1)),
            b'n' => self.go(Js::Literal(b"null", 1)),
            _ => Scan::Error,
        }
    }

    fn end_value(&mut self, c: u8) -> Scan {
        let Some(top) = self.open.last_mut() else {
            return Scan::End;
        };
        if matches!(c, b' ' | b'\t' | b'\r' | b'\n') {
            return self.go(Js::EndValue);
        }
        match (*top, c) {
            (OPEN_KEY, b':') => {
                *top = OPEN_VALUE;
                self.go(Js::BeginValue)
            }
            (OPEN_VALUE, b',') => {
                *top = OPEN_KEY;
                self.go(Js::BeginString)
            }
            (OPEN_ARRAY, b',') => self.go(Js::BeginValue),
            (OPEN_VALUE, b'}') | (OPEN_ARRAY, b']') => {
                self.open.pop();
                self.state = Js::EndValue;
                if self.open.is_empty() {
                    Scan::Closed
                } else {
                    Scan::Continue
                }
            }
            _ => Scan::Error,
        }
    }

    fn step(&mut self, c: u8) -> Scan {
        let space = matches!(c, b' ' | b'\t' | b'\r' | b'\n');
        match self.state {
            Js::BeginValue if space => Scan::Continue,
            Js::BeginValue => self.begin_value(c),
            Js::BeginValueOrEmpty if space => Scan::Continue,
            Js::BeginValueOrEmpty if c == b']' => self.end_value(c),
            Js::BeginValueOrEmpty => self.begin_value(c),
            Js::BeginStringOrEmpty if space => Scan::Continue,
            Js::BeginStringOrEmpty if c == b'}' => {
                if let Some(top) = self.open.last_mut() {
                    *top = OPEN_VALUE;
                }
                self.end_value(c)
            }
            Js::BeginStringOrEmpty | Js::BeginString if space => Scan::Continue,
            Js::BeginStringOrEmpty | Js::BeginString if c == b'"' => self.go(Js::InString),
            Js::BeginStringOrEmpty | Js::BeginString => Scan::Error,
            Js::InString => match c {
                b'"' => self.go(Js::EndValue),
                b'\\' => self.go(Js::Escape),
                0..=0x1f => Scan::Error,
                _ => Scan::Continue,
            },
            Js::Escape => match c {
                b'b' | b'f' | b'n' | b'r' | b't' | b'\\' | b'/' | b'"' => self.go(Js::InString),
                b'u' => self.go(Js::EscapeHex(4)),
                _ => Scan::Error,
            },
            Js::EscapeHex(left) if c.is_ascii_hexdigit() => self.go(if left == 1 {
                Js::InString
            } else {
                Js::EscapeHex(left - 1)
            }),
            Js::EscapeHex(_) => Scan::Error,
            Js::EndValue => self.end_value(c),
            Js::Neg => match c {
                b'0' => self.go(Js::Zero),
                b'1'..=b'9' => self.go(Js::Int),
                _ => Scan::Error,
            },
            Js::Int if c.is_ascii_digit() => Scan::Continue,
            Js::Int | Js::Zero => match c {
                b'.' => self.go(Js::Dot),
                b'e' | b'E' => self.go(Js::Exp),
                _ => self.end_value(c),
            },
            Js::Dot if c.is_ascii_digit() => self.go(Js::Frac),
            Js::Dot => Scan::Error,
            Js::Frac if c.is_ascii_digit() => Scan::Continue,
            Js::Frac if matches!(c, b'e' | b'E') => self.go(Js::Exp),
            Js::Frac => self.end_value(c),
            Js::Exp if matches!(c, b'+' | b'-') => self.go(Js::ExpSign),
            Js::Exp | Js::ExpSign if c.is_ascii_digit() => self.go(Js::ExpDigits),
            Js::Exp | Js::ExpSign => Scan::Error,
            Js::ExpDigits if c.is_ascii_digit() => Scan::Continue,
            Js::ExpDigits => self.end_value(c),
            Js::Literal(word, at) if word[at] == c => self.go(if at + 1 == word.len() {
                Js::EndValue
            } else {
                Js::Literal(word, at + 1)
            }),
            Js::Literal(..) => Scan::Error,
        }
    }
}

/// How far json.Decoder has got with the first value of the body.
enum Verdict {
    /// It would read on.
    Pending,
    /// It has an error, or a value that cannot decode into the response: a
    /// syntax error, the end of the body before the value's end, a number,
    /// string or literal at the top level.
    Fail,
    /// An object or array ends at this offset.
    Value(usize),
}

/// The body as the decoder has read it so far.
struct Document {
    bytes: Vec<u8>,
    scanned: usize,
    scanner: Scanner,
    /// cap(dec.buf).
    capacity: usize,
}

impl Document {
    fn new() -> Self {
        Document {
            bytes: Vec::new(),
            scanned: 0,
            scanner: Scanner::new(),
            capacity: 0,
        }
    }

    /// The size of the decoder's next Read (Decoder.refill): the free part
    /// of a buffer that grows when less than 512 bytes are free, within
    /// what the 1 MiB LimitReader has left. 0: the limit is reached.
    fn want(&mut self) -> usize {
        if self.capacity - self.bytes.len() < 512 {
            self.capacity = 2 * self.capacity + 512;
        }
        (self.capacity - self.bytes.len()).min(BODY_LIMIT - self.bytes.len())
    }

    /// Scans what has arrived. `ended`: the body gives no more (its end, an
    /// error, or the 1 MiB limit).
    fn advance(&mut self, ended: bool) -> Verdict {
        while self.scanned < self.bytes.len() {
            let c = self.bytes[self.scanned];
            self.scanned += 1;
            match self.scanner.step(c) {
                Scan::Continue => {}
                Scan::Closed => return Verdict::Value(self.scanned),
                // A top-level scalar decodes into nothing the handler
                // accepts: a type error, or `null` leaving result false.
                Scan::End | Scan::Error => return Verdict::Fail,
            }
        }
        if ended {
            Verdict::Fail
        } else {
            Verdict::Pending
        }
    }
}

// ---------------------------------------------------------------- gzip
// compress/gzip.Reader over compress/flate, as net/http's gzipReader uses
// them (multistream). What matters besides the bytes is when Go hands them
// on: flate gives out its 32 KiB window each time it fills, and the rest at
// the end of the stream; gzip.Reader gives out that rest only once it has
// read the member's trailer and either the next member's header, the end
// of the body, or an error. An error anywhere comes with the bytes
// inflated before it.

/// flate's window (maxMatchOffset): the unit it gives output out in.
const WINDOW: usize = 32 << 10;

#[derive(PartialEq, Eq)]
enum GzState {
    Header,
    Deflate,
    Trailer,
}

struct Gunzip {
    state: GzState,
    /// Compressed bytes not used yet.
    pending: Vec<u8>,
    inflater: flate2::Decompress,
    crc: flate2::Crc,
    /// Inflated, not given out yet.
    held: Vec<u8>,
    /// Given out: what the reader may take.
    ready: Vec<u8>,
}

/// The length of a complete member header at the start of `h`, None while
/// it is still short, Err for gzip.ErrHeader.
fn gzip_header_len(h: &[u8]) -> Result<Option<usize>, ()> {
    if h.len() < 10 {
        return Ok(None);
    }
    if h[0] != 0x1f || h[1] != 0x8b || h[2] != 8 {
        return Err(());
    }
    let flags = h[3];
    let mut pos = 10;
    if flags & 4 != 0 {
        if h.len() < pos + 2 {
            return Ok(None);
        }
        pos += 2 + usize::from(u16::from_le_bytes([h[pos], h[pos + 1]]));
        if h.len() < pos {
            return Ok(None);
        }
    }
    // The name, then the comment: NUL-terminated, at most 512 bytes each
    // with the terminator.
    for bit in [8u8, 16] {
        if flags & bit == 0 {
            continue;
        }
        let rest = &h[pos..];
        match rest.iter().take(512).position(|&b| b == 0) {
            Some(i) => pos += i + 1,
            None if rest.len() >= 512 => return Err(()),
            None => return Ok(None),
        }
    }
    if flags & 2 != 0 {
        if h.len() < pos + 2 {
            return Ok(None);
        }
        let mut crc = flate2::Crc::new();
        crc.update(&h[..pos]);
        if u16::from_le_bytes([h[pos], h[pos + 1]]) != crc.sum() as u16 {
            return Err(());
        }
        pos += 2;
    }
    Ok(Some(pos))
}

impl Gunzip {
    fn new() -> Self {
        Gunzip {
            state: GzState::Header,
            pending: Vec::new(),
            inflater: flate2::Decompress::new(false),
            crc: flate2::Crc::new(),
            held: Vec::new(),
            ready: Vec::new(),
        }
    }

    /// At the end of the compressed body: between members, as gzip.Reader
    /// must be to report io.EOF.
    fn at_boundary(&self) -> bool {
        self.state == GzState::Header && self.pending.is_empty()
    }

    /// The stream is over or has failed: what was inflated is given out.
    fn finish(&mut self) {
        self.ready.append(&mut self.held);
    }

    /// Takes compressed bytes as far as they go.
    fn feed(&mut self, input: &[u8]) -> Result<(), ()> {
        self.pending.extend_from_slice(input);
        loop {
            match self.state {
                GzState::Header => match gzip_header_len(&self.pending)? {
                    None => return Ok(()),
                    Some(n) => {
                        self.pending.drain(..n);
                        self.inflater.reset(false);
                        self.crc.reset();
                        self.state = GzState::Deflate;
                        // The member before this one is now given out whole.
                        self.finish();
                    }
                },
                GzState::Deflate => {
                    let mut chunk = [0u8; 8192];
                    let room = chunk.len().min(WINDOW - self.held.len());
                    let (in0, out0) = (self.inflater.total_in(), self.inflater.total_out());
                    let status = self
                        .inflater
                        .decompress(
                            &self.pending,
                            &mut chunk[..room],
                            flate2::FlushDecompress::None,
                        )
                        .map_err(|_| ())?;
                    let used = (self.inflater.total_in() - in0) as usize;
                    let made = (self.inflater.total_out() - out0) as usize;
                    self.crc.update(&chunk[..made]);
                    self.held.extend_from_slice(&chunk[..made]);
                    self.pending.drain(..used);
                    if status == flate2::Status::StreamEnd {
                        self.state = GzState::Trailer;
                    } else if self.held.len() == WINDOW {
                        self.finish();
                    } else if used == 0 && made == 0 {
                        return Ok(());
                    }
                }
                GzState::Trailer => {
                    if self.pending.len() < 8 {
                        return Ok(());
                    }
                    let word = |at: usize| {
                        u32::from_le_bytes([
                            self.pending[at],
                            self.pending[at + 1],
                            self.pending[at + 2],
                            self.pending[at + 3],
                        ])
                    };
                    if word(0) != self.crc.sum() || word(4) != self.crc.amount() {
                        return Err(());
                    }
                    self.pending.drain(..8);
                    self.state = GzState::Header;
                }
            }
        }
    }
}

// ---------------------------------------------------------------- HTTP/1.1
// net/http's ReadResponse and readTransfer for a GET's response.

/// A response head as textproto.ReadMIMEHeader leaves it.
#[derive(Debug)]
struct Head {
    status: i64,
    major: u32,
    minor: u32,
    headers: Vec<(String, String)>,
}

impl Head {
    fn values(&self, key: &str) -> Vec<&str> {
        self.headers
            .iter()
            .filter(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
            .collect()
    }

    /// http.Header.Get: the first value, or "".
    fn get(&self, key: &str) -> &str {
        self.values(key).first().copied().unwrap_or("")
    }
}

fn trim_ows(mut s: &[u8]) -> &[u8] {
    while let [b' ' | b'\t', rest @ ..] = s {
        s = rest;
    }
    while let [rest @ .., b' ' | b'\t'] = s {
        s = rest;
    }
    s
}

/// textproto's token bytes (validHeaderFieldByte).
fn is_token_byte(c: u8) -> bool {
    c.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&c)
}

/// canonicalMIMEHeaderKey: None for a key ReadMIMEHeader refuses; a key
/// holding a space is accepted as written.
fn canonical_key(k: &[u8]) -> Option<String> {
    if k.is_empty() {
        return None;
    }
    let mut spaced = false;
    for &c in k {
        if is_token_byte(c) {
            continue;
        }
        if c == b' ' {
            spaced = true;
            continue;
        }
        return None;
    }
    let mut out = String::with_capacity(k.len());
    let mut upper = true;
    for &c in k {
        let c = if spaced {
            c
        } else if upper {
            c.to_ascii_uppercase()
        } else {
            c.to_ascii_lowercase()
        };
        out.push(c as char);
        upper = c == b'-';
    }
    Some(out)
}

/// strconv.Atoi for the three bytes of a status code.
fn status_code(code: &[u8]) -> Option<i64> {
    if code.len() != 3 {
        return None;
    }
    let text = std::str::from_utf8(code).ok()?;
    crate::auth::handlers::go_atoi(text).filter(|n| *n >= 0)
}

/// http.ParseHTTPVersion.
fn http_version(v: &[u8]) -> Option<(u32, u32)> {
    match v {
        b"HTTP/1.1" => return Some((1, 1)),
        b"HTTP/1.0" => return Some((1, 0)),
        _ => {}
    }
    if v.len() != 8 || !v.starts_with(b"HTTP/") || v[6] != b'.' {
        return None;
    }
    let digit = |c: u8| c.is_ascii_digit().then(|| u32::from(c - b'0'));
    Some((digit(v[5])?, digit(v[7])?))
}

/// The lines of a head: split at LF, a CR before it dropped (bufio.ReadLine).
fn head_lines(head: &[u8]) -> Vec<&[u8]> {
    head.split(|&b| b == b'\n')
        .map(|l| l.strip_suffix(b"\r").unwrap_or(l))
        .collect()
}

/// http.ReadResponse up to the headers. `head` is everything before the
/// blank line, or with `partial` the complete lines read so far: the last
/// field may still be continued, so only its first line is judged.
fn parse_head(head: &[u8], partial: bool) -> Result<Head, String> {
    let lines = head_lines(head);
    let line = lines[0];
    let space = line
        .iter()
        .position(|&b| b == b' ')
        .ok_or("malformed HTTP response")?;
    let (proto, mut status) = (&line[..space], &line[space + 1..]);
    while let [b' ', rest @ ..] = status {
        status = rest;
    }
    let code = status.split(|&b| b == b' ').next().unwrap_or(status);
    let status = status_code(code).ok_or("malformed HTTP status code")?;
    let (major, minor) = http_version(proto).ok_or("malformed HTTP version")?;

    let mut headers = Vec::new();
    if lines
        .get(1)
        .is_some_and(|l| l.starts_with(b" ") || l.starts_with(b"\t"))
    {
        return Err("malformed MIME header initial line".into());
    }
    let mut i = 1;
    while i < lines.len() {
        if !lines[i].contains(&b':') {
            return Err("malformed MIME header: missing colon".into());
        }
        let mut kv = trim_ows(lines[i]).to_vec();
        i += 1;
        // Continuation lines: joined with one space.
        while i < lines.len() && (lines[i].starts_with(b" ") || lines[i].starts_with(b"\t")) {
            kv.push(b' ');
            kv.extend_from_slice(trim_ows(lines[i]));
            i += 1;
        }
        if partial && i == lines.len() {
            break;
        }
        let colon = kv
            .iter()
            .position(|&b| b == b':')
            .ok_or("malformed MIME header line")?;
        let key = canonical_key(&kv[..colon]).ok_or("malformed MIME header line")?;
        let value = &kv[colon + 1..];
        // validHeaderValueByte: HTAB, SP, visible ASCII and obs-text.
        if value.iter().any(|&c| (c < 0x20 && c != b'\t') || c == 0x7f) {
            return Err("malformed MIME header line".into());
        }
        let mut value = value;
        while let [b' ' | b'\t', rest @ ..] = value {
            value = rest;
        }
        headers.push((key, gojson::go_lossy(value)));
    }
    Ok(Head {
        status,
        major,
        minor,
        headers,
    })
}

/// httpguts.HeaderValuesContainsToken.
fn has_token(values: &[&str], token: &str) -> bool {
    values.iter().any(|v| {
        v.split(',')
            .any(|t| t.trim_matches([' ', '\t']).eq_ignore_ascii_case(token))
    })
}

/// bodyAllowedForStatus.
fn body_allowed(status: i64) -> bool {
    !((100..=199).contains(&status) || status == 204 || status == 304)
}

/// How the body is delimited (readTransfer's body reader).
#[derive(Debug)]
enum Framing {
    /// http.NoBody.
    None,
    /// io.LimitReader over the connection: the bytes still to come.
    Length(u64),
    Chunked(Chunked),
    /// To the end of the connection.
    UntilClose,
}

#[derive(Debug)]
struct Chunked {
    state: ChunkState,
    /// chunkedReader.excess: framing overhead not yet paid for by data.
    excess: i64,
}

#[derive(Debug, Clone, Copy)]
enum ChunkState {
    Size,
    Data(u64),
    DataEnd,
    Trailer,
    Done,
}

/// What readTransfer derives from a head.
struct Transfer {
    framing: Framing,
    /// Response.Close: the connection is not kept.
    close: bool,
    /// Response.ContentLength: -1 when unknown.
    content_length: i64,
}

fn transfer(head: &Head) -> Result<Transfer, String> {
    // shouldClose.
    let connection = head.values("Connection");
    let has_close = has_token(&connection, "close");
    let mut close = if head.major < 1 {
        true
    } else if head.major == 1 && head.minor == 0 {
        has_close || !has_token(&connection, "keep-alive")
    } else {
        has_close
    };

    // parseTransferEncoding: ignored before HTTP/1.1, else exactly one
    // "chunked".
    let mut chunked = false;
    let encodings = head.values("Transfer-Encoding");
    if !encodings.is_empty() && (head.major, head.minor) >= (1, 1) {
        if encodings.len() != 1 {
            return Err("too many transfer encodings".into());
        }
        if !encodings[0].eq_ignore_ascii_case("chunked") {
            return Err("unsupported transfer encoding".into());
        }
        chunked = true;
    }

    // fixLength.
    let trim = |s: &str| s.trim_matches([' ', '\t', '\r', '\n']).to_string();
    let lengths = head.values("Content-Length");
    let mut declared = None;
    if let Some(first) = lengths.first() {
        let first = trim(first);
        if lengths[1..].iter().any(|l| trim(l) != first) {
            return Err("http: message cannot contain multiple Content-Length headers".into());
        }
        // strconv.ParseUint(cl, 10, 63).
        if first.is_empty() || !first.bytes().all(|b| b.is_ascii_digit()) {
            return Err("bad Content-Length".into());
        }
        let n: u64 = first.parse().map_err(|_| "bad Content-Length")?;
        if n > i64::MAX as u64 {
            return Err("bad Content-Length".into());
        }
        declared = Some(n);
    }
    // fixTrailer: a chunked message may not announce these as trailers.
    if chunked {
        let announced = head.values("Trailer");
        let forbidden = announced
            .iter()
            .flat_map(|v| v.split(','))
            .map(|n| n.trim_matches([' ', '\t', '\r', '\n']))
            .any(|name| {
                ["Transfer-Encoding", "Trailer", "Content-Length"]
                    .iter()
                    .any(|f| f.eq_ignore_ascii_case(name))
            });
        if forbidden {
            return Err("bad trailer key".into());
        }
    }

    let allowed = body_allowed(head.status);
    let length: i64 = if !allowed {
        0
    } else if chunked {
        -1
    } else {
        declared.map_or(-1, |n| n as i64)
    };
    if length == -1 && !chunked && allowed {
        // An unbounded body ends with the connection.
        close = true;
    }
    let framing = if chunked {
        if allowed {
            Framing::Chunked(Chunked {
                state: ChunkState::Size,
                excess: 0,
            })
        } else {
            Framing::None
        }
    } else if length == 0 {
        Framing::None
    } else if length > 0 {
        Framing::Length(length as u64)
    } else if close {
        Framing::UntilClose
    } else {
        Framing::None
    };
    Ok(Transfer {
        framing,
        close,
        content_length: length,
    })
}

/// parseHexUint.
fn chunk_size(v: &[u8]) -> Option<u64> {
    if v.is_empty() || v.len() > 16 {
        return None;
    }
    let mut n = 0u64;
    for &b in v {
        n = (n << 4) | u64::from((b as char).to_digit(16)?);
    }
    Some(n)
}

enum Flow {
    /// The buffered bytes are used up; the body goes on.
    More,
    /// The reader's buffer is full.
    Full,
    /// The body ended where it should.
    End,
    /// The framing is wrong.
    Broken,
}

/// internal.chunkedReader plus body.readTrailer over the buffered bytes,
/// giving at most `room` bytes of data. Framing after a chunk is read on
/// even when the room is used up, as Go's Read does.
fn take_chunked(c: &mut Chunked, buf: &mut Vec<u8>, out: &mut Vec<u8>, room: usize) -> Flow {
    let mut pos = 0;
    let start = out.len();
    let flow = loop {
        let rest = &buf[pos..];
        match c.state {
            ChunkState::Size => {
                let Some(nl) = rest.iter().take(LINE_BUFFER).position(|&b| b == b'\n') else {
                    break if rest.len() >= LINE_BUFFER {
                        Flow::Broken
                    } else {
                        Flow::More
                    };
                };
                let line = &rest[..=nl];
                // The line ends in CRLF and holds no other CR.
                if line.iter().position(|&b| b == b'\r') != Some(line.len().wrapping_sub(2)) {
                    break Flow::Broken;
                }
                let mut p = &line[..line.len() - 2];
                c.excess = c.excess.wrapping_add(p.len() as i64 + 2);
                while let [rest @ .., b' ' | b'\t'] = p {
                    p = rest;
                }
                if let Some(semi) = p.iter().position(|&b| b == b';') {
                    p = &p[..semi];
                }
                let Some(n) = chunk_size(p) else {
                    break Flow::Broken;
                };
                // int64 arithmetic that wraps, as Go's.
                let paid = 16i64.wrapping_add((n as i64).wrapping_mul(2));
                c.excess = c.excess.wrapping_sub(paid).max(0);
                if c.excess > 16 * 1024 {
                    break Flow::Broken;
                }
                pos += nl + 1;
                c.state = if n == 0 {
                    ChunkState::Trailer
                } else {
                    ChunkState::Data(n)
                };
            }
            ChunkState::Data(n) => {
                let room = room - (out.len() - start);
                if room == 0 {
                    break Flow::Full;
                }
                if rest.is_empty() {
                    break Flow::More;
                }
                let k = usize::try_from(n)
                    .unwrap_or(usize::MAX)
                    .min(rest.len())
                    .min(room);
                out.extend_from_slice(&rest[..k]);
                pos += k;
                c.state = if n == k as u64 {
                    ChunkState::DataEnd
                } else {
                    ChunkState::Data(n - k as u64)
                };
            }
            ChunkState::DataEnd => {
                if rest.len() < 2 {
                    break Flow::More;
                }
                if &rest[..2] != b"\r\n" {
                    break Flow::Broken;
                }
                pos += 2;
                c.state = ChunkState::Size;
            }
            ChunkState::Trailer => {
                if rest.len() < 2 {
                    break Flow::More;
                }
                if rest.starts_with(b"\r\n") {
                    pos += 2;
                    c.state = ChunkState::Done;
                    continue;
                }
                // A trailer block: its blank line must be within the read
                // buffer, and it must parse as headers.
                let window = &rest[..rest.len().min(LINE_BUFFER)];
                match window.windows(4).position(|w| w == b"\r\n\r\n") {
                    Some(_) => {
                        // ReadMIMEHeader: lines up to the first empty one.
                        let mut block = b"HTTP/1.1 200 OK".to_vec();
                        let mut used = 0;
                        loop {
                            let nl = rest[used..].iter().position(|&b| b == b'\n').unwrap_or(0);
                            let line = &rest[used..used + nl];
                            let line = line.strip_suffix(b"\r").unwrap_or(line);
                            used += nl + 1;
                            if line.is_empty() {
                                break;
                            }
                            block.extend_from_slice(b"\n");
                            block.extend_from_slice(line);
                        }
                        if parse_head(&block, false).is_err() {
                            break Flow::Broken;
                        }
                        pos += used;
                        c.state = ChunkState::Done;
                    }
                    None if rest.len() >= LINE_BUFFER => break Flow::Broken,
                    None => break Flow::More,
                }
            }
            ChunkState::Done => break Flow::End,
        }
    };
    buf.drain(..pos);
    flow
}

/// Why a read stopped.
#[derive(Debug)]
enum Stop {
    Eof,
    Timeout,
    Failed(String),
}

impl Stop {
    fn text(&self) -> String {
        match self {
            Stop::Eof => "unexpected EOF".into(),
            Stop::Timeout => "Client.Timeout exceeded".into(),
            Stop::Failed(e) => e.clone(),
        }
    }
}

type Tls = rustls::StreamOwned<rustls::ClientConnection, TcpStream>;

/// One connection to Klipy (persistConn).
struct Conn {
    tls: Tls,
    /// Read from the peer and not consumed yet.
    buf: Vec<u8>,
    /// It has carried a request before (persistConn.isReused).
    reused: bool,
}

fn left(deadline: Instant) -> Result<Duration, Stop> {
    let d = deadline.saturating_duration_since(Instant::now());
    if d.is_zero() {
        Err(Stop::Timeout)
    } else {
        Ok(d)
    }
}

fn is_timeout(e: &std::io::Error) -> bool {
    matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut)
}

impl Conn {
    /// Reads once from the peer into `buf`.
    fn fill(&mut self, deadline: Instant) -> Result<(), Stop> {
        let mut chunk = [0u8; 16 * 1024];
        loop {
            let wait = left(deadline)?;
            self.tls
                .sock
                .set_read_timeout(Some(wait))
                .map_err(|e| Stop::Failed(e.to_string()))?;
            match self.tls.read(&mut chunk) {
                Ok(0) => return Err(Stop::Eof),
                Ok(n) => {
                    self.buf.extend_from_slice(&chunk[..n]);
                    return Ok(());
                }
                // crypto/tls reports a close without close_notify at a
                // record boundary as io.EOF.
                Err(e) if e.kind() == ErrorKind::UnexpectedEof => return Err(Stop::Eof),
                Err(e) if is_timeout(&e) || e.kind() == ErrorKind::Interrupted => continue,
                Err(e) => return Err(Stop::Failed(e.to_string())),
            }
        }
    }

    fn send(&mut self, bytes: &[u8], deadline: Instant) -> Result<(), Stop> {
        let wait = left(deadline)?;
        let io = |e: std::io::Error| {
            if is_timeout(&e) {
                Stop::Timeout
            } else {
                Stop::Failed(e.to_string())
            }
        };
        self.tls.sock.set_write_timeout(Some(wait)).map_err(io)?;
        // The handshake of a new connection runs here, under the same clock.
        self.tls.sock.set_read_timeout(Some(wait)).map_err(io)?;
        self.tls.write_all(bytes).map_err(io)?;
        self.tls.flush().map_err(io)
    }

    /// An idle connection the peer has neither closed nor written to
    /// (the transport's read loop would have retired it otherwise).
    fn alive(&mut self) -> bool {
        if !self.buf.is_empty() || self.tls.sock.set_nonblocking(true).is_err() {
            return false;
        }
        let verdict = loop {
            match self.tls.conn.read_tls(&mut self.tls.sock) {
                Ok(0) => break false,
                Ok(_) => match self.tls.conn.process_new_packets() {
                    // Session tickets and key updates are fine; data or a
                    // close is not.
                    Ok(state)
                        if state.plaintext_bytes_to_read() == 0 && !state.peer_has_closed() => {}
                    _ => break false,
                },
                Err(e) if e.kind() == ErrorKind::WouldBlock => break true,
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(_) => break false,
            }
        };
        self.tls.sock.set_nonblocking(false).is_ok() && verdict
    }

    /// The next response head's bytes, without the blank line. `budget` is
    /// what is left of the transport's header limit.
    fn head_bytes(&mut self, deadline: Instant, budget: &mut usize) -> Result<Vec<u8>, String> {
        let mut searched = 0;
        loop {
            // The head ends at the first empty line after the status line.
            let mut end = None;
            let mut at = searched;
            while let Some(nl) = self.buf[at..].iter().position(|&b| b == b'\n') {
                let nl = at + nl;
                let rest = &self.buf[nl + 1..];
                if rest.starts_with(b"\n") {
                    end = Some((nl, nl + 2));
                    break;
                }
                if rest.starts_with(b"\r\n") {
                    end = Some((nl, nl + 3));
                    break;
                }
                // A line end at the very end of the buffer is looked at
                // again once more has arrived.
                if rest.len() < 2 {
                    break;
                }
                at = nl + 1;
            }
            searched = at;
            if let Some((head_end, next)) = end {
                if next > *budget {
                    return Err("net/http: server response headers exceeded the limit".into());
                }
                *budget -= next;
                let mut head: Vec<u8> = self.buf.drain(..next).collect();
                head.truncate(head_end);
                if head.ends_with(b"\r") {
                    head.pop();
                }
                return Ok(head);
            }
            if self.buf.len() > *budget {
                return Err("net/http: server response headers exceeded the limit".into());
            }
            // Go reads line by line: a bad line fails the response when it
            // arrives, not when the head is whole.
            if self.buf.len() <= EARLY_HEAD_CHECK
                && let Some(nl) = self.buf.iter().rposition(|&b| b == b'\n')
            {
                let lines = &self.buf[..nl];
                parse_head(lines.strip_suffix(b"\r").unwrap_or(lines), true)?;
            }
            self.fill(deadline).map_err(|s| s.text())?;
        }
    }
}

impl Drop for Conn {
    /// tls.Conn.Close: a close_notify, written if the socket takes it at once.
    fn drop(&mut self) {
        self.tls.conn.send_close_notify();
        let _ = self
            .tls
            .sock
            .set_write_timeout(Some(Duration::from_secs(1)));
        let _ = self.tls.conn.write_tls(&mut self.tls.sock);
    }
}

/// The body of one response as its reader sees it.
struct Body {
    framing: Framing,
    /// The body was read to its end (the reader saw io.EOF).
    ended: bool,
    /// The framing failed or the connection ended inside the body.
    broken: bool,
}

/// One Read of a body.
#[derive(Clone, Copy)]
enum Pull {
    /// Bytes were appended.
    Data,
    End,
    Broken,
}

impl Body {
    /// One Read of at most `want` bytes into `out`, as Go's body readers
    /// answer it: a body with a length, or one that ends with the
    /// connection, gives what has arrived; a chunked one reads on until
    /// `want` is full or a chunk has ended and the next has not arrived. An
    /// error comes after the bytes read before it.
    fn pull(&mut self, conn: &mut Conn, out: &mut Vec<u8>, want: usize, deadline: Instant) -> Pull {
        let start = out.len();
        loop {
            let grew = out.len() > start;
            if self.broken {
                return if grew { Pull::Data } else { Pull::Broken };
            }
            if self.ended {
                return if grew { Pull::Data } else { Pull::End };
            }
            let room = want - (out.len() - start);
            let buf = &mut conn.buf;
            let mut wait = true;
            match &mut self.framing {
                Framing::None => self.ended = true,
                Framing::Length(n) => {
                    let k = usize::try_from(*n)
                        .unwrap_or(usize::MAX)
                        .min(buf.len())
                        .min(room);
                    out.extend(buf.drain(..k));
                    *n -= k as u64;
                    self.ended = *n == 0;
                    wait = k == 0;
                }
                Framing::UntilClose => {
                    let k = buf.len().min(room);
                    out.extend(buf.drain(..k));
                    wait = k == 0;
                }
                Framing::Chunked(c) => match take_chunked(c, buf, out, room) {
                    Flow::End => self.ended = true,
                    Flow::Broken => self.broken = true,
                    Flow::Full => return Pull::Data,
                    // Between chunks Go returns what it has; inside one,
                    // and in the trailer, it reads on.
                    Flow::More => {
                        wait = !(out.len() > start
                            && matches!(c.state, ChunkState::Size | ChunkState::DataEnd));
                    }
                },
            }
            if self.broken || self.ended {
                continue;
            }
            if !wait {
                return Pull::Data;
            }
            match conn.fill(deadline) {
                Ok(()) => {}
                Err(Stop::Eof) if matches!(self.framing, Framing::UntilClose) => self.ended = true,
                Err(_) => self.broken = true,
            }
        }
    }
}

/// What gzip.Reader reads the compressed body with: bufio's buffer.
const GZIP_READ: usize = 4096;

/// A response whose head has been read.
struct Response {
    status: i64,
    location: String,
    close: bool,
    content_length: i64,
    body: Body,
    /// The transport's gzipReader, when the answer is gzip-encoded.
    gzip: Option<Gunzip>,
    /// How the inflated stream ended, once it has.
    gzip_end: Option<Pull>,
}

impl Response {
    fn new(head: &Head, transfer: Transfer) -> Self {
        // The transport inflates only when the response has a body and names
        // gzip, and then forgets the length.
        let gzip = transfer.content_length != 0
            && head.get("Content-Encoding").eq_ignore_ascii_case("gzip");
        Response {
            status: head.status,
            location: head.get("Location").to_string(),
            close: transfer.close,
            content_length: if gzip { -1 } else { transfer.content_length },
            body: Body {
                ended: matches!(transfer.framing, Framing::None),
                framing: transfer.framing,
                broken: false,
            },
            gzip: gzip.then(Gunzip::new),
            gzip_end: None,
        }
    }

    /// One Read of resp.Body: at most `want` bytes appended to `out`.
    fn read(&mut self, conn: &mut Conn, out: &mut Vec<u8>, want: usize, deadline: Instant) -> Pull {
        let Some(gz) = self.gzip.as_mut() else {
            return self.body.pull(conn, out, want, deadline);
        };
        let mut raw = Vec::new();
        loop {
            if !gz.ready.is_empty() {
                let k = want.min(gz.ready.len());
                out.extend(gz.ready.drain(..k));
                return Pull::Data;
            }
            if let Some(end) = self.gzip_end {
                return end;
            }
            raw.clear();
            match self.body.pull(conn, &mut raw, GZIP_READ, deadline) {
                Pull::Data => {
                    if gz.feed(&raw).is_err() {
                        gz.finish();
                        self.gzip_end = Some(Pull::Broken);
                    }
                }
                Pull::End => {
                    self.gzip_end = Some(if gz.at_boundary() {
                        Pull::End
                    } else {
                        Pull::Broken
                    });
                    gz.finish();
                }
                Pull::Broken => {
                    gz.finish();
                    self.gzip_end = Some(Pull::Broken);
                }
            }
        }
    }

    /// io.CopyN(io.Discard, resp.Body, limit) and io.ReadAll over a
    /// LimitReader, for what they do to the connection: reads until
    /// `limit` bytes, the end of the body or an error.
    fn discard(&mut self, conn: &mut Conn, limit: usize, deadline: Instant) {
        let mut sink = Vec::new();
        while sink.len() < limit {
            let want = limit - sink.len();
            if !matches!(self.read(conn, &mut sink, want, deadline), Pull::Data) {
                break;
            }
        }
    }
}

// ---------------------------------------------------------------- transport

struct Idle {
    id: u64,
    since: Instant,
    conn: Conn,
}

/// Where connections go.
enum Route {
    /// The resolver and the proxy environment, as http.DefaultTransport.
    System,
    /// Tests: one address stands in for api.klipy.com, optionally behind a
    /// proxy, with trust in the fake's certificate.
    #[cfg(test)]
    Fixed {
        addr: SocketAddr,
        proxy: Option<SocketAddr>,
    },
}

/// http.DefaultTransport for this client: the idle pool and how to dial.
pub struct Transport {
    tls: Arc<rustls::ClientConfig>,
    route: Route,
    idle: Mutex<Vec<Idle>>,
    next_id: AtomicU64,
    /// The targets dialled, as the transport names them.
    #[cfg(test)]
    pub(crate) dials: Mutex<Vec<String>>,
    /// Calls still at work, their connection clean-up included.
    #[cfg(test)]
    pub(crate) busy: std::sync::atomic::AtomicUsize,
}

/// The process-wide transport, as klipyHTTPClient shares http.DefaultTransport.
pub static TRANSPORT: LazyLock<Arc<Transport>> = LazyLock::new(|| {
    let roots = rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    Arc::new(Transport::new(roots, Route::System))
});

/// HTTPS_PROXY for api.klipy.com, read once like httpproxy.FromEnvironment.
fn system_proxy() -> &'static Result<Option<(String, u16)>, String> {
    static PROXY: LazyLock<Result<Option<(String, u16)>, String>> = LazyLock::new(|| {
        crate::email::resend::proxy_for(&crate::email::resend::Target {
            tls: true,
            host: HOST.to_string(),
            port: PORT,
            authority: HOST.to_string(),
            path: "/".to_string(),
        })
    });
    &PROXY
}

fn connect(addr: SocketAddr, deadline: Instant) -> Result<TcpStream, String> {
    let wait = left(deadline).map_err(|s| s.text())?;
    let tcp = TcpStream::connect_timeout(&addr, wait).map_err(|e| e.to_string())?;
    let _ = tcp.set_nodelay(true);
    Ok(tcp)
}

/// net.Dialer over the resolved addresses, each given its share of the
/// time left (dialSerial's partial deadlines).
fn connect_host(host: &str, port: u16, deadline: Instant) -> Result<TcpStream, String> {
    // The resolver has no timeout of its own: it runs aside and is
    // abandoned when the time is up.
    let (tx, rx) = std::sync::mpsc::channel();
    let name = host.to_string();
    std::thread::spawn(move || {
        let found = (name.as_str(), port)
            .to_socket_addrs()
            .map(|a| a.collect::<Vec<SocketAddr>>());
        let _ = tx.send(found);
    });
    let addrs = match rx.recv_timeout(left(deadline).map_err(|s| s.text())?) {
        Ok(Ok(addrs)) => addrs,
        Ok(Err(e)) => return Err(format!("lookup {host}: {e}")),
        Err(_) => return Err(Stop::Timeout.text()),
    };
    let mut last = format!("lookup {host}: no such host");
    for (i, addr) in addrs.iter().enumerate() {
        let wait = left(deadline).map_err(|s| s.text())?;
        let share = (wait / (addrs.len() - i) as u32)
            .max(Duration::from_secs(2))
            .min(wait);
        match connect(*addr, Instant::now() + share) {
            Ok(tcp) => return Ok(tcp),
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// The CONNECT exchange of Transport.dialConn for an https target behind an
/// http proxy: Go's request, and only a 200 opens the tunnel.
fn tunnel(tcp: &mut TcpStream, deadline: Instant) -> Result<(), String> {
    let wait = left(deadline).map_err(|s| s.text())?;
    tcp.set_read_timeout(Some(wait))
        .map_err(|e| e.to_string())?;
    tcp.set_write_timeout(Some(wait))
        .map_err(|e| e.to_string())?;
    let request = format!(
        "CONNECT {HOST}:{PORT} HTTP/1.1\r\nHost: {HOST}:{PORT}\r\nUser-Agent: {USER_AGENT}\r\n\r\n"
    );
    tcp.write_all(request.as_bytes())
        .map_err(|e| e.to_string())?;
    // Byte by byte: what follows the head belongs to the TLS handshake.
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        if head.ends_with(b"\n\n") || head.ends_with(b"\n\r\n") {
            break;
        }
        if head.len() > 64 << 10 {
            return Err("proxy response too large".into());
        }
        left(deadline).map_err(|s| s.text())?;
        match tcp.read(&mut byte) {
            Ok(0) => return Err("unexpected EOF".into()),
            Ok(_) => head.push(byte[0]),
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    while head.ends_with(b"\n") || head.ends_with(b"\r") {
        head.pop();
    }
    let parsed = parse_head(&head, false)?;
    transfer(&parsed)?;
    if parsed.status != 200 {
        return Err(format!("proxy refused CONNECT: {}", parsed.status));
    }
    Ok(())
}

impl Transport {
    fn new(roots: rustls::RootCertStore, route: Route) -> Self {
        #[allow(deprecated)] // the provider sqlx itself uses
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut config = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("default protocol versions")
            .with_root_certificates(roots)
            .with_no_client_auth();
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        Transport {
            tls: Arc::new(config),
            route,
            idle: Mutex::new(Vec::new()),
            next_id: AtomicU64::new(1),
            #[cfg(test)]
            dials: Mutex::new(Vec::new()),
            #[cfg(test)]
            busy: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    /// A new connection (Transport.dialConn).
    fn dial(&self, deadline: Instant) -> Result<Conn, String> {
        #[cfg(test)]
        self.dials
            .lock()
            .expect("dials")
            .push(format!("{HOST}:{PORT}"));
        let tcp = match &self.route {
            Route::System => match system_proxy() {
                Err(e) => return Err(format!("proxyconnect: {e}")),
                Ok(Some((host, port))) => {
                    let mut tcp = connect_host(host, *port, deadline)?;
                    tunnel(&mut tcp, deadline)?;
                    tcp
                }
                Ok(None) => connect_host(HOST, PORT, deadline)?,
            },
            #[cfg(test)]
            Route::Fixed { addr, proxy } => match proxy {
                Some(proxy) => {
                    let mut tcp = connect(*proxy, deadline)?;
                    tunnel(&mut tcp, deadline)?;
                    tcp
                }
                None => connect(*addr, deadline)?,
            },
        };
        let name = rustls::pki_types::ServerName::try_from(HOST).map_err(|e| e.to_string())?;
        let conn =
            rustls::ClientConnection::new(self.tls.clone(), name).map_err(|e| e.to_string())?;
        Ok(Conn {
            tls: rustls::StreamOwned::new(conn, tcp),
            buf: Vec::new(),
            reused: false,
        })
    }

    /// An idle connection that is still good, most recently used first.
    fn take_idle(&self) -> Option<Conn> {
        loop {
            let idle = self.idle.lock().expect("idle pool").pop()?;
            let mut conn = idle.conn;
            if idle.since.elapsed() < IDLE_TIMEOUT && conn.alive() {
                conn.reused = true;
                return Some(conn);
            }
        }
    }

    /// tryPutIdleConn: kept unless the host already has its idle share.
    fn put_idle(self: &Arc<Self>, conn: Conn) {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        {
            let mut idle = self.idle.lock().expect("idle pool");
            if idle.len() >= MAX_IDLE {
                return;
            }
            idle.push(Idle {
                id,
                since: Instant::now(),
                conn,
            });
        }
        // IdleConnTimeout: closed once it has sat unused that long.
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let transport = self.clone();
            runtime.spawn(async move {
                tokio::time::sleep(IDLE_TIMEOUT).await;
                let stale = {
                    let mut idle = transport.idle.lock().expect("idle pool");
                    idle.iter()
                        .position(|i| i.id == id)
                        .map(|at| idle.remove(at))
                };
                if let Some(stale) = stale {
                    let _ = tokio::task::spawn_blocking(move || drop(stale)).await;
                }
            });
        }
    }

    /// Transport.roundTrip: the request on an idle or new connection, up to
    /// the response head. A request that fails on a reused connection
    /// before any answer byte is sent again (shouldRetryRequest).
    fn round_trip(&self, request: &[u8], deadline: Instant) -> Result<(Conn, Response), String> {
        loop {
            left(deadline).map_err(|s| s.text())?;
            let mut conn = match self.take_idle() {
                Some(conn) => conn,
                None => self.dial(deadline)?,
            };
            let first = conn
                .send(request, deadline)
                .and_then(|()| conn.fill(deadline));
            match first {
                Ok(()) => {}
                Err(Stop::Timeout) => return Err(Stop::Timeout.text()),
                Err(_) if conn.reused => continue,
                Err(stop) => return Err(stop.text()),
            }
            let mut budget = MAX_HEAD;
            let (head, transfer) = loop {
                let head = parse_head(&conn.head_bytes(deadline, &mut budget)?, false)?;
                let transfer = transfer(&head)?;
                // 1xx answers other than 101 are skipped.
                if (100..=199).contains(&head.status) && head.status != 101 {
                    continue;
                }
                break (head, transfer);
            };
            let mut response = Response::new(&head, transfer);
            if head.status <= 199 {
                // readLoop: no keep-alive after an unexpected informational
                // status (101, or a code below 100).
                response.close = true;
            }
            return Ok((conn, response));
        }
    }

    /// What the transport does once the caller closes a response body:
    /// the connection goes back to the pool if the body was read to its
    /// end, or can be within 256 KiB and 50 ms; otherwise it is closed.
    fn settle(self: &Arc<Self>, mut conn: Conn, mut response: Response) {
        if response.close || response.body.broken {
            return;
        }
        if !response.body.ended {
            if response.content_length > DRAIN_BYTES as i64 {
                return;
            }
            let deadline = Instant::now() + DRAIN_TIME;
            let mut sink = Vec::new();
            let mut drained = 0u64;
            loop {
                match response.body.pull(&mut conn, &mut sink, 8192, deadline) {
                    Pull::Data => {
                        drained += sink.len() as u64;
                        sink.clear();
                        if drained > DRAIN_BYTES {
                            return;
                        }
                    }
                    Pull::End => break,
                    Pull::Broken => return,
                }
            }
        }
        // Bytes past the response are an unsolicited answer: not kept.
        if conn.buf.is_empty() {
            self.put_idle(conn);
        }
    }

    /// fetchKlipyResults(url) from the guard on, blocking. `done` gets the
    /// outcome as soon as it is known; the connection is settled after it.
    pub fn run(
        self: &Arc<Self>,
        raw_url: &str,
        deadline: Instant,
        done: impl FnOnce(Result<Page, String>),
    ) {
        #[cfg(test)]
        self.busy.fetch_add(1, Ordering::SeqCst);
        let (outcome, rest) = self.exchange(raw_url, deadline);
        done(outcome);
        if let Some((conn, response)) = rest {
            self.settle(conn, response);
        }
        #[cfg(test)]
        self.busy.fetch_sub(1, Ordering::SeqCst);
    }

    fn exchange(
        self: &Arc<Self>,
        raw_url: &str,
        deadline: Instant,
    ) -> (Result<Page, String>, Option<(Conn, Response)>) {
        if !raw_url.starts_with(&format!("{BASE_URL}/")) {
            return (Err("klipy URL outside allowed origin".into()), None);
        }
        // http.NewRequest: the URL must parse.
        let Some(mut url) = gourl::parse(raw_url.as_bytes()) else {
            return (Err("klipy request failed: parse".into()), None);
        };
        // The requests made so far (CheckRedirect's `via`).
        let mut made = 0;
        let mut referer: Option<Vec<u8>> = None;
        loop {
            let request = request_bytes(&url, referer.as_deref());
            let (mut conn, mut response) = match self.round_trip(&request, deadline) {
                Ok(r) => r,
                Err(e) => return (Err(format!("klipy request failed: {e}")), None),
            };
            made += 1;

            // Client.do: a redirect status with a Location is followed.
            if matches!(response.status, 301 | 302 | 303 | 307 | 308)
                && !response.location.is_empty()
            {
                let Some(next) = url.parse_ref(response.location.as_bytes()) else {
                    return (
                        Err("klipy request failed: failed to parse Location header".into()),
                        Some((conn, response)),
                    );
                };
                // klipyHTTPClient.CheckRedirect.
                let refused = if made >= 3 {
                    Some("stopped after 3 redirects")
                } else if next.scheme != b"https" || next.host != HOST.as_bytes() {
                    Some("refusing redirect to disallowed host")
                } else {
                    None
                };
                // The previous body is read a little, so a small one leaves
                // the connection reusable, and closed.
                if response.content_length == -1 || response.content_length <= REDIRECT_SLURP as i64
                {
                    response.discard(&mut conn, REDIRECT_SLURP, deadline);
                }
                if let Some(why) = refused {
                    return (
                        Err(format!("klipy request failed: {why}")),
                        Some((conn, response)),
                    );
                }
                self.settle(conn, response);
                // refererForURL: the last URL without its userinfo.
                let mut last = url.clone();
                last.user = None;
                referer = Some(last.string());
                url = next;
                continue;
            }

            if response.status != 200 {
                response.discard(&mut conn, ERROR_BODY, deadline);
                return (
                    Err(format!("klipy returned {}", response.status)),
                    Some((conn, response)),
                );
            }

            let mut document = Document::new();
            let outcome = loop {
                let ended = match document.want() {
                    0 => true,
                    want => !matches!(
                        response.read(&mut conn, &mut document.bytes, want, deadline),
                        Pull::Data
                    ),
                };
                match document.advance(ended) {
                    Verdict::Pending => {}
                    Verdict::Fail => break Err("klipy response decode failed".to_string()),
                    Verdict::Value(end) => {
                        break match gojson::first_value(&document.bytes[..end]) {
                            Ok(value) => page_of(&value),
                            Err(_) => Err("klipy response decode failed".to_string()),
                        };
                    }
                }
            };
            return (outcome, Some((conn, response)));
        }
    }
}

/// Request.write for the GET: Host, User-Agent, the request's own headers
/// in key order, then the transport's Accept-Encoding.
fn request_bytes(url: &Url, referer: Option<&[u8]>) -> Vec<u8> {
    use base64::Engine;
    let mut out = Vec::new();
    out.extend_from_slice(b"GET ");
    out.extend_from_slice(&url.request_uri());
    out.extend_from_slice(
        format!(" HTTP/1.1\r\nHost: {HOST}\r\nUser-Agent: {USER_AGENT}\r\n").as_bytes(),
    );
    if let Some(user) = &url.user {
        // Client.send: basic auth from the URL's userinfo.
        let mut pair = user.username.clone();
        pair.push(b':');
        pair.extend_from_slice(user.password.as_deref().unwrap_or_default());
        out.extend_from_slice(b"Authorization: Basic ");
        out.extend_from_slice(
            base64::engine::general_purpose::STANDARD
                .encode(pair)
                .as_bytes(),
        );
        out.extend_from_slice(b"\r\n");
    }
    if let Some(referer) = referer {
        out.extend_from_slice(b"Referer: ");
        out.extend_from_slice(referer);
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b"Accept-Encoding: gzip\r\n\r\n");
    out
}

/// fetchKlipyResults(url): the call on the blocking pool, under the
/// client's 10 second timeout.
pub async fn fetch(transport: &Arc<Transport>, url: String) -> Result<Page, String> {
    let deadline = Instant::now() + TIMEOUT;
    let (tx, rx) = tokio::sync::oneshot::channel();
    let transport = transport.clone();
    tokio::task::spawn_blocking(move || {
        transport.run(&url, deadline, |outcome| {
            let _ = tx.send(outcome);
        });
    });
    // Every blocking step watches the deadline itself, and a read it cuts
    // can still complete the answer; this timer only bounds a step that
    // fails to.
    match tokio::time::timeout_at((deadline + Duration::from_secs(2)).into(), rx).await {
        Ok(Ok(outcome)) => outcome,
        Ok(Err(_)) => Err("klipy request failed".into()),
        Err(_) => Err("klipy request failed: Client.Timeout exceeded".into()),
    }
}

#[cfg(test)]
#[path = "klipy_tests.rs"]
mod tests;
