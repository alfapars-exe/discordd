//! GET /api/uploads/... (handlers/upload_download.go UploadDownloadHandler):
//! the path rules, the access decision (access.rs), and the bytes as
//! http.ServeContent (Go 1.27 net/http/fs.go) writes them: Last-Modified,
//! the If-Match / If-Unmodified-Since / If-None-Match / If-Modified-Since /
//! If-Range preconditions, single and multipart/byteranges ranges, 416 with
//! `bytes */size`, and HEAD.

use super::access::{self, Decision};
use crate::goresp;
use crate::web::{App, Ctx, HandlerFuture};
use axum::body::Body;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Response, StatusCode, header};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

const PREFIX: &str = "/api/uploads/";

/// inlineMimes: the sniffed types the browser may render in place.
const INLINE: [&str; 14] = [
    "image/jpeg",
    "image/png",
    "image/gif",
    "image/webp",
    "image/bmp",
    "image/avif",
    "image/x-icon",
    "video/mp4",
    "video/webm",
    "audio/mpeg",
    "audio/ogg",
    "application/ogg",
    "audio/wave",
    "application/pdf",
];

fn not_found() -> Response<Body> {
    goresp::http_error(StatusCode::NOT_FOUND, "404 page not found")
}

/// UploadDownloadHandler.Serve.
pub fn serve(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        // r.URL.Path is the unescaped path.
        let path = crate::mux::path_unescape(ctx.request.uri().path());
        let name = path.strip_prefix(PREFIX).unwrap_or(&path).to_string();
        if name.is_empty() || name.contains("..") || name.contains('\\') {
            return not_found();
        }
        let rooted = format!("/{name}");
        if crate::mux::path_clean(&rooted) != rooted {
            return not_found();
        }
        let file_url = format!("{PREFIX}{name}");
        let creds = access::Creds::of(&ctx);
        let decision = match access::authorize(&app, &creds, &file_url).await {
            Ok(d) => d,
            Err(access::Failure::BotToken) => {
                return goresp::error_message(
                    StatusCode::NOT_IMPLEMENTED,
                    "not implemented in the Rust server yet: bot token authentication",
                );
            }
            Err(access::Failure::Db(e)) => {
                eprintln!(
                    "ERROR media access lookup failed request_id={} err={e}",
                    ctx.request_id
                );
                crate::logx::diagnostic_error(
                    500,
                    "HTTP_INTERNAL",
                    "internal",
                    &crate::logx::err_text(&e),
                );
                return goresp::write_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "media access lookup failed",
                    "INTERNAL",
                    &ctx.request_id,
                );
            }
        };
        match decision {
            Decision::RequiresAuth => {
                goresp::error_message(StatusCode::UNAUTHORIZED, "authentication required")
            }
            Decision::Forbidden => {
                goresp::error_message(StatusCode::FORBIDDEN, "no access to this resource")
            }
            Decision::NotFound => not_found(),
            Decision::Public | Decision::Allowed => {
                serve_file(&app.uploads.upload_dir, &ctx, &name)
            }
        }
    })
}

/// downloadName: the on-disk name without its "{16 hex}_" prefix.
fn download_name(name: &str) -> String {
    let base = match name.rfind('/') {
        Some(i) => &name[i + 1..],
        None => name,
    };
    let b = base.as_bytes();
    let stripped = if b.len() > 16
        && b[16] == b'_'
        && b[..16]
            .iter()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(c))
    {
        &base[17..]
    } else {
        base
    };
    if stripped.is_empty() || stripped == "." {
        "download".into()
    } else {
        stripped.into()
    }
}

fn rfc5987(s: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::new();
    for &c in s.as_bytes() {
        if c.is_ascii_alphanumeric() || b"!#$&+-.^_`|~".contains(&c) {
            out.push(c as char);
        } else {
            out.push('%');
            out.push(HEX[(c >> 4) as usize] as char);
            out.push(HEX[(c & 15) as usize] as char);
        }
    }
    out
}

/// contentDisposition: the ASCII fallback and the RFC 5987 form.
pub fn content_disposition(disp: &str, filename: &str) -> String {
    let mut clean: String = filename
        .chars()
        .filter(|&c| !((c as u32) < 0x20 || c as u32 == 0x7f))
        .collect();
    if clean.is_empty() {
        clean = "download".into();
    }
    let mut ascii = String::new();
    for c in clean.chars() {
        match c {
            '"' | '\\' => {
                ascii.push('\\');
                ascii.push(c);
            }
            c if c as u32 > 0x7e => ascii.push('_'),
            c => ascii.push(c),
        }
    }
    format!(
        "{disp}; filename=\"{ascii}\"; filename*=UTF-8''{}",
        rfc5987(&clean)
    )
}

fn set(headers: &mut HeaderMap, name: &'static str, value: &str) {
    if let Ok(v) = HeaderValue::from_str(value) {
        headers.insert(HeaderName::from_static(name), v);
    }
}

/// serveFile.
fn serve_file(upload_dir: &str, ctx: &Ctx, name: &str) -> Response<Body> {
    let Some(full) = super::safe_join(upload_dir, name) else {
        return not_found();
    };
    let Ok(meta) = std::fs::metadata(&full) else {
        return not_found();
    };
    if meta.is_dir() {
        return not_found();
    }
    let Ok(content) = std::fs::read(&full) else {
        return not_found();
    };
    let sniffed = super::sniff::detect_content_type(&content);
    let mime = super::sniff::refine_mime(&super::sniff::normalize_mime(sniffed), name);
    let mut headers = HeaderMap::new();
    set(&mut headers, "cache-control", "private, max-age=3600");
    set(&mut headers, "x-content-type-options", "nosniff");
    let fname = download_name(name);
    if INLINE.contains(&mime.as_str()) {
        set(&mut headers, "content-type", &mime);
        set(
            &mut headers,
            "content-disposition",
            &content_disposition("inline", &fname),
        );
    } else {
        set(&mut headers, "content-type", "application/octet-stream");
        set(
            &mut headers,
            "content-disposition",
            &content_disposition("attachment", &fname),
        );
        set(&mut headers, "content-security-policy", "sandbox");
    }
    // Go's ModTime keeps nanoseconds; Last-Modified and the date checks use
    // whole seconds.
    let mod_secs = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64);
    serve_content(ctx, headers, mod_secs, &content)
}

// ---------------------------------------------------------------- http.ServeContent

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

fn header_get<'a>(ctx: &'a Ctx, name: &str) -> &'a str {
    ctx.request
        .headers()
        .get(name)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
}

fn respond(status: StatusCode, headers: HeaderMap, body: Vec<u8>) -> Response<Body> {
    let mut res = Response::new(Body::from(body));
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
    respond(status, headers, format!("{text}\n").into_bytes())
}

pub(crate) fn serve_content(
    ctx: &Ctx,
    mut headers: HeaderMap,
    mod_secs: Option<i64>,
    content: &[u8],
) -> Response<Body> {
    let method = ctx.request.method().as_str().to_string();
    let get_or_head = method == "GET" || method == "HEAD";
    // isZeroTime: the zero time and the Unix epoch carry no date.
    let modtime = mod_secs.filter(|s| *s != 0);
    if let Some(m) = modtime {
        set(&mut headers, "last-modified", &http_date(m));
    }
    // checkPreconditions
    let mut ch = check_if_match(header_get(ctx, "if-match"));
    if ch == Cond::None {
        let ius = header_get(ctx, "if-unmodified-since");
        ch = match (ius.is_empty(), modtime) {
            (false, Some(m)) => match parse_http_time(ius) {
                Some(t) if m <= t => Cond::True,
                Some(_) => Cond::False,
                None => Cond::None,
            },
            _ => Cond::None,
        };
    }
    if ch == Cond::False {
        return respond(StatusCode::PRECONDITION_FAILED, headers, Vec::new());
    }
    let not_modified = |mut headers: HeaderMap| {
        headers.remove(header::CONTENT_TYPE);
        headers.remove(header::CONTENT_LENGTH);
        headers.remove(header::CONTENT_ENCODING);
        respond(StatusCode::NOT_MODIFIED, headers, Vec::new())
    };
    match check_if_none_match(header_get(ctx, "if-none-match")) {
        Cond::False => {
            if get_or_head {
                return not_modified(headers);
            }
            return respond(StatusCode::PRECONDITION_FAILED, headers, Vec::new());
        }
        Cond::None => {
            let ims = header_get(ctx, "if-modified-since");
            if get_or_head
                && !ims.is_empty()
                && let (Some(m), Some(t)) = (modtime, parse_http_time(ims))
                && m <= t
            {
                return not_modified(headers);
            }
        }
        Cond::True => {}
    }
    let mut range_header = header_get(ctx, "range").to_string();
    if !range_header.is_empty() && get_or_head {
        let ir = header_get(ctx, "if-range");
        if !ir.is_empty() {
            let (etag, _) = scan_etag(ir);
            let ok = if !etag.is_empty() {
                false
            } else {
                match (mod_secs, parse_http_time(ir)) {
                    (Some(m), Some(t)) => t == m,
                    _ => false,
                }
            };
            if !ok {
                range_header.clear();
            }
        }
    }

    let ctype = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let size = content.len() as i64;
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
    let body: Vec<u8> = match ranges.len() {
        0 => content.to_vec(),
        1 => {
            let r = ranges[0];
            status = StatusCode::PARTIAL_CONTENT;
            set(
                &mut headers,
                "content-range",
                &format!("bytes {}-{}/{size}", r.start, r.start + r.length - 1),
            );
            content[r.start as usize..(r.start + r.length) as usize].to_vec()
        }
        _ => {
            status = StatusCode::PARTIAL_CONTENT;
            let mut raw = [0u8; 30];
            let _ = getrandom::fill(&mut raw);
            let boundary: String = raw.iter().map(|b| format!("{b:02x}")).collect();
            set(
                &mut headers,
                "content-type",
                &format!("multipart/byteranges; boundary={boundary}"),
            );
            let mut out = Vec::new();
            for (i, r) in ranges.iter().enumerate() {
                if i > 0 {
                    out.extend_from_slice(b"\r\n");
                }
                out.extend_from_slice(
                    format!(
                        "--{boundary}\r\nContent-Range: bytes {}-{}/{size}\r\nContent-Type: {ctype}\r\n\r\n",
                        r.start,
                        r.start + r.length - 1
                    )
                    .as_bytes(),
                );
                out.extend_from_slice(&content[r.start as usize..(r.start + r.length) as usize]);
            }
            out.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
            out
        }
    };
    set(&mut headers, "accept-ranges", "bytes");
    set(&mut headers, "content-length", &body.len().to_string());
    if method == "HEAD" {
        return respond(status, headers, Vec::new());
    }
    respond(status, headers, body)
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn names_and_ranges() {
        assert_eq!(download_name("0123456789abcdef_cat.png"), "cat.png");
        assert_eq!(download_name("soundboard/0123456789abcdef_"), "download");
        assert_eq!(
            content_disposition("inline", "a\"b\u{e7}.png"),
            "inline; filename=\"a\\\"b_.png\"; filename*=UTF-8''a%22b%C3%A7.png"
        );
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
    }
}
