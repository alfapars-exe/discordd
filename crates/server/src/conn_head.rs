//! net/http's reading of a request head, as conn.serve and readRequest do it
//! (Go 1.27.5: net/http/server.go `(*conn).readRequest` and the error switch
//! in `(*conn).serve`, net/http/request.go `readRequestLimit`,
//! net/textproto/reader.go `readMIMEHeader`, net/http/transfer.go
//! `readTransfer`, net/url `ParseRequestURI`).
//!
//! hyper parses heads by its own rules: it answers some heads Go refuses,
//! refuses some Go answers, and frames its own refusals differently (an
//! empty body with Content-Length and Date where Go writes its text raw, to
//! the close). The connection layer (`linger::LingerStream`) therefore holds
//! each head back from hyper until it is complete, and judges it here first:
//!
//! - [`Verdict::Refuse`]: Go's own answer, written raw on the socket, then
//!   the connection closes (431 after closeWriteAndWait's FIN and wait).
//! - [`Verdict::Accept`]: the head goes on to hyper, rewritten only where Go
//!   reads it and hyper would not: a folded header line joined, `HTTP/1.x`
//!   with x above 1 read as HTTP/1.1, the `PRI * HTTP/2.0` upgrade request as
//!   HTTP/1.1, a Transfer-Encoding on HTTP/1.0 dropped, a Content-Length
//!   next to `chunked` dropped (both as readTransfer deletes them).
//! - [`Verdict::More`]: not a whole head yet.

use axum::http::{HeaderName, HeaderValue};

/// conn.serve's errorHeaders.
const ERROR_HEADERS: &str =
    "\r\nContent-Type: text/plain; charset=utf-8\r\nConnection: close\r\n\r\n";

/// Server.initialReadLimitSize: DefaultMaxHeaderBytes (1 MiB) + 4096.
pub const READ_LIMIT: usize = (1 << 20) + 4096;

/// hyper refuses a head that does not fit its read buffer (8 KiB + 400 KiB,
/// which axum::serve gives no way to raise) with a 431 of its own, where Go
/// reads up to READ_LIMIT. Past this size, the header lines hyper has no use
/// for go around it (`Accepted::aside`).
const HYPER_HEAD: usize = 256 << 10;

/// hyper's DEFAULT_MAX_HEADERS: more header lines than this get its 431,
/// where Go takes MAX_HEADER_VALUES. They go around it as well.
const HYPER_HEADERS: usize = 100;

/// The headers hyper frames the message and the connection by.
const FRAMING: [&str; 6] = [
    "Host",
    "Connection",
    "Content-Length",
    "Transfer-Encoding",
    "Expect",
    "Upgrade",
];

/// DefaultMaxHeaderValueCount.
const MAX_HEADER_VALUES: i64 = 500;

/// What the server does with the bytes in hand.
#[derive(Debug, PartialEq, Eq)]
pub enum Verdict {
    More,
    Refuse(Refusal),
    Accept(Accepted),
}

/// conn.serve's answer to a head readRequest refused.
#[derive(Debug, PartialEq, Eq, Clone)]
pub enum Refusal {
    /// `400 Bad Request` (any error readRequest returns as is).
    BadRequest,
    /// statusError: `<code> <StatusText>: <text>` (400 or 505).
    Status(u16, &'static str),
    /// unsupportedTEError: 501 and "Unsupported transfer encoding".
    UnsupportedTransferEncoding,
    /// errTooLarge: 431, then closeWriteAndWait.
    TooLarge,
}

impl Refusal {
    /// The bytes conn.serve writes with fmt.Fprintf on the raw connection.
    pub fn answer(&self) -> Vec<u8> {
        let text = match self {
            Refusal::BadRequest => {
                format!("HTTP/1.1 400 Bad Request{ERROR_HEADERS}400 Bad Request")
            }
            Refusal::Status(code, text) => {
                let status = match code {
                    505 => "HTTP Version Not Supported",
                    _ => "Bad Request",
                };
                format!("HTTP/1.1 {code} {status}: {text}{ERROR_HEADERS}{code} {status}: {text}")
            }
            Refusal::UnsupportedTransferEncoding => {
                format!("HTTP/1.1 501 Not Implemented{ERROR_HEADERS}Unsupported transfer encoding")
            }
            Refusal::TooLarge => format!(
                "HTTP/1.1 431 Request Header Fields Too Large{ERROR_HEADERS}431 Request Header Fields Too Large"
            ),
        };
        text.into_bytes()
    }

    /// closeWriteAndWait after the answer (only the 431 case); the others
    /// return from conn.serve and close at once.
    pub fn lingers(&self) -> bool {
        matches!(self, Refusal::TooLarge)
    }
}

/// A head Go reads.
#[derive(Debug, PartialEq, Eq)]
pub struct Accepted {
    /// The bytes of the input the head took (leading CR/LF skipped after a
    /// POST included).
    pub consumed: usize,
    /// What hyper gets in their place: None for the head as it came.
    pub rewritten: Option<Vec<u8>>,
    pub method: String,
    /// r.URL.Path is "" although the target is not empty: an absolute-form
    /// target with no path (`GET http://host HTTP/1.1`). The http crate
    /// reads such a target as "/".
    pub empty_path: bool,
    /// The request body's length as readTransfer frames it: None for a
    /// chunked one (its end is only known once it is read).
    pub body: Option<u64>,
    /// Header lines left out of a head too large for hyper (its read buffer,
    /// or its number of lines),
    /// in their order: `linger::Turn::begin` puts them on the request.
    pub aside: Vec<(HeaderName, HeaderValue)>,
}

/// One header line as readMIMEHeader keeps it.
struct Field<'a> {
    /// The key as written.
    raw: &'a [u8],
    /// CanonicalMIMEHeaderKey's form, or the key unchanged when it has a
    /// space (net/textproto accepts it there and readRequest refuses it).
    key: String,
    value: Vec<u8>,
    folded: bool,
}

/// Judges the bytes read for the next request so far. `after_post`: the
/// previous request on the connection was a POST (leading CR/LF are then
/// skipped, RFC 7230 section 3). `eof`: the client has sent everything it
/// will send. The caller never calls this with no bytes at all (io.EOF
/// there is a silent close).
pub fn judge(buf: &[u8], after_post: bool, eof: bool) -> Verdict {
    let more = |len: usize| {
        if len >= READ_LIMIT {
            // connReader stops at the limit: whatever readRequest then
            // fails on, hitReadLimit turns it into errTooLarge.
            Verdict::Refuse(Refusal::TooLarge)
        } else if eof {
            // io.ErrUnexpectedEOF (or a request line cut short).
            Verdict::Refuse(Refusal::BadRequest)
        } else {
            Verdict::More
        }
    };
    let mut start = 0;
    if after_post {
        // c.bufr.Peek(4), then Discard(numLeadingCRorLF(peek)).
        if buf.len() < 4 && !eof {
            return Verdict::More;
        }
        start = buf
            .iter()
            .take(4)
            .take_while(|b| **b == b'\r' || **b == b'\n')
            .count();
    }
    // The request line.
    let Some((line, mut at)) = read_line(buf, start) else {
        return more(buf.len());
    };
    let Some((method, target, proto)) = request_line(line) else {
        return Verdict::Refuse(Refusal::BadRequest);
    };
    if !is_token(method) {
        return Verdict::Refuse(Refusal::BadRequest);
    }
    let Some((major, minor)) = parse_http_version(proto) else {
        return Verdict::Refuse(Refusal::BadRequest);
    };
    let connect = method == b"CONNECT";
    let Some(target_path) = parse_request_uri(target, connect) else {
        return Verdict::Refuse(Refusal::BadRequest);
    };

    // readMIMEHeader.
    let mut fields: Vec<Field> = Vec::new();
    let mut values: i64 = MAX_HEADER_VALUES;
    let Some(&first) = buf.get(at) else {
        return more(buf.len());
    };
    if first == b' ' || first == b'\t' {
        // "malformed MIME header initial line", read with a limit of 80.
        let Some((line, _)) = read_line(buf, at) else {
            return more(buf.len());
        };
        return Verdict::Refuse(if line.len() > 80 {
            Refusal::TooLarge
        } else {
            Refusal::BadRequest
        });
    }
    let head_end;
    loop {
        let Some((line, next)) = read_line(buf, at) else {
            return more(buf.len());
        };
        if line.is_empty() {
            head_end = next;
            break;
        }
        // mustHaveFieldNameColon, on the first line.
        if !line.contains(&b':') {
            return Verdict::Refuse(Refusal::BadRequest);
        }
        let mut kv = trim(line).to_vec();
        at = next;
        let mut folded = false;
        // Continuation lines: leading spaces and tabs skipped, one space
        // in their place.
        loop {
            let Some(&c) = buf.get(at) else {
                return more(buf.len());
            };
            if c != b' ' && c != b'\t' {
                break;
            }
            let mut skip = at;
            while buf.get(skip).is_some_and(|b| *b == b' ' || *b == b'\t') {
                skip += 1;
            }
            if skip == buf.len() {
                return more(buf.len());
            }
            let Some((cont, after)) = read_line(buf, skip) else {
                return more(buf.len());
            };
            kv.push(b' ');
            kv.extend_from_slice(trim(cont));
            folded = true;
            at = after;
        }
        let colon = kv.iter().position(|b| *b == b':').unwrap_or(kv.len());
        let (k, v) = (&kv[..colon], &kv[(colon + 1).min(kv.len())..]);
        let Some(key) = canonical_key(k) else {
            return Verdict::Refuse(Refusal::BadRequest);
        };
        if !v.iter().all(|c| valid_header_value_byte(*c)) {
            return Verdict::Refuse(Refusal::BadRequest);
        }
        values -= 1;
        if values < 0 {
            return Verdict::Refuse(Refusal::TooLarge);
        }
        let value = trim_left(v).to_vec();
        let raw_len = line.iter().position(|b| *b == b':').unwrap_or(0);
        fields.push(Field {
            raw: &line[..raw_len],
            key,
            value,
            folded,
        });
    }
    if head_end > READ_LIMIT {
        return Verdict::Refuse(Refusal::TooLarge);
    }
    let all = |name: &'static str| fields.iter().filter(move |f| f.key == name);
    if all("Host").count() > 1 {
        // "too many Host headers"
        return Verdict::Refuse(Refusal::BadRequest);
    }
    // readTransfer: parseTransferEncoding, fixLength, fixTrailer.
    let at_least_11 = major > 1 || (major == 1 && minor >= 1);
    let te: Vec<&Field> = all("Transfer-Encoding").collect();
    let mut chunked = false;
    if !te.is_empty() && at_least_11 {
        if te.len() != 1 || !te[0].value.eq_ignore_ascii_case(b"chunked") {
            return Verdict::Refuse(Refusal::UnsupportedTransferEncoding);
        }
        chunked = true;
    }
    let lengths: Vec<&[u8]> = all("Content-Length").map(|f| trim(&f.value)).collect();
    if let Some(first) = lengths.first() {
        if lengths.iter().any(|l| l != first) {
            return Verdict::Refuse(Refusal::BadRequest);
        }
        if !parse_content_length(first) {
            return Verdict::Refuse(Refusal::BadRequest);
        }
    }
    let trailers: Vec<&Field> = all("Trailer").collect();
    if chunked && !trailers.is_empty() {
        let mut budget = MAX_HEADER_VALUES;
        for t in &trailers {
            budget -= t.value.iter().filter(|b| **b == b',').count() as i64 + 1;
            if budget < 0 {
                return Verdict::Refuse(Refusal::TooLarge);
            }
        }
        for t in &trailers {
            for name in t.value.split(|b| *b == b',') {
                let name = trim(name);
                if name.is_empty() {
                    continue;
                }
                let key = canonical_key(name).unwrap_or_default();
                if matches!(
                    key.as_str(),
                    "Transfer-Encoding" | "Trailer" | "Content-Length"
                ) {
                    return Verdict::Refuse(Refusal::BadRequest);
                }
            }
        }
    }
    // What readTransfer leaves of the header map (isH2Upgrade counts it).
    let mut keys: Vec<&str> = fields.iter().map(|f| f.key.as_str()).collect();
    keys.sort_unstable();
    keys.dedup();
    let left = keys
        .iter()
        .filter(|k| match **k {
            "Transfer-Encoding" => false,
            "Content-Length" | "Trailer" => !chunked,
            _ => true,
        })
        .count();
    let h2_upgrade = method == b"PRI" && left == 0 && target == b"*" && proto == b"HTTP/2.0";
    // http1ServerSupportsRequest.
    if !(major == 1 || (major == 2 && minor == 0 && method == b"PRI" && target == b"*")) {
        return Verdict::Refuse(Refusal::Status(505, "unsupported protocol version"));
    }
    let hosts: Vec<&Field> = all("Host").collect();
    if at_least_11 && hosts.is_empty() && !h2_upgrade && !connect {
        return Verdict::Refuse(Refusal::Status(400, "missing required Host header"));
    }
    if hosts.len() == 1 && !hosts[0].value.iter().all(|b| valid_host_byte(*b)) {
        return Verdict::Refuse(Refusal::Status(400, "malformed Host header"));
    }
    if fields.iter().any(|f| !is_token(f.key.as_bytes())) {
        return Verdict::Refuse(Refusal::Status(400, "invalid header name"));
    }

    // Accepted. What hyper would read differently is rewritten.
    let drop_te = !te.is_empty() && !at_least_11;
    let drop_length = chunked && !lengths.is_empty();
    let version_11 = (major == 1 && minor > 1) || h2_upgrade;
    let folded = fields.iter().any(|f| f.folded);
    let large = head_end - start > HYPER_HEAD || fields.len() > HYPER_HEADERS;
    let mut aside = Vec::new();
    let rewritten = (drop_te || drop_length || version_11 || folded || large).then(|| {
        let mut out = Vec::with_capacity(head_end - start);
        out.extend_from_slice(method);
        out.push(b' ');
        out.extend_from_slice(target);
        out.push(b' ');
        out.extend_from_slice(if version_11 { b"HTTP/1.1" } else { proto });
        out.extend_from_slice(b"\r\n");
        for f in &fields {
            if (drop_te && f.key == "Transfer-Encoding")
                || (drop_length && f.key == "Content-Length")
            {
                continue;
            }
            if large && !FRAMING.contains(&f.key.as_str()) {
                // Header.Get's values have both ends trimmed, as hyper's do.
                if let (Ok(name), Ok(value)) = (
                    HeaderName::from_bytes(f.raw),
                    HeaderValue::from_bytes(trim(&f.value)),
                ) {
                    aside.push((name, value));
                    continue;
                }
            }
            out.extend_from_slice(f.raw);
            out.extend_from_slice(b": ");
            out.extend_from_slice(&f.value);
            out.extend_from_slice(b"\r\n");
        }
        out.extend_from_slice(b"\r\n");
        out
    });
    Verdict::Accept(Accepted {
        consumed: head_end,
        rewritten: rewritten.or_else(|| (start > 0).then(|| buf[start..head_end].to_vec())),
        method: String::from_utf8_lossy(method).into_owned(),
        empty_path: !connect && target_path.is_empty(),
        body: if chunked {
            None
        } else {
            Some(
                lengths
                    .first()
                    .and_then(|l| std::str::from_utf8(l).ok())
                    .and_then(|l| l.parse().ok())
                    .unwrap_or(0),
            )
        },
        aside,
    })
}

/// bufio.Reader.ReadLine from `from`: the line without its `\n` and one
/// `\r` before it, and where the next line starts. None until the `\n` is
/// there.
fn read_line(buf: &[u8], from: usize) -> Option<(&[u8], usize)> {
    let rest = buf.get(from..)?;
    let nl = rest.iter().position(|b| *b == b'\n')?;
    let mut line = &rest[..nl];
    if line.last() == Some(&b'\r') {
        line = &line[..line.len() - 1];
    }
    Some((line, from + nl + 1))
}

/// parseRequestLine: two cuts at a space.
fn request_line(line: &[u8]) -> Option<(&[u8], &[u8], &[u8])> {
    let sp = line.iter().position(|b| *b == b' ')?;
    let (method, rest) = (&line[..sp], &line[sp + 1..]);
    let sp = rest.iter().position(|b| *b == b' ')?;
    Some((method, &rest[..sp], &rest[sp + 1..]))
}

/// ParseHTTPVersion.
fn parse_http_version(v: &[u8]) -> Option<(u8, u8)> {
    match v {
        b"HTTP/1.1" => return Some((1, 1)),
        b"HTTP/1.0" => return Some((1, 0)),
        _ => {}
    }
    if v.len() != 8 || !v.starts_with(b"HTTP/") || v[6] != b'.' {
        return None;
    }
    let (major, minor) = (v[5], v[7]);
    (major.is_ascii_digit() && minor.is_ascii_digit()).then_some((major - b'0', minor - b'0'))
}

/// The token bytes of RFC 7230 (httpguts isTokenTable, textproto
/// validHeaderFieldByte).
fn is_token_byte(c: u8) -> bool {
    c.is_ascii_alphanumeric()
        || matches!(
            c,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
        )
}

fn is_token(s: &[u8]) -> bool {
    !s.is_empty() && s.iter().all(|c| is_token_byte(*c))
}

/// textproto validHeaderValueByte: VCHAR, SP, HTAB and obs-text.
fn valid_header_value_byte(c: u8) -> bool {
    c >= 0x80 || c == b'\t' || (0x20..0x7f).contains(&c)
}

/// httpguts validHostByte.
fn valid_host_byte(c: u8) -> bool {
    c.is_ascii_alphanumeric()
        || matches!(
            c,
            b'!' | b'$'
                | b'%'
                | b'&'
                | b'('
                | b')'
                | b'*'
                | b'+'
                | b','
                | b'-'
                | b'.'
                | b':'
                | b';'
                | b'='
                | b'['
                | b'\''
                | b']'
                | b'_'
                | b'~'
        )
}

/// textproto's trim: ASCII space, tab, CR and LF off both ends.
fn trim(s: &[u8]) -> &[u8] {
    let ws = |b: &u8| matches!(*b, b' ' | b'\t' | b'\r' | b'\n');
    let start = s.iter().position(|b| !ws(b)).unwrap_or(s.len());
    let end = s.iter().rposition(|b| !ws(b)).map_or(start, |e| e + 1);
    &s[start..end.max(start)]
}

fn trim_left(s: &[u8]) -> &[u8] {
    let start = s
        .iter()
        .position(|b| *b != b' ' && *b != b'\t')
        .unwrap_or(s.len());
    &s[start..]
}

/// canonicalMIMEHeaderKey: None for an empty key or one with a byte that is
/// neither a token byte nor a space; a key with a space is kept as it is.
fn canonical_key(k: &[u8]) -> Option<String> {
    if k.is_empty() {
        return None;
    }
    let mut space = false;
    for c in k {
        if is_token_byte(*c) {
            continue;
        }
        if *c == b' ' {
            space = true;
            continue;
        }
        return None;
    }
    let text = String::from_utf8_lossy(k).into_owned();
    if space {
        return Some(text);
    }
    let mut upper = true;
    Some(
        text.bytes()
            .map(|c| {
                let out = if upper {
                    c.to_ascii_uppercase()
                } else {
                    c.to_ascii_lowercase()
                };
                upper = c == b'-';
                out as char
            })
            .collect(),
    )
}

/// parseContentLength on the trimmed value: strconv.ParseUint(cl, 10, 63).
fn parse_content_length(cl: &[u8]) -> bool {
    !cl.is_empty()
        && cl.iter().all(u8::is_ascii_digit)
        && std::str::from_utf8(cl)
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .is_some_and(|n| n < (1 << 63))
}

/// url.ParseRequestURI (with readRequest's "http://" in front of a CONNECT
/// authority): r.URL.Path's escaped form when the target is accepted
/// (empty for an absolute-form target without a path, or an opaque one),
/// None when it is refused.
fn parse_request_uri(target: &[u8], connect: bool) -> Option<Vec<u8>> {
    let owned;
    let raw: &[u8] = if connect && !target.starts_with(b"/") {
        owned = [b"http://".as_slice(), target].concat();
        &owned
    } else {
        target
    };
    // stringContainsCTLByte.
    if raw.iter().any(|b| *b < b' ' || *b == 0x7f) {
        return None;
    }
    if raw.is_empty() {
        return None;
    }
    if raw == b"*" {
        return Some(b"*".to_vec());
    }
    // getScheme.
    let mut scheme: &[u8] = b"";
    let mut rest: &[u8] = raw;
    for (i, c) in raw.iter().enumerate() {
        match c {
            b'a'..=b'z' | b'A'..=b'Z' => {}
            b'0'..=b'9' | b'+' | b'-' | b'.' if i > 0 => {}
            b':' if i == 0 => return None,
            b':' => {
                scheme = &raw[..i];
                rest = &raw[i + 1..];
                break;
            }
            _ => break,
        }
    }
    // The query.
    if rest.ends_with(b"?") && rest.iter().filter(|b| **b == b'?').count() == 1 {
        rest = &rest[..rest.len() - 1];
    } else if let Some(q) = rest.iter().position(|b| *b == b'?') {
        rest = &rest[..q];
    }
    if !rest.starts_with(b"/") {
        if !scheme.is_empty() {
            // Opaque: r.URL.Path stays empty.
            return Some(Vec::new());
        }
        return None;
    }
    if !scheme.is_empty() && rest.starts_with(b"//") {
        let authority_and_path = &rest[2..];
        let slash = authority_and_path
            .iter()
            .position(|b| *b == b'/')
            .unwrap_or(authority_and_path.len());
        let authority = &authority_and_path[..slash];
        rest = &authority_and_path[slash..];
        let lower = scheme.to_ascii_lowercase();
        if !parse_authority(&lower, authority) {
            return None;
        }
    }
    // setPath: unescape in path mode.
    unescape(rest, Mode::Path)?;
    Some(rest.to_vec())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Path,
    Host,
    Zone,
    UserPassword,
}

/// url.unescape's checks (the unescaped text itself is not needed): a `%`
/// needs two hex digits; in a host only non-ASCII may be escaped (and
/// `%25`); a host's and a zone's bytes must be ones a host may hold.
fn unescape(s: &[u8], mode: Mode) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        match s[i] {
            b'%' => {
                if i + 2 >= s.len()
                    || !s[i + 1].is_ascii_hexdigit()
                    || !s[i + 2].is_ascii_hexdigit()
                {
                    return None;
                }
                let hi = hex(s[i + 1]);
                let v = (hi << 4) | hex(s[i + 2]);
                let pct25 = &s[i..i + 3] == b"%25";
                if mode == Mode::Host && hi < 8 && !pct25 {
                    return None;
                }
                if mode == Mode::Zone && !pct25 && v != b' ' && host_should_escape(v) {
                    return None;
                }
                out.push(v);
                i += 3;
            }
            c => {
                if matches!(mode, Mode::Host | Mode::Zone) && c < 0x80 && host_should_escape(c) {
                    return None;
                }
                out.push(c);
                i += 1;
            }
        }
    }
    Some(out)
}

fn hex(c: u8) -> u8 {
    match c {
        b'0'..=b'9' => c - b'0',
        b'a'..=b'f' => c - b'a' + 10,
        _ => c - b'A' + 10,
    }
}

/// shouldEscape(c, encodeHost) for ASCII.
fn host_should_escape(c: u8) -> bool {
    !(c.is_ascii_alphanumeric()
        || matches!(
            c,
            b'!' | b'$'
                | b'&'
                | b'\''
                | b'('
                | b')'
                | b'*'
                | b'+'
                | b','
                | b';'
                | b'='
                | b':'
                | b'['
                | b']'
                | b'<'
                | b'>'
                | b'"'
                | b'-'
                | b'_'
                | b'.'
                | b'~'
        ))
}

/// parseAuthority: userinfo (validUserinfo and its escapes) and parseHost.
fn parse_authority(scheme: &[u8], authority: &[u8]) -> bool {
    let at = authority.iter().rposition(|b| *b == b'@');
    let host = at.map_or(authority, |i| &authority[i + 1..]);
    if !parse_host(scheme, host) {
        return false;
    }
    let Some(i) = at else {
        return true;
    };
    let userinfo = &authority[..i];
    let valid = std::str::from_utf8(userinfo).is_ok_and(|s| {
        s.chars().all(|r| {
            r.is_ascii_alphanumeric()
                || matches!(
                    r,
                    '-' | '.'
                        | '_'
                        | ':'
                        | '~'
                        | '!'
                        | '$'
                        | '&'
                        | '\''
                        | '('
                        | ')'
                        | '*'
                        | '+'
                        | ','
                        | ';'
                        | '='
                        | '%'
                        | '@'
                )
        })
    });
    if !valid {
        return false;
    }
    userinfo
        .split(|b| *b == b':')
        .take(2)
        .all(|part| unescape(part, Mode::UserPassword).is_some())
        && (userinfo.contains(&b':') || unescape(userinfo, Mode::UserPassword).is_some())
}

/// validOptionalPort.
fn valid_optional_port(port: &[u8]) -> bool {
    port.is_empty() || (port[0] == b':' && port[1..].iter().all(u8::is_ascii_digit))
}

/// parseHost (urlstrictcolons on: for http and https the first colon starts
/// the port).
fn parse_host(scheme: &[u8], host: &[u8]) -> bool {
    match host.iter().rposition(|b| *b == b'[') {
        Some(i) if i > 0 => return false,
        Some(_) => {
            let Some(close) = host.iter().rposition(|b| *b == b']') else {
                return false;
            };
            let colon_port = &host[close + 1..];
            if !valid_optional_port(colon_port) || unescape(colon_port, Mode::Host).is_none() {
                return false;
            }
            let Some(name) = host.get(1..close) else {
                return false;
            };
            let zone = name.windows(3).position(|w| w == b"%25");
            let unescaped = match zone {
                Some(z) => {
                    let (Some(h), Some(zp)) = (
                        unescape(&name[..z], Mode::Host),
                        unescape(&name[z..], Mode::Zone),
                    ) else {
                        return false;
                    };
                    [h, zp].concat()
                }
                None => match unescape(name, Mode::Host) {
                    Some(h) => h,
                    None => return false,
                },
            };
            // netip.ParseAddr, IPv6 only (a zone after '%').
            let text = String::from_utf8_lossy(&unescaped).into_owned();
            let (addr, zone) = match text.split_once('%') {
                Some((a, z)) => (a.to_string(), Some(z.to_string())),
                None => (text, None),
            };
            if zone.as_deref() == Some("") {
                return false;
            }
            return addr.parse::<std::net::Ipv6Addr>().is_ok();
        }
        None => {}
    }
    if let Some(first) = host.iter().position(|b| *b == b':') {
        let last = host.iter().rposition(|b| *b == b':').unwrap_or(first);
        let i = if scheme == b"http" || scheme == b"https" {
            first
        } else {
            last
        };
        if !valid_optional_port(&host[i..]) {
            return false;
        }
    }
    unescape(host, Mode::Host).is_some()
}

/// net/http hasToken: `token` in `v` case-insensitively, bounded by the
/// ends of `v` or by space, comma or tab.
pub fn has_token(v: &[u8], token: &[u8]) -> bool {
    if token.is_empty() || token.len() > v.len() {
        return false;
    }
    let boundary = |b: u8| matches!(b, b' ' | b',' | b'\t');
    (0..=v.len() - token.len()).any(|sp| {
        let end = sp + token.len();
        (sp == 0 || boundary(v[sp - 1]))
            && (end == v.len() || boundary(v[end]))
            && v[sp..end].eq_ignore_ascii_case(token)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn verdict(raw: &str) -> Verdict {
        judge(raw.as_bytes(), false, false)
    }

    fn refused(raw: &str) -> Refusal {
        match verdict(raw) {
            Verdict::Refuse(r) => r,
            other => panic!("{raw:?}: {other:?}"),
        }
    }

    fn accepted(raw: &str) -> Accepted {
        match verdict(raw) {
            Verdict::Accept(a) => a,
            other => panic!("{raw:?}: {other:?}"),
        }
    }

    const H: &str = "Host: 127.0.0.1:9824\r\n";

    /// The vectors are what the Go server answered on the wire
    /// (contract/parity/http-wire.mjs against hichat-go.exe, Go 1.27.5).
    #[test]
    fn request_lines_go_refuses() {
        for line in [
            "G(T /api/nope HTTP/1.1",
            "GE/T /api/nope HTTP/1.1",
            "GET /api/nope",
            "GET",
            "GET  /api/nope HTTP/1.1",
            "GET /api/nope HTTP/1.1 ",
            "GET /api/nope HTTP/1.10",
            "GET /api/nope http/1.1",
            "GET nope HTTP/1.1",
            "GET /api/no\x00pe HTTP/1.1",
            "GET /api/no\tpe HTTP/1.1",
            "GET /api/%zz HTTP/1.1",
            "OPTIONS *?x=1 HTTP/1.1",
            "",
        ] {
            let raw = format!("{line}\r\n{H}\r\n");
            assert_eq!(refused(&raw), Refusal::BadRequest, "{line:?}");
        }
        for version in ["HTTP/2.0", "HTTP/0.9", "HTTP/3.0"] {
            let raw = format!("GET /api/nope {version}\r\n{H}\r\n");
            assert_eq!(
                refused(&raw),
                Refusal::Status(505, "unsupported protocol version")
            );
        }
    }

    #[test]
    fn request_lines_go_reads() {
        for (line, empty_path) in [
            ("GET /api/nope HTTP/1.1", false),
            ("get /api/nope HTTP/1.1", false),
            ("GET /api/nope#frag HTTP/1.1", false),
            ("GET /api/nope?x=%zz HTTP/1.1", false),
            ("GET /api/\"nope\"{x} HTTP/1.1", false),
            ("GET http://127.0.0.1:1 HTTP/1.1", true),
            ("GET http://127.0.0.1:1?x=1 HTTP/1.1", true),
            ("GET http://127.0.0.1:1/api/nope HTTP/1.1", false),
            ("CONNECT 127.0.0.1:1 HTTP/1.1", false),
            ("GET * HTTP/1.1", false),
        ] {
            let a = accepted(&format!("{line}\r\n{H}\r\n"));
            assert_eq!(a.empty_path, empty_path, "{line}");
            assert_eq!(a.rewritten, None, "{line}");
        }
        // HTTP/1.2 is HTTP/1.1 to Go (ProtoAtLeast(1, 1)); hyper refuses it.
        let a = accepted(&format!("GET /api/nope HTTP/1.2\r\n{H}\r\n"));
        assert_eq!(
            a.rewritten.as_deref(),
            Some(format!("GET /api/nope HTTP/1.1\r\n{H}\r\n").as_bytes())
        );
        // A long target is no reason to refuse.
        accepted(&format!("GET /{} HTTP/1.1\r\n{H}\r\n", "a".repeat(70000)));
    }

    #[test]
    fn headers() {
        assert_eq!(
            refused("GET /api/nope HTTP/1.1\r\n\r\n"),
            Refusal::Status(400, "missing required Host header")
        );
        accepted("GET /api/nope HTTP/1.0\r\n\r\n");
        accepted("CONNECT /api/nope HTTP/1.1\r\n\r\n");
        accepted("GET /api/nope HTTP/1.1\r\nHost:\r\n\r\n");
        assert_eq!(
            refused(&format!("GET /api/nope HTTP/1.1\r\n{H}{H}\r\n")),
            Refusal::BadRequest
        );
        for host in ["a b", "a/b"] {
            assert_eq!(
                refused(&format!("GET /api/nope HTTP/1.1\r\nHost: {host}\r\n\r\n")),
                Refusal::Status(400, "malformed Host header")
            );
        }
        for line in ["Bad Name: x", "X-A : x"] {
            assert_eq!(
                refused(&format!("GET /api/nope HTTP/1.1\r\n{H}{line}\r\n\r\n")),
                Refusal::Status(400, "invalid header name"),
                "{line}"
            );
        }
        // The Host check comes first: "Host :" is not Host.
        assert_eq!(
            refused("GET / HTTP/1.1\r\nHost : x\r\n\r\n"),
            Refusal::Status(400, "missing required Host header")
        );
        for line in ["NoColon", ": x", "X(a): x", "X-A: a\x01b", "X-A: a\x7fb"] {
            assert_eq!(
                refused(&format!("GET /api/nope HTTP/1.1\r\n{H}{line}\r\n\r\n")),
                Refusal::BadRequest,
                "{line:?}"
            );
        }
        accepted(&format!(
            "GET /api/nope HTTP/1.1\r\n{H}X-A: a\u{e9}b\r\n\r\n"
        ));
        assert_eq!(
            refused(&format!("GET /api/nope HTTP/1.1\r\n x: y\r\n{H}\r\n")),
            Refusal::BadRequest
        );
        // A folded line is one value.
        let a = accepted(&format!(
            "GET /api/nope HTTP/1.1\r\n{H}X-A: a\r\n b\r\n\r\n"
        ));
        assert_eq!(
            a.rewritten.as_deref(),
            Some(format!("GET /api/nope HTTP/1.1\r\n{H}X-A: a b\r\n\r\n").as_bytes())
        );
        // 150 headers are fine; 501 values are too many.
        let many = |n: usize| (0..n).map(|i| format!("X-H{i}: v\r\n")).collect::<String>();
        accepted(&format!("GET / HTTP/1.1\r\n{H}{}\r\n", many(149)));
        accepted(&format!("GET / HTTP/1.1\r\n{H}{}\r\n", many(499)));
        assert_eq!(
            refused(&format!("GET / HTTP/1.1\r\n{H}{}\r\n", many(500))),
            Refusal::TooLarge
        );
    }

    #[test]
    fn framing() {
        let post = |extra: &str| format!("POST /api/nope HTTP/1.1\r\n{H}{extra}\r\n");
        for ok in [
            "Content-Length: 5\r\n",
            "Content-Length: 5\r\nContent-Length: 5\r\n",
            "Content-Length:  5 \r\n",
            "Transfer-Encoding: chunked\r\n",
            "Transfer-Encoding: Chunked\r\n",
        ] {
            assert_eq!(accepted(&post(ok)).rewritten, None, "{ok:?}");
        }
        for bad in [
            "Content-Length: 5\r\nContent-Length: 6\r\n",
            "Content-Length: 5, 5\r\n",
            "Content-Length: abc\r\n",
            "Content-Length: -1\r\n",
            "Content-Length: +5\r\n",
            "Content-Length: \r\n",
            "Transfer-Encoding: chunked\r\nTrailer: Content-Length\r\n",
        ] {
            assert_eq!(refused(&post(bad)), Refusal::BadRequest, "{bad:?}");
        }
        for te in [
            "Transfer-Encoding: gzip\r\n",
            "Transfer-Encoding: gzip, chunked\r\n",
            "Transfer-Encoding: identity\r\n",
            "Transfer-Encoding: chunked\r\nTransfer-Encoding: chunked\r\n",
        ] {
            assert_eq!(
                refused(&post(te)),
                Refusal::UnsupportedTransferEncoding,
                "{te:?}"
            );
        }
        // Chunked wins over a Content-Length, which readTransfer deletes.
        let a = accepted(&post("Transfer-Encoding: chunked\r\nContent-Length: 5\r\n"));
        assert_eq!(
            a.rewritten.as_deref(),
            Some(post("Transfer-Encoding: chunked\r\n").as_bytes())
        );
        // HTTP/1.0 ignores Transfer-Encoding.
        let a = accepted(&format!(
            "POST /api/nope HTTP/1.0\r\n{H}Transfer-Encoding: chunked\r\n\r\n"
        ));
        assert_eq!(
            a.rewritten.as_deref(),
            Some(format!("POST /api/nope HTTP/1.0\r\n{H}\r\n").as_bytes())
        );
    }

    #[test]
    fn partial_heads_and_limits() {
        assert_eq!(
            verdict("GET /api/nope HTTP/1.1\r\nHost: x\r\n"),
            Verdict::More
        );
        assert_eq!(verdict("GET /api/no"), Verdict::More);
        assert_eq!(
            judge(b"GET /api/nope HTTP/1.1\r\nHost: x\r\n", false, true),
            Verdict::Refuse(Refusal::BadRequest)
        );
        assert_eq!(
            judge(b"GET /api/no", false, true),
            Verdict::Refuse(Refusal::BadRequest)
        );
        // A bad request line is refused before the headers arrive.
        assert_eq!(
            verdict("G(T / HTTP/1.1\r\n"),
            Verdict::Refuse(Refusal::BadRequest)
        );
        // Leading CR/LF: a malformed request unless the last one was a POST.
        let raw = format!("\r\nGET /api/nope HTTP/1.1\r\n{H}\r\n");
        assert_eq!(refused(&raw), Refusal::BadRequest);
        match judge(raw.as_bytes(), true, false) {
            Verdict::Accept(a) => {
                assert_eq!(a.consumed, raw.len());
                assert_eq!(a.rewritten.as_deref(), Some(&raw.as_bytes()[2..]));
            }
            other => panic!("{other:?}"),
        }
        // The read limit: 1 MiB + 4096 bytes of head.
        let big = |n: usize| format!("GET / HTTP/1.1\r\n{H}X-Big: {}\r\n\r\n", "b".repeat(n));
        accepted(&big(1_000_000));
        assert_eq!(refused(&big(1_100_000)), Refusal::TooLarge);
        assert_eq!(
            judge(&big(1_100_000).as_bytes()[..READ_LIMIT], false, false),
            Verdict::Refuse(Refusal::TooLarge)
        );
        // The PRI upgrade request is read as an HTTP/1.1 request for "*".
        let a = accepted("PRI * HTTP/2.0\r\n\r\n");
        assert_eq!(
            a.rewritten.as_deref(),
            Some(b"PRI * HTTP/1.1\r\n\r\n".as_slice())
        );
    }

    #[test]
    fn answers_are_go_bytes() {
        assert_eq!(
            Refusal::BadRequest.answer(),
            b"HTTP/1.1 400 Bad Request\r\nContent-Type: text/plain; charset=utf-8\r\nConnection: close\r\n\r\n400 Bad Request"
        );
        assert_eq!(
            Refusal::Status(400, "missing required Host header").answer(),
            b"HTTP/1.1 400 Bad Request: missing required Host header\r\nContent-Type: text/plain; charset=utf-8\r\nConnection: close\r\n\r\n400 Bad Request: missing required Host header"
        );
        assert_eq!(
            Refusal::Status(505, "unsupported protocol version").answer(),
            b"HTTP/1.1 505 HTTP Version Not Supported: unsupported protocol version\r\nContent-Type: text/plain; charset=utf-8\r\nConnection: close\r\n\r\n505 HTTP Version Not Supported: unsupported protocol version"
        );
        assert_eq!(
            Refusal::UnsupportedTransferEncoding.answer(),
            b"HTTP/1.1 501 Not Implemented\r\nContent-Type: text/plain; charset=utf-8\r\nConnection: close\r\n\r\nUnsupported transfer encoding"
        );
        assert!(Refusal::TooLarge.lingers() && !Refusal::BadRequest.lingers());
    }

    /// Go reads a head up to 1 MiB + 4096; the part hyper's buffer has no
    /// room for goes around it.
    #[test]
    fn a_large_head_goes_around_hyper() {
        let big = "b".repeat(500_000);
        let a = accepted(&format!(
            "POST /a HTTP/1.1\r\nHost: x\r\nX-Big: {big}\r\nContent-Length: 2\r\nx-one: 1\r\nX-One: 2\r\n\r\n"
        ));
        assert_eq!(
            a.rewritten.as_deref(),
            Some(&b"POST /a HTTP/1.1\r\nHost: x\r\nContent-Length: 2\r\n\r\n"[..])
        );
        let aside: Vec<(&str, usize)> =
            a.aside.iter().map(|(n, v)| (n.as_str(), v.len())).collect();
        assert_eq!(aside, [("x-big", 500_000), ("x-one", 1), ("x-one", 1)]);
        assert_eq!(a.aside[2].1, "2");
        // More lines than hyper takes: 100 with Host stay, 101 do not.
        let lines = |n: usize| {
            let lines: String = (0..n).map(|i| format!("X-H{i}: v\r\n")).collect();
            accepted(&format!("GET /a HTTP/1.1\r\nHost: x\r\n{lines}\r\n"))
        };
        assert!(lines(99).rewritten.is_none());
        let a = lines(100);
        assert_eq!(a.aside.len(), 100);
        assert_eq!(
            a.rewritten.as_deref(),
            Some(&b"GET /a HTTP/1.1\r\nHost: x\r\n\r\n"[..])
        );
        let a = accepted("GET /a HTTP/1.1\r\nHost: x\r\nX-One: 1\r\n\r\n");
        assert!(a.rewritten.is_none() && a.aside.is_empty());
    }

    #[test]
    fn has_token_is_net_https() {
        assert!(has_token(b"100-continue", b"100-continue"));
        assert!(has_token(b"100-Continue", b"100-continue"));
        assert!(has_token(b"foo, 100-continue", b"100-continue"));
        assert!(has_token(b"100-continue\tx", b"100-continue"));
        assert!(!has_token(b"x100-continue", b"100-continue"));
        assert!(!has_token(b"100-continued", b"100-continue"));
        assert!(!has_token(b"something", b"100-continue"));
    }

    #[test]
    fn absolute_targets() {
        for bad in [
            "http://a b/",
            "http://[::1/",
            "http://x[::1]/",
            "http://[127.0.0.1]/",
            "http://h:8a/",
            "http://h:1:2/",
            "http://%41/",
            "http://h^/",
            ":foo",
            "http://u\"@h/",
        ] {
            assert_eq!(parse_request_uri(bad.as_bytes(), false), None, "{bad}");
        }
        for (ok, path) in [
            ("http://[::1]:80/x", "/x"),
            ("http://[fe80::1%25en0]/", "/"),
            ("http://u:p@h/x", "/x"),
            ("http://h", ""),
            ("mailto:x", ""),
            ("/a%20b", "/a%20b"),
            ("*", "*"),
        ] {
            assert_eq!(
                parse_request_uri(ok.as_bytes(), false).as_deref(),
                Some(path.as_bytes()),
                "{ok}"
            );
        }
        // A CONNECT authority is read behind "http://".
        assert!(parse_request_uri(b"example.invalid:443", true).is_some());
        assert!(parse_request_uri(b"example.invalid:x", true).is_none());
    }
}
