//! http.ServeContent / http.ServeFile / http.FileServer's serveContent, as
//! Go 1.27 net/http/fs.go writes it, streaming the file from disk: the
//! Last-Modified header, checkPreconditions (If-Match, If-Unmodified-Since,
//! If-None-Match, If-Modified-Since, If-Range), the Content-Type from the
//! caller, the extension or DetectContentType, parseRange with single and
//! multipart/byteranges answers, 416 with `bytes */size`, Accept-Ranges,
//! Content-Length and HEAD. Used by uploads::serve (UploadDownload.Serve),
//! landing (landingHandler's http.FileServer) and frontend (serveFrontend's
//! http.FileServer, from disk or from the binary).

use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Response, StatusCode, header};
use std::collections::VecDeque;
use std::io::SeekFrom;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncSeek, AsyncSeekExt};

use crate::web::Ctx;

/// The parts of the request the file servers read. Unlike `&Ctx` (whose
/// body is not Sync) it may be held across an await in a Send future.
#[derive(Clone, Copy)]
pub struct Req<'a> {
    pub method: &'a str,
    pub headers: &'a HeaderMap,
    pub query: Option<&'a str>,
    pub request_id: &'a str,
}

impl<'a> Req<'a> {
    pub fn of(ctx: &'a Ctx) -> Self {
        Req {
            method: ctx.request.method().as_str(),
            headers: ctx.request.headers(),
            query: ctx.request.uri().query(),
            request_id: &ctx.request_id,
        }
    }
}

/// What serveContent reads its body from (Go's io.ReadSeeker): a file on
/// disk, or bytes in memory for a file embedded in the binary.
pub trait Content: AsyncRead + AsyncSeek + Unpin + Send + 'static {}
impl<T: AsyncRead + AsyncSeek + Unpin + Send + 'static> Content for T {}

/// internal.SniffLen: the bytes DetectContentType looks at.
pub const SNIFF_LEN: usize = 512;
/// The size of each body chunk read from the file.
const CHUNK: u64 = 64 << 10;

fn set(headers: &mut HeaderMap, name: &'static str, value: &str) {
    if let Ok(v) = HeaderValue::from_str(value) {
        headers.insert(HeaderName::from_static(name), v);
    }
}

const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const LONG_DAYS: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// http.TimeFormat for Unix seconds.
pub fn http_date(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (y, m, d) = crate::gotime::civil(days);
    let wd = (days + 4).rem_euclid(7) as usize;
    format!(
        "{}, {:02} {} {:04} {:02}:{:02}:{:02} GMT",
        DAYS[wd],
        d,
        MONTHS[m as usize - 1],
        y,
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// A tiny time.Parse for http.ParseTime's three layouts.
struct P<'a>(&'a str);

impl<'a> P<'a> {
    fn lit(&mut self, s: &str) -> Option<()> {
        self.0 = self.0.strip_prefix(s)?;
        Some(())
    }
    /// stdNum: `fixed` needs exactly `n` digits, else 1..=n.
    fn num(&mut self, n: usize, fixed: bool) -> Option<i64> {
        let digits = self
            .0
            .bytes()
            .take(n)
            .take_while(u8::is_ascii_digit)
            .count();
        if digits == 0 || (fixed && digits != n) {
            return None;
        }
        let v = self.0[..digits].parse().ok()?;
        self.0 = &self.0[digits..];
        Some(v)
    }
    /// A name from `names`, matched case-insensitively.
    fn name(&mut self, names: &[&str]) -> Option<usize> {
        for (i, n) in names.iter().enumerate() {
            if self.0.len() >= n.len() && self.0[..n.len()].eq_ignore_ascii_case(n) {
                self.0 = &self.0[n.len()..];
                return Some(i);
            }
        }
        None
    }
    /// Seconds, then an optional fraction (allowed after the seconds).
    fn seconds(&mut self) -> Option<i64> {
        let s = self.num(2, true)?;
        if let Some(rest) = self.0.strip_prefix(['.', ',']) {
            let n = rest.bytes().take_while(u8::is_ascii_digit).count();
            if n > 0 {
                self.0 = &rest[n..];
            }
        }
        Some(s)
    }
    /// A zone abbreviation (MST): three to five upper-case letters, as
    /// time.Parse accepts them with a zero offset.
    fn zone(&mut self) -> Option<()> {
        let n = self.0.bytes().take_while(u8::is_ascii_uppercase).count();
        if !(3..=5).contains(&n) {
            return None;
        }
        self.0 = &self.0[n..];
        Some(())
    }
}

fn days_in(y: i64, m: i64) -> i64 {
    match m {
        2 if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

fn to_secs(y: i64, mon: i64, d: i64, h: i64, mi: i64, s: i64) -> Option<i64> {
    if !(1..=12).contains(&mon) || d < 1 || d > days_in(y, mon) || h > 23 || mi > 59 || s > 59 {
        return None;
    }
    let days = crate::gotime::days_from_civil(y, mon as u32, d as u32);
    Some(days * 86_400 + h * 3600 + mi * 60 + s)
}

/// http.ParseTime: TimeFormat, RFC 850, then ANSI C.
pub fn parse_http_time(v: &str) -> Option<i64> {
    let rfc1123 = || {
        let mut p = P(v);
        p.name(&DAYS)?;
        p.lit(", ")?;
        let d = p.num(2, true)?;
        p.lit(" ")?;
        let mon = p.name(&MONTHS)? as i64 + 1;
        p.lit(" ")?;
        let y = p.num(4, true)?;
        p.lit(" ")?;
        let h = p.num(2, false)?;
        p.lit(":")?;
        let mi = p.num(2, true)?;
        p.lit(":")?;
        let s = p.seconds()?;
        p.lit(" GMT")?;
        p.0.is_empty().then_some(())?;
        to_secs(y, mon, d, h, mi, s)
    };
    let rfc850 = || {
        let mut p = P(v);
        p.name(&LONG_DAYS)?;
        p.lit(", ")?;
        let d = p.num(2, true)?;
        p.lit("-")?;
        let mon = p.name(&MONTHS)? as i64 + 1;
        p.lit("-")?;
        let yy = p.num(2, true)?;
        let y = if yy >= 69 { 1900 + yy } else { 2000 + yy };
        p.lit(" ")?;
        let h = p.num(2, false)?;
        p.lit(":")?;
        let mi = p.num(2, true)?;
        p.lit(":")?;
        let s = p.seconds()?;
        p.lit(" ")?;
        p.zone()?;
        p.0.is_empty().then_some(())?;
        to_secs(y, mon, d, h, mi, s)
    };
    let ansic = || {
        let mut p = P(v);
        p.name(&DAYS)?;
        p.lit(" ")?;
        let mon = p.name(&MONTHS)? as i64 + 1;
        p.lit(" ")?;
        if p.0.starts_with(' ') {
            p.0 = &p.0[1..];
        }
        let d = p.num(2, false)?;
        p.lit(" ")?;
        let h = p.num(2, false)?;
        p.lit(":")?;
        let mi = p.num(2, true)?;
        p.lit(":")?;
        let s = p.seconds()?;
        p.lit(" ")?;
        let y = p.num(4, true)?;
        p.0.is_empty().then_some(())?;
        to_secs(y, mon, d, h, mi, s)
    };
    rfc1123().or_else(rfc850).or_else(ansic)
}

/// textproto.TrimString.
fn trim_ows(s: &str) -> &str {
    s.trim_matches([' ', '\t', '\n', '\r'])
}

/// scanETag: (etag, rest), or ("", "") when s does not start with one.
fn scan_etag(s: &str) -> (&str, &str) {
    let s = trim_ows(s);
    let start = if s.starts_with("W/") { 2 } else { 0 };
    let b = s.as_bytes();
    if b.len() < start + 2 || b[start] != b'"' {
        return ("", "");
    }
    for i in start + 1..b.len() {
        let c = b[i];
        if c == b'"' {
            return (&s[..=i], &s[i + 1..]);
        }
        if !(c == 0x21 || (0x23..=0x7e).contains(&c) || c >= 0x80) {
            return ("", "");
        }
    }
    ("", "")
}

#[derive(PartialEq)]
enum Cond {
    None,
    True,
    False,
}

/// The handler sets no ETag, so every strong match fails.
fn check_if_match(h: &str) -> Cond {
    if h.is_empty() {
        return Cond::None;
    }
    let mut im = h;
    loop {
        im = trim_ows(im);
        if im.is_empty() {
            break;
        }
        if let Some(rest) = im.strip_prefix(',') {
            im = rest;
            continue;
        }
        if im.starts_with('*') {
            return Cond::True;
        }
        let (etag, rest) = scan_etag(im);
        if etag.is_empty() {
            break;
        }
        im = rest;
    }
    Cond::False
}

fn check_if_none_match(h: &str) -> Cond {
    if h.is_empty() {
        return Cond::None;
    }
    let mut buf = h;
    loop {
        buf = trim_ows(buf);
        if buf.is_empty() {
            break;
        }
        if let Some(rest) = buf.strip_prefix(',') {
            buf = rest;
            continue;
        }
        if buf.starts_with('*') {
            return Cond::False;
        }
        let (etag, rest) = scan_etag(buf);
        if etag.is_empty() {
            break;
        }
        buf = rest;
    }
    Cond::True
}

#[derive(Clone, Copy)]
struct Range {
    start: i64,
    length: i64,
}

enum RangeErr {
    Invalid,
    NoOverlap,
}

fn parse_range(s: &str, size: i64) -> Result<Vec<Range>, RangeErr> {
    if s.is_empty() {
        return Ok(Vec::new());
    }
    let Some(spec) = s.strip_prefix("bytes=") else {
        return Err(RangeErr::Invalid);
    };
    if spec.matches(',').count() + 1 > 200 {
        return Ok(Vec::new());
    }
    let mut ranges = Vec::new();
    let mut no_overlap = false;
    let parse = |t: &str| -> Option<i64> {
        // strconv.ParseInt(t, 10, 64): an optional sign, decimal digits.
        let digits = t.strip_prefix(['+', '-']).unwrap_or(t);
        if digits.is_empty() || !digits.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        t.parse().ok()
    };
    for ra in spec.split(',') {
        let ra = trim_ows(ra);
        if ra.is_empty() {
            continue;
        }
        let Some((start, end)) = ra.split_once('-') else {
            return Err(RangeErr::Invalid);
        };
        let (start, end) = (trim_ows(start), trim_ows(end));
        let r = if start.is_empty() {
            if end.is_empty() || end.starts_with('-') {
                return Err(RangeErr::Invalid);
            }
            let mut i = parse(end).filter(|i| *i >= 0).ok_or(RangeErr::Invalid)?;
            if i > size {
                i = size;
            }
            Range {
                start: size - i,
                length: i,
            }
        } else {
            let i = parse(start).filter(|i| *i >= 0).ok_or(RangeErr::Invalid)?;
            if i >= size {
                no_overlap = true;
                continue;
            }
            let length = if end.is_empty() {
                size - i
            } else {
                let mut e = parse(end).filter(|e| i <= *e).ok_or(RangeErr::Invalid)?;
                if e >= size {
                    e = size - 1;
                }
                e - i + 1
            };
            Range { start: i, length }
        };
        ranges.push(r);
    }
    if no_overlap && ranges.is_empty() {
        return Err(RangeErr::NoOverlap);
    }
    Ok(ranges)
}

/// r.Header.Get: the first value. Bytes past ASCII stay non-ASCII (they
/// are etag characters to scanETag and fail every other parser), so a
/// lossy decode answers as Go's raw string does.
fn header_get(req: Req, name: &str) -> String {
    req.headers
        .get(name)
        .map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned())
        .unwrap_or_default()
}

fn respond(status: StatusCode, headers: HeaderMap, body: Body) -> Response<Body> {
    let mut res = Response::new(body);
    *res.status_mut() = status;
    *res.headers_mut() = headers;
    res
}

/// serveError: the cache and validator headers go, then http.Error.
fn serve_error(mut headers: HeaderMap, text: &str, status: StatusCode) -> Response<Body> {
    for k in ["cache-control", "content-encoding", "etag", "last-modified"] {
        headers.remove(k);
    }
    headers.remove(header::CONTENT_LENGTH);
    set(&mut headers, "content-type", "text/plain; charset=utf-8");
    set(&mut headers, "x-content-type-options", "nosniff");
    respond(status, headers, Body::from(format!("{text}\n")))
}

/// The body of a response Go writes no bytes for (304, 412). Go sends a
/// HEAD answer without bytes with no Content-Length; axum would add
/// `Content-Length: 0` for a body of known size, so a HEAD gets an empty
/// body of unknown size instead.
pub fn no_body(method: &str) -> Body {
    if method == "HEAD" {
        Body::from_stream(futures_util::stream::empty::<Result<Bytes, std::io::Error>>())
    } else {
        Body::empty()
    }
}

/// io.ReadFull into a SniffLen buffer: what was read before EOF or an error.
pub async fn read_sniff<F: AsyncRead + Unpin>(file: &mut F) -> std::io::Result<Vec<u8>> {
    let mut buf = vec![0u8; SNIFF_LEN];
    let mut n = 0;
    while n < SNIFF_LEN {
        match file.read(&mut buf[n..]).await {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => {
                buf.truncate(n);
                return Err(e);
            }
        }
    }
    buf.truncate(n);
    Ok(buf)
}

/// One stretch of the body: the bytes written before it (a multipart
/// part header), then `len` bytes of the file from `start`.
struct Part {
    prefix: Bytes,
    start: u64,
    len: u64,
}

struct BodyState<F> {
    file: F,
    parts: VecDeque<Part>,
    /// Bytes of the current part still to copy; None between parts.
    left: Option<u64>,
    trailer: Bytes,
    done: bool,
}

/// io.CopyN from the file: each part's prefix, a seek, its bytes, then the
/// trailer. A read error or a file shorter than its size ends the body
/// with an error, so the connection closes short of Content-Length as
/// Go's does.
fn file_body<F: Content>(file: F, parts: Vec<Part>, trailer: Bytes) -> Body {
    let state = BodyState {
        file,
        parts: parts.into(),
        left: None,
        trailer,
        done: false,
    };
    let stream = futures_util::stream::unfold(state, |mut st| async move {
        loop {
            if st.done {
                return None;
            }
            if let Some(left) = st.left {
                if left == 0 {
                    st.left = None;
                    continue;
                }
                let mut buf = vec![0u8; left.min(CHUNK) as usize];
                match st.file.read(&mut buf).await {
                    Ok(0) => {
                        st.done = true;
                        let e = std::io::Error::from(std::io::ErrorKind::UnexpectedEof);
                        return Some((Err(e), st));
                    }
                    Ok(n) => {
                        buf.truncate(n);
                        st.left = Some(left - n as u64);
                        return Some((Ok(Bytes::from(buf)), st));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => {
                        st.done = true;
                        return Some((Err(e), st));
                    }
                }
            }
            if let Some(part) = st.parts.pop_front() {
                if let Err(e) = st.file.seek(SeekFrom::Start(part.start)).await {
                    st.done = true;
                    return Some((Err(e), st));
                }
                st.left = Some(part.len);
                if !part.prefix.is_empty() {
                    return Some((Ok(part.prefix), st));
                }
                continue;
            }
            st.done = true;
            if st.trailer.is_empty() {
                return None;
            }
            let trailer = std::mem::take(&mut st.trailer);
            return Some((Ok(trailer), st));
        }
    });
    Body::from_stream(stream)
}

/// multipart.Writer's randomBoundary: 30 random bytes in hex.
fn random_boundary() -> String {
    let mut raw = [0u8; 30];
    let _ = getrandom::fill(&mut raw);
    raw.iter().map(|b| format!("{b:02x}")).collect()
}

/// serveContent(w, r, name, modtime, sizeFunc, content).
///
/// `headers` are the ones the handler set before the call. When they hold
/// no Content-Type, `ext_type` is mime.TypeByExtension(filepath.Ext(name))
/// and an empty one means DetectContentType on the file's first bytes; the
/// type is set after the preconditions, as Go sets it. `mod_secs` is the
/// modification time in whole seconds, None for the zero time. `file` is
/// read from its start; `size` is its length.
pub async fn serve_content<F: Content>(
    req: Req<'_>,
    mut headers: HeaderMap,
    ext_type: &str,
    mod_secs: Option<i64>,
    mut file: F,
    size: u64,
) -> Response<Body> {
    let method = req.method;
    let get_or_head = method == "GET" || method == "HEAD";
    // isZeroTime: the zero time and the Unix epoch carry no date.
    let modtime = mod_secs.filter(|s| *s != 0);
    if let Some(m) = modtime {
        set(&mut headers, "last-modified", &http_date(m));
    }
    // checkPreconditions
    let mut ch = check_if_match(&header_get(req, "if-match"));
    if ch == Cond::None {
        let ius = header_get(req, "if-unmodified-since");
        ch = match (ius.is_empty(), modtime) {
            (false, Some(m)) => match parse_http_time(&ius) {
                Some(t) if m <= t => Cond::True,
                Some(_) => Cond::False,
                None => Cond::None,
            },
            _ => Cond::None,
        };
    }
    if ch == Cond::False {
        return respond(StatusCode::PRECONDITION_FAILED, headers, no_body(method));
    }
    let not_modified = |mut headers: HeaderMap| {
        headers.remove(header::CONTENT_TYPE);
        headers.remove(header::CONTENT_LENGTH);
        headers.remove(header::CONTENT_ENCODING);
        respond(StatusCode::NOT_MODIFIED, headers, no_body(method))
    };
    match check_if_none_match(&header_get(req, "if-none-match")) {
        Cond::False => {
            if get_or_head {
                return not_modified(headers);
            }
            return respond(StatusCode::PRECONDITION_FAILED, headers, no_body(method));
        }
        Cond::None => {
            let ims = header_get(req, "if-modified-since");
            if get_or_head
                && !ims.is_empty()
                && let (Some(m), Some(t)) = (modtime, parse_http_time(&ims))
                && m <= t
            {
                return not_modified(headers);
            }
        }
        Cond::True => {}
    }
    let mut range_header = header_get(req, "range");
    if !range_header.is_empty() && get_or_head {
        let ir = header_get(req, "if-range");
        if !ir.is_empty() {
            let (etag, _) = scan_etag(&ir);
            // The handlers set no ETag, so an etag never matches strongly.
            let ok = etag.is_empty()
                && matches!((mod_secs, parse_http_time(&ir)), (Some(m), Some(t)) if t == m);
            if !ok {
                range_header.clear();
            }
        }
    }

    // The Content-Type: the handler's, else by extension, else sniffed.
    let ctype = match headers.get(header::CONTENT_TYPE) {
        Some(v) => String::from_utf8_lossy(v.as_bytes()).into_owned(),
        None => {
            let mut ctype = ext_type.to_string();
            if ctype.is_empty() {
                // io.ReadFull's error is ignored; the seek's is not.
                let head = read_sniff(&mut file).await.unwrap_or_default();
                ctype = crate::uploads::sniff::detect_content_type(&head).to_string();
                if file.seek(SeekFrom::Start(0)).await.is_err() {
                    return serve_error(
                        headers,
                        "seeker can't seek",
                        StatusCode::INTERNAL_SERVER_ERROR,
                    );
                }
            }
            set(&mut headers, "content-type", &ctype);
            ctype
        }
    };

    let size = size as i64;
    let mut ranges = match parse_range(&range_header, size) {
        Ok(r) => r,
        Err(RangeErr::NoOverlap) if size == 0 => Vec::new(),
        Err(RangeErr::NoOverlap) => {
            set(&mut headers, "content-range", &format!("bytes */{size}"));
            return serve_error(
                headers,
                "invalid range: failed to overlap",
                StatusCode::RANGE_NOT_SATISFIABLE,
            );
        }
        Err(RangeErr::Invalid) => {
            return serve_error(headers, "invalid range", StatusCode::RANGE_NOT_SATISFIABLE);
        }
    };
    if ranges.iter().map(|r| r.length).sum::<i64>() > size {
        ranges.clear();
    }
    let mut status = StatusCode::OK;
    let (send_size, parts, trailer) = match ranges.len() {
        0 => (
            size,
            vec![Part {
                prefix: Bytes::new(),
                start: 0,
                len: size as u64,
            }],
            Bytes::new(),
        ),
        1 => {
            let r = ranges[0];
            if let Err(e) = file.seek(SeekFrom::Start(r.start as u64)).await {
                return serve_error(headers, &e.to_string(), StatusCode::RANGE_NOT_SATISFIABLE);
            }
            status = StatusCode::PARTIAL_CONTENT;
            set(
                &mut headers,
                "content-range",
                &format!("bytes {}-{}/{size}", r.start, r.start + r.length - 1),
            );
            let part = Part {
                prefix: Bytes::new(),
                start: r.start as u64,
                len: r.length as u64,
            };
            (r.length, vec![part], Bytes::new())
        }
        _ => {
            status = StatusCode::PARTIAL_CONTENT;
            let boundary = random_boundary();
            set(
                &mut headers,
                "content-type",
                &format!("multipart/byteranges; boundary={boundary}"),
            );
            // multipart.Writer: CreatePart writes "\r\n" before every
            // boundary but the first, then the part's headers in sorted
            // order; Close writes the closing boundary.
            let mut total = 0i64;
            let parts: Vec<Part> = ranges
                .iter()
                .enumerate()
                .map(|(i, r)| {
                    let prefix = format!(
                        "{}--{boundary}\r\nContent-Range: bytes {}-{}/{size}\r\nContent-Type: {ctype}\r\n\r\n",
                        if i > 0 { "\r\n" } else { "" },
                        r.start,
                        r.start + r.length - 1
                    );
                    total += prefix.len() as i64 + r.length;
                    Part {
                        prefix: Bytes::from(prefix),
                        start: r.start as u64,
                        len: r.length as u64,
                    }
                })
                .collect();
            let trailer = format!("\r\n--{boundary}--\r\n");
            total += trailer.len() as i64;
            (total, parts, Bytes::from(trailer))
        }
    };
    set(&mut headers, "accept-ranges", "bytes");
    // Go leaves the length out only when the handler set a Content-Encoding
    // and no range is served; no handler here sets one.
    if !ranges.is_empty() || !headers.contains_key(header::CONTENT_ENCODING) {
        set(&mut headers, "content-length", &send_size.to_string());
    }
    if method == "HEAD" {
        return respond(status, headers, Body::empty());
    }
    respond(status, headers, file_body(file, parts, trailer))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::fs::File;

    #[test]
    fn dates_round_trip() {
        assert_eq!(http_date(0), "Thu, 01 Jan 1970 00:00:00 GMT");
        assert_eq!(http_date(1_766_311_200), "Sun, 21 Dec 2025 10:00:00 GMT");
        assert_eq!(
            parse_http_time("Sun, 21 Dec 2025 10:00:00 GMT"),
            Some(1_766_311_200)
        );
        assert_eq!(
            parse_http_time("Sunday, 21-Dec-25 10:00:00 UTC"),
            Some(1_766_311_200)
        );
        assert_eq!(
            parse_http_time("Sun Dec 21 10:00:00 2025"),
            Some(1_766_311_200)
        );
        assert_eq!(parse_http_time("Sun, 21 Dec 2025 10:00:00 UTC"), None);
        assert_eq!(parse_http_time("Sun, 31 Feb 2025 10:00:00 GMT"), None);
    }

    #[test]
    fn ranges() {
        let r = parse_range("bytes=0-1, -2", 10).ok().unwrap();
        assert_eq!(
            (r[0].start, r[0].length, r[1].start, r[1].length),
            (0, 2, 8, 2)
        );
        assert!(matches!(
            parse_range("bytes=10-", 10),
            Err(RangeErr::NoOverlap)
        ));
        assert!(matches!(
            parse_range("bytes=3-1", 10),
            Err(RangeErr::Invalid)
        ));
        assert!(matches!(
            parse_range("items=0-1", 10),
            Err(RangeErr::Invalid)
        ));
        assert!(parse_range("bytes=-0", 10).ok().unwrap()[0].length == 0);
    }

    #[tokio::test]
    async fn streams_parts_from_the_file() {
        use futures_util::StreamExt;
        let dir = std::env::temp_dir().join(format!("hichat-sc-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("f.bin");
        let data: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(&path, &data).unwrap();
        let file = File::open(&path).await.unwrap();
        let parts = vec![
            Part {
                prefix: Bytes::from_static(b"A"),
                start: 5,
                len: 3,
            },
            Part {
                prefix: Bytes::from_static(b"B"),
                start: 100_000,
                len: 90_000,
            },
        ];
        let body = file_body(file, parts, Bytes::from_static(b"Z"));
        let mut s = body.into_data_stream();
        let mut got = Vec::new();
        while let Some(c) = s.next().await {
            got.extend_from_slice(&c.unwrap());
        }
        let mut want = b"A".to_vec();
        want.extend_from_slice(&data[5..8]);
        want.push(b'B');
        want.extend_from_slice(&data[100_000..190_000]);
        want.push(b'Z');
        assert_eq!(got, want);
        let file = File::open(&path).await.unwrap();
        let short = Part {
            prefix: Bytes::new(),
            start: 199_990,
            len: 20,
        };
        let mut s = file_body(file, vec![short], Bytes::new()).into_data_stream();
        assert_eq!(s.next().await.unwrap().unwrap().len(), 10);
        assert!(s.next().await.unwrap().is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
