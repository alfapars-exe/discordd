//! The Klipy client of handlers/gif.go: `klipyHTTPClient` and
//! `fetchKlipyResults`, with net/http's client and default transport as that
//! code drives them.
//!
//! What Go does and this does too:
//!
//! - one `GET` over TLS to `api.klipy.com:443`, HTTP/1.1, with the three
//!   headers Go's transport writes (`Host`, `User-Agent: Go-http-client/1.1`,
//!   `Accept-Encoding: gzip`) and a gzip answer inflated;
//! - 10 seconds for the whole call, as Client.Timeout cuts it: wherever the
//!   exchange is at that moment (waiting for a connection, writing,
//!   reading a head or a body, between two bytes of a TLS record) it ends
//!   then. The dial is not part of the request, as in Go: it goes on under
//!   its own limits and its connection is kept for the next request;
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
//!   two idle ones at most, 90 seconds idle, closed as soon as the server
//!   closes or writes on one, a response left unread drained for up to
//!   256 KiB and 50 ms, a request that fails on a reused connection before
//!   any answer byte sent again on another one; a request that waits for a
//!   connection takes the first of the one dialled for it and one another
//!   request returns;
//! - what a server writes on a connection with no request outstanding is
//!   logged as net/http logs it ("Unsolicited response received on idle
//!   HTTP channel"), except a 408;
//! - `HTTPS_PROXY` / `NO_PROXY` as http.ProxyFromEnvironment reads them
//!   (httpproxy.rs): a CONNECT tunnel through an `http://` or `https://`
//!   proxy with Go's CONNECT request and `Proxy-Authorization`, or SOCKS5;
//! - every connection makes a full TLS handshake: no session is resumed.
//!
//! What differs is listed in parity-notes/w8-gif.md. The one that shows on
//! the wire: Go offers HTTP/2 and speaks it when Klipy picks it; this
//! client offers and speaks HTTP/1.1 only, which is what Go sends to a
//! server without HTTP/2.
//!
//! Nothing here blocks a thread: the sockets are the runtime's
//! (klipy_net.rs), so any number of calls can wait on Klipy at once, as any
//! number of goroutines can.
//! Recorded Go behaviour: tests/klipy_go_golden.json, written by
//! tools/klipy_golden_test.go from tests/klipy_scenarios.json.

use crate::gojson::{self, Value};
use crate::msgextras::gourl::{self, Url};
use net::{Dialer, Link, Route};
use std::collections::VecDeque;
use std::io::ErrorKind;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::task::Poll;
use std::time::{Duration, Instant};
use tokio::net::TcpStream;
use tokio::sync::oneshot;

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

/// A place in a document the scanner has accepted (`Document::advance`).
/// Values that no field takes are stepped over without recursion, so a
/// document nested as deep as the scanner allows (10,000 levels) costs no
/// stack: the deepest value decoded here is seven structs down.
struct Cursor<'a> {
    doc: &'a [u8],
    at: usize,
}

impl<'a> Cursor<'a> {
    /// The next byte that is not white space, 0 at the end.
    fn peek(&mut self) -> u8 {
        while matches!(self.doc.get(self.at), Some(b' ' | b'\t' | b'\r' | b'\n')) {
            self.at += 1;
        }
        self.doc.get(self.at).copied().unwrap_or(0)
    }

    /// The string literal that starts here, quotes included.
    fn string(&mut self) -> &'a [u8] {
        let start = self.at;
        self.at += 1;
        loop {
            match self.doc.get(self.at) {
                Some(b'\\') => self.at += 2,
                Some(b'"') => {
                    self.at += 1;
                    break;
                }
                Some(_) => self.at += 1,
                None => break,
            }
        }
        self.at = self.at.min(self.doc.len());
        &self.doc[start..self.at]
    }

    /// Steps over the value that starts here, whatever it is, and returns
    /// its text.
    fn skip(&mut self) -> &'a [u8] {
        self.peek();
        let start = self.at;
        let mut depth = 0usize;
        loop {
            match self.doc.get(self.at) {
                None => break,
                Some(b'"') => {
                    self.string();
                }
                Some(b'{' | b'[') => {
                    depth += 1;
                    self.at += 1;
                }
                Some(b'}' | b']') => {
                    depth = depth.saturating_sub(1);
                    self.at += 1;
                }
                // A number or a literal on its own: up to what ends it.
                Some(_) if depth == 0 => {
                    while let Some(c) = self.doc.get(self.at) {
                        if matches!(c, b',' | b'}' | b']' | b' ' | b'\t' | b'\r' | b'\n') {
                            break;
                        }
                        self.at += 1;
                    }
                }
                Some(_) => self.at += 1,
            }
            if depth == 0 {
                break;
            }
        }
        &self.doc[start..self.at]
    }

    /// A string literal as Go unquotes it.
    fn text(&mut self) -> Result<String, ()> {
        match gojson::first_value(self.string()) {
            Ok(Value::Str(s)) => Ok(s),
            _ => Err(()),
        }
    }
}

fn set_string(cur: &mut Cursor, to: &mut String) -> Decoded {
    match cur.peek() {
        b'n' => {
            cur.skip();
            Ok(())
        }
        b'"' => {
            *to = cur.text()?;
            Ok(())
        }
        _ => Err(()),
    }
}

fn set_int(cur: &mut Cursor, to: &mut i64) -> Decoded {
    match cur.peek() {
        b'n' => {
            cur.skip();
            Ok(())
        }
        b'-' | b'0'..=b'9' => {
            let literal = std::str::from_utf8(cur.skip()).map_err(|_| ())?;
            *to = gojson::go_int(literal).ok_or(())?;
            Ok(())
        }
        _ => Err(()),
    }
}

fn set_bool(cur: &mut Cursor, to: &mut bool) -> Decoded {
    let value = match cur.peek() {
        b'n' => None,
        b't' => Some(true),
        b'f' => Some(false),
        _ => return Err(()),
    };
    cur.skip();
    if let Some(value) = value {
        *to = value;
    }
    Ok(())
}

/// A struct value: `null` is a no-op, an object fills the named fields in
/// document order (`field` gets the field's index with the cursor at its
/// value), anything else is a type error. A type error fails the whole
/// decode, as it does for the handler, so nothing after it is looked at.
fn object(
    cur: &mut Cursor,
    names: &[&str],
    mut field: impl FnMut(usize, &mut Cursor) -> Decoded,
) -> Decoded {
    match cur.peek() {
        b'n' => {
            cur.skip();
            Ok(())
        }
        b'{' => {
            cur.at += 1;
            loop {
                match cur.peek() {
                    b'}' => {
                        cur.at += 1;
                        return Ok(());
                    }
                    b',' => {
                        cur.at += 1;
                        continue;
                    }
                    b'"' => {}
                    _ => return Err(()),
                }
                let key = cur.text()?;
                if cur.peek() != b':' {
                    return Err(());
                }
                cur.at += 1;
                match gojson::field_index(names, &key) {
                    Some(i) => field(i, cur)?,
                    None => {
                        cur.skip();
                    }
                }
            }
        }
        _ => Err(()),
    }
}

fn set_media(cur: &mut Cursor, to: &mut Option<Media>) -> Decoded {
    if cur.peek() == b'n' {
        cur.skip();
        *to = None;
        return Ok(());
    }
    if cur.peek() != b'{' {
        return Err(());
    }
    let media = to.get_or_insert_with(Media::default);
    object(cur, &["url", "width", "height", "size"], |i, cur| match i {
        0 => set_string(cur, &mut media.url),
        1 => set_int(cur, &mut media.width),
        2 => set_int(cur, &mut media.height),
        _ => set_int(cur, &mut media.size),
    })
}

fn set_formats(cur: &mut Cursor, to: &mut Formats) -> Decoded {
    object(cur, &["gif", "webp", "mp4"], |i, cur| match i {
        0 => set_media(cur, &mut to.gif),
        1 => set_media(cur, &mut to.webp),
        _ => set_media(cur, &mut to.mp4),
    })
}

fn set_files(cur: &mut Cursor, to: &mut Files) -> Decoded {
    object(cur, &["hd", "md", "sm", "xs"], |i, cur| match i {
        0 => set_formats(cur, &mut to.hd),
        1 => set_formats(cur, &mut to.md),
        2 => set_formats(cur, &mut to.sm),
        _ => set_formats(cur, &mut to.xs),
    })
}

fn set_item(cur: &mut Cursor, to: &mut Item) -> Decoded {
    object(cur, &["id", "slug", "title", "file"], |i, cur| match i {
        0 => set_int(cur, &mut to.id),
        1 => set_string(cur, &mut to.slug),
        2 => set_string(cur, &mut to.title),
        _ => set_files(cur, &mut to.file),
    })
}

fn set_items(cur: &mut Cursor, to: &mut DataWrap) -> Decoded {
    match cur.peek() {
        b'n' => {
            cur.skip();
            to.items.clear();
            to.len = 0;
            Ok(())
        }
        b'[' => {
            cur.at += 1;
            let mut count = 0;
            loop {
                match cur.peek() {
                    b']' => {
                        cur.at += 1;
                        break;
                    }
                    b',' => {
                        cur.at += 1;
                        continue;
                    }
                    0 => return Err(()),
                    _ => {}
                }
                if count >= to.items.len() {
                    to.items.push(Item::default());
                }
                set_item(cur, &mut to.items[count])?;
                count += 1;
            }
            to.len = count;
            if count == 0 {
                // reflect.MakeSlice(.., 0, 0): a fresh, empty slice.
                to.items.clear();
            }
            Ok(())
        }
        _ => Err(()),
    }
}

fn set_data(cur: &mut Cursor, to: &mut DataWrap) -> Decoded {
    object(cur, &["data", "has_next"], |i, cur| match i {
        0 => set_items(cur, to),
        _ => set_bool(cur, &mut to.has_next),
    })
}

fn first_url(options: [Option<&Media>; 3]) -> &str {
    options
        .into_iter()
        .flatten()
        .map(|m| m.url.as_str())
        .find(|u| !u.is_empty())
        .unwrap_or("")
}

/// The tail of fetchKlipyResults: the document (one JSON value the scanner
/// has accepted) into results.
fn page_of(document: &[u8]) -> Result<Page, String> {
    let mut resp = ApiResponse::default();
    let mut cur = Cursor {
        doc: document,
        at: 0,
    };
    let decoded = match cur.peek() {
        b'{' | b'n' => object(&mut cur, &["result", "data"], |i, cur| match i {
            0 => set_bool(cur, &mut resp.result),
            _ => set_data(cur, &mut resp.data),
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

/// What one read of the connection asks for: a whole TLS record fits.
const READ_SIZE: usize = 16 * 1024;

/// One connection to Klipy (persistConn).
struct Conn {
    link: Link,
    /// Read from the peer and not consumed yet.
    buf: Vec<u8>,
    /// It has carried a request before, or has sat in the idle pool
    /// (persistConn.isReused).
    reused: bool,
    scratch: Box<[u8; READ_SIZE]>,
}

fn left(deadline: Instant) -> Result<Duration, Stop> {
    let d = deadline.saturating_duration_since(Instant::now());
    if d.is_zero() {
        Err(Stop::Timeout)
    } else {
        Ok(d)
    }
}

fn until(deadline: Instant) -> tokio::time::Instant {
    tokio::time::Instant::from_std(deadline)
}

/// What an idle connection shows when it is looked at without waiting.
enum Idleness {
    /// Nothing has arrived.
    Quiet,
    /// The peer has closed it, or it has failed.
    Closed,
    /// The peer has sent something nobody asked for; it is in `buf`.
    Data,
}

impl Conn {
    fn new(link: Link) -> Self {
        Conn {
            link,
            buf: Vec::new(),
            reused: false,
            scratch: Box::new([0; READ_SIZE]),
        }
    }

    /// Reads once from the peer into `buf`: what one TLS record holds, at
    /// most. It ends at the deadline wherever the peer has stopped: between
    /// records, inside one, or sending a byte now and then.
    async fn fill(&mut self, deadline: Instant) -> Result<(), Stop> {
        left(deadline)?;
        match self.link.read(&mut self.scratch[..], deadline).await? {
            0 => Err(Stop::Eof),
            n => {
                self.buf.extend_from_slice(&self.scratch[..n]);
                Ok(())
            }
        }
    }

    async fn send(&mut self, bytes: &[u8], deadline: Instant) -> Result<(), Stop> {
        left(deadline)?;
        self.link.write_all(bytes, deadline).await
    }

    /// The transport's read loop on an idle connection: one read of what
    /// bufio would take (4096 bytes of one record), without waiting.
    fn peek(&mut self) -> Idleness {
        if !self.buf.is_empty() {
            return Idleness::Data;
        }
        match self.link.try_read(&mut self.scratch[..LINE_BUFFER]) {
            Ok(0) => Idleness::Closed,
            Ok(n) => {
                self.buf.extend_from_slice(&self.scratch[..n]);
                Idleness::Data
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => Idleness::Quiet,
            Err(_) => Idleness::Closed,
        }
    }

    /// The next response head's bytes, without the blank line. `budget` is
    /// what is left of the transport's header limit.
    async fn head_bytes(
        &mut self,
        deadline: Instant,
        budget: &mut usize,
    ) -> Result<Vec<u8>, String> {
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
            self.fill(deadline).await.map_err(|s| s.text())?;
        }
    }
}

impl Drop for Conn {
    /// tls.Conn.Close: a close_notify, written if the socket takes it at once.
    fn drop(&mut self) {
        self.link.close();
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
    async fn pull(
        &mut self,
        conn: &mut Conn,
        out: &mut Vec<u8>,
        want: usize,
        deadline: Instant,
    ) -> Pull {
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
            match conn.fill(deadline).await {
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
    async fn read(
        &mut self,
        conn: &mut Conn,
        out: &mut Vec<u8>,
        want: usize,
        deadline: Instant,
    ) -> Pull {
        if self.gzip.is_none() {
            return self.body.pull(conn, out, want, deadline).await;
        }
        let mut raw = Vec::new();
        loop {
            let gz = self.gzip.as_mut().expect("gzip");
            if !gz.ready.is_empty() {
                let k = want.min(gz.ready.len());
                out.extend(gz.ready.drain(..k));
                return Pull::Data;
            }
            if let Some(end) = self.gzip_end {
                return end;
            }
            raw.clear();
            let pulled = self.body.pull(conn, &mut raw, GZIP_READ, deadline).await;
            let gz = self.gzip.as_mut().expect("gzip");
            match pulled {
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
    async fn discard(&mut self, conn: &mut Conn, limit: usize, deadline: Instant) {
        let mut sink = Vec::new();
        while sink.len() < limit {
            let want = limit - sink.len();
            if !matches!(self.read(conn, &mut sink, want, deadline).await, Pull::Data) {
                break;
            }
        }
    }
}

// ---------------------------------------------------------------- transport

/// Stops the task that watches an idle connection when the connection
/// leaves the pool.
struct Watch(tokio::task::AbortHandle);

impl Drop for Watch {
    fn drop(&mut self) {
        self.0.abort();
    }
}

struct Idle {
    id: u64,
    since: Instant,
    conn: Conn,
    _watch: Watch,
}

/// A request waiting for a connection (wantConn): it takes whichever comes
/// first, a connection another request has finished with or the one being
/// dialled for it.
struct Want {
    slot: Mutex<Option<oneshot::Sender<Result<Conn, String>>>>,
}

impl Want {
    /// wantConn.tryDeliver: hands the request a connection, or its dial's
    /// error. Refused, and given back, when the request already has its
    /// answer or has gone.
    fn deliver(&self, what: Result<Conn, String>) -> Result<(), Result<Conn, String>> {
        match self.slot.lock().expect("want").take() {
            Some(tx) => tx.send(what),
            None => Err(what),
        }
    }

    fn waiting(&self) -> bool {
        self.slot
            .lock()
            .expect("want")
            .as_ref()
            .is_some_and(|tx| !tx.is_closed())
    }
}

#[derive(Default)]
struct Pool {
    /// Transport.idleConn: most recently used last.
    idle: Vec<Idle>,
    /// Transport.idleConnWait.
    waiters: VecDeque<Arc<Want>>,
}

/// http.DefaultTransport for this client: the idle pool and how to dial.
pub struct Transport {
    dialer: Dialer,
    pool: Mutex<Pool>,
    next_id: AtomicU64,
    /// The first hops dialled, as the transport names them.
    #[cfg(test)]
    pub(crate) dials: Mutex<Vec<String>>,
    /// Work in progress: calls, dials, and connections being put away.
    #[cfg(test)]
    pub(crate) busy: std::sync::atomic::AtomicUsize,
    /// The lines given to the standard logger.
    #[cfg(test)]
    pub(crate) logged: Mutex<Vec<String>>,
    /// Whether each connection dialled resumed a TLS session.
    #[cfg(test)]
    pub(crate) resumed: Mutex<Vec<bool>>,
}

/// The process-wide transport, as klipyHTTPClient shares http.DefaultTransport.
pub static TRANSPORT: LazyLock<Arc<Transport>> =
    LazyLock::new(|| Arc::new(Transport::new(net::system_roots(), Route::System)));

/// is408Message: the start of an HTTP/1.x 408 answer, which servers send
/// on a connection they are about to close for being idle.
fn is_408(buf: &[u8]) -> bool {
    buf.len() >= 12 && &buf[..7] == b"HTTP/1." && &buf[8..12] == b" 408"
}

/// fmt's %q of a byte slice: strconv.Quote, a byte that is not UTF-8 as \xNN.
pub(crate) fn go_quote_bytes(bytes: &[u8]) -> String {
    let mut out = String::from("\"");
    for chunk in bytes.utf8_chunks() {
        let quoted = crate::social::go_quote(chunk.valid());
        out.push_str(&quoted[1..quoted.len() - 1]);
        for b in chunk.invalid() {
            out.push_str(&format!("\\x{b:02x}"));
        }
    }
    out.push('"');
    out
}

/// The line net/http logs when a server writes on a connection that has no
/// request outstanding (readLoopPeekFailLocked). `buffered` is what the
/// connection's 4096-byte reader holds; the error is nil whenever there are
/// bytes to show.
fn unsolicited_line(buffered: &[u8]) -> Option<String> {
    let buffered = &buffered[..buffered.len().min(LINE_BUFFER)];
    if is_408(buffered) {
        return None;
    }
    Some(format!(
        "Unsolicited response received on idle HTTP channel starting with {}; err=<nil>",
        go_quote_bytes(buffered)
    ))
}

/// A line of the standard logger as pkg/logx records it: an INFO record
/// with via_stdlog, its message with secrets masked and cut to 1024 bytes.
/// INFO records are printed and not stored.
fn stdlog_record(line: &str) -> String {
    format!(
        "INFO {} via_stdlog=true",
        crate::admin::applog::safe_log_string(line, 1024)
    )
}

impl Transport {
    fn new(roots: rustls::RootCertStore, route: Route) -> Self {
        Transport {
            dialer: Dialer::new(roots, route),
            pool: Mutex::new(Pool::default()),
            next_id: AtomicU64::new(1),
            #[cfg(test)]
            dials: Mutex::new(Vec::new()),
            #[cfg(test)]
            busy: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(test)]
            logged: Mutex::new(Vec::new()),
            #[cfg(test)]
            resumed: Mutex::new(Vec::new()),
        }
    }

    /// Counts work in progress, for tests that wait for it to end.
    fn work(&self, _start: bool) {
        #[cfg(test)]
        if _start {
            self.busy.fetch_add(1, Ordering::SeqCst);
        } else {
            self.busy.fetch_sub(1, Ordering::SeqCst);
        }
    }

    /// log.Printf of the unsolicited-response line.
    fn unsolicited(&self, buffered: &[u8]) {
        let Some(line) = unsolicited_line(buffered) else {
            return;
        };
        eprintln!("{}", stdlog_record(&line));
        #[cfg(test)]
        self.logged.lock().expect("logged").push(line);
    }

    /// persistConn.readLoop for a connection in the idle pool: it is closed
    /// as soon as the peer closes it or writes on it, and when it has sat
    /// unused for IdleConnTimeout.
    fn watch(self: &Arc<Self>, id: u64, since: Instant, socket: Arc<TcpStream>) -> Watch {
        let transport = Arc::downgrade(self);
        let expiry = until(since + IDLE_TIMEOUT);
        let task = tokio::spawn(async move {
            loop {
                let expired = tokio::select! {
                    ready = socket.readable() => ready.is_err(),
                    () = tokio::time::sleep_until(expiry) => true,
                };
                let Some(transport) = transport.upgrade() else {
                    return;
                };
                let gone = {
                    let mut pool = transport.pool.lock().expect("pool");
                    let Some(at) = pool.idle.iter().position(|i| i.id == id) else {
                        return;
                    };
                    if !expired && matches!(pool.idle[at].conn.peek(), Idleness::Quiet) {
                        None
                    } else {
                        Some(pool.idle.remove(at))
                    }
                };
                if let Some(gone) = gone {
                    if !gone.conn.buf.is_empty() {
                        transport.unsolicited(&gone.conn.buf);
                    }
                    return;
                }
            }
        });
        Watch(task.abort_handle())
    }

    /// Transport.tryPutIdleConn: to a request that is waiting for a
    /// connection, else into the pool unless the host has its idle share.
    fn put_idle(self: &Arc<Self>, mut conn: Conn) {
        conn.reused = true;
        // tryPutIdleConn decides first (transport.go:2618-2623): a
        // connection no request waits for and the pool has no room for
        // (errTooManyIdleHost, :1208-1210) ends the read loop there, and
        // nothing looks at it again, so nothing is logged.
        if !self.keeps() {
            return;
        }
        // The read loop looks at the connection as soon as nothing is
        // expected on it: bytes that are already there are an answer nobody
        // asked for, logged, and the connection is closed.
        match conn.peek() {
            Idleness::Quiet => {}
            Idleness::Closed => return,
            Idleness::Data => {
                self.unsolicited(&conn.buf);
                return;
            }
        }
        let mut pool = self.pool.lock().expect("pool");
        let mut conn = Some(conn);
        while let Some(want) = pool.waiters.pop_front() {
            match want.deliver(Ok(conn.take().expect("conn"))) {
                Ok(()) => return,
                Err(Ok(back)) => conn = Some(back),
                Err(Err(_)) => return,
            }
        }
        let conn = conn.expect("conn");
        if pool.idle.len() >= MAX_IDLE {
            return;
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let since = Instant::now();
        let watch = self.watch(id, since, conn.link.socket());
        pool.idle.push(Idle {
            id,
            since,
            conn,
            _watch: watch,
        });
    }

    /// Whether tryPutIdleConn would keep a connection now: a request that
    /// still waits takes it, else the pool has room for it.
    fn keeps(&self) -> bool {
        let pool = self.pool.lock().expect("pool");
        pool.waiters.iter().any(|w| w.waiting()) || pool.idle.len() < MAX_IDLE
    }

    /// Transport.CloseIdleConnections.
    #[cfg(test)]
    pub(crate) fn close_idle(&self) {
        let idle = std::mem::take(&mut self.pool.lock().expect("pool").idle);
        drop(idle);
    }

    /// Transport.queueForDial and dialConnFor: a new connection, dialled
    /// beside the request. It goes to the request if that still waits, else
    /// to the pool: Go does not stop a dial when its request gives up.
    fn start_dial(self: &Arc<Self>, want: Arc<Want>) {
        #[cfg(test)]
        self.dials
            .lock()
            .expect("dials")
            .push(self.dialer.first_hop());
        let transport = self.clone();
        self.work(true);
        tokio::spawn(async move {
            let dialled = transport.dialer.dial().await.map(Conn::new);
            #[cfg(test)]
            if let Ok(conn) = &dialled {
                transport
                    .resumed
                    .lock()
                    .expect("resumed")
                    .push(conn.link.resumed());
            }
            if let Err(Ok(conn)) = want.deliver(dialled) {
                transport.put_idle(conn);
            }
            transport.work(false);
        });
    }

    /// Transport.getConn: the most recently used idle connection, or the
    /// first of a connection another request returns and a new one.
    async fn get_conn(self: &Arc<Self>, deadline: Instant) -> Result<Conn, String> {
        let (tx, mut rx) = oneshot::channel();
        let want = Arc::new(Want {
            slot: Mutex::new(Some(tx)),
        });
        let mut retired = Vec::new();
        let found = {
            let mut pool = self.pool.lock().expect("pool");
            let mut found = None;
            while let Some(Idle {
                since, mut conn, ..
            }) = pool.idle.pop()
            {
                if since.elapsed() < IDLE_TIMEOUT && matches!(conn.peek(), Idleness::Quiet) {
                    found = Some(conn);
                    break;
                }
                retired.push(conn);
            }
            if found.is_none() {
                while pool.waiters.front().is_some_and(|w| !w.waiting()) {
                    pool.waiters.pop_front();
                }
                pool.waiters.push_back(want.clone());
            }
            found
        };
        for conn in retired {
            if !conn.buf.is_empty() {
                self.unsolicited(&conn.buf);
            }
        }
        if let Some(conn) = found {
            return Ok(conn);
        }
        self.start_dial(want);
        match tokio::time::timeout_at(until(deadline), &mut rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err("no connection".into()),
            Err(_) => {
                // wantConn.cancel: a connection that arrived at the same
                // moment goes to the pool.
                rx.close();
                if let Ok(Ok(conn)) = rx.try_recv() {
                    self.put_idle(conn);
                }
                Err(Stop::Timeout.text())
            }
        }
    }

    /// Transport.roundTrip: the request on an idle or new connection, up to
    /// the response head. A request that fails on a reused connection
    /// before any answer byte is sent again (shouldRetryRequest).
    async fn round_trip(
        self: &Arc<Self>,
        request: &[u8],
        deadline: Instant,
    ) -> Result<(Conn, Response), String> {
        loop {
            left(deadline).map_err(|s| s.text())?;
            let mut conn = self.get_conn(deadline).await?;
            let first = match conn.send(request, deadline).await {
                Ok(()) => conn.fill(deadline).await,
                Err(stop) => Err(stop),
            };
            match first {
                Ok(()) => {}
                Err(Stop::Timeout) => return Err(Stop::Timeout.text()),
                Err(_) if conn.reused => continue,
                Err(stop) => return Err(stop.text()),
            }
            let mut budget = MAX_HEAD;
            let (head, transfer) = loop {
                let head = parse_head(&conn.head_bytes(deadline, &mut budget).await?, false)?;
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

    /// What the transport's read loop does once the caller closes a
    /// response body: the connection goes back to the pool if the body was
    /// read to its end, or can be within 256 KiB and 50 ms; otherwise it is
    /// closed.
    async fn settle(self: &Arc<Self>, mut conn: Conn, mut response: Response) {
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
                match response
                    .body
                    .pull(&mut conn, &mut sink, 8192, deadline)
                    .await
                {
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
        self.put_idle(conn);
    }

    /// `settle` while the client goes on to its next request, as the read
    /// loop runs beside the client: what needs no waiting is done before
    /// the client looks for a connection, the rest beside it.
    async fn settle_beside(self: &Arc<Self>, conn: Conn, response: Response) {
        let transport = self.clone();
        let mut rest = Box::pin(async move { transport.settle(conn, response).await });
        let done = std::future::poll_fn(|cx| Poll::Ready(rest.as_mut().poll(cx).is_ready())).await;
        if !done {
            let transport = self.clone();
            self.work(true);
            tokio::spawn(async move {
                rest.await;
                transport.work(false);
            });
        }
    }

    /// fetchKlipyResults(url) from the guard on: the outcome, and the
    /// connection with the response whose body the caller then closes.
    async fn exchange(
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
            let (mut conn, mut response) = match self.round_trip(&request, deadline).await {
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
                    response.discard(&mut conn, REDIRECT_SLURP, deadline).await;
                }
                if let Some(why) = refused {
                    return (
                        Err(format!("klipy request failed: {why}")),
                        Some((conn, response)),
                    );
                }
                self.settle_beside(conn, response).await;
                // refererForURL: the last URL without its userinfo.
                let mut last = url.clone();
                last.user = None;
                referer = Some(last.string());
                url = next;
                continue;
            }

            if response.status != 200 {
                response.discard(&mut conn, ERROR_BODY, deadline).await;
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
                        response
                            .read(&mut conn, &mut document.bytes, want, deadline)
                            .await,
                        Pull::Data
                    ),
                };
                match document.advance(ended) {
                    Verdict::Pending => {}
                    Verdict::Fail => break Err("klipy response decode failed".to_string()),
                    Verdict::Value(end) => break page_of(&document.bytes[..end]),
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

/// fetchKlipyResults(url) under the client's 10 second timeout.
///
/// The exchange runs on a task of its own: the answer comes back as soon as
/// it is known, and what the transport still does with the connection (the
/// read loop's work once the body is closed) follows it. Every wait inside
/// ends at the deadline at the latest, whatever the peer is doing, so the
/// answer is never later than that; nothing here holds a thread.
pub async fn fetch(transport: &Arc<Transport>, url: String) -> Result<Page, String> {
    let deadline = Instant::now() + TIMEOUT;
    let (tx, rx) = oneshot::channel();
    let transport = transport.clone();
    transport.work(true);
    tokio::spawn(async move {
        let (outcome, rest) = transport.exchange(&url, deadline).await;
        let _ = tx.send(outcome);
        if let Some((conn, response)) = rest {
            transport.settle(conn, response).await;
        }
        transport.work(false);
    });
    match rx.await {
        Ok(outcome) => outcome,
        Err(_) => Err("klipy request failed".into()),
    }
}

#[path = "klipy_net.rs"]
mod net;

#[cfg(test)]
#[path = "klipy_tests.rs"]
mod tests;
