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
//!   next to `chunked` dropped (both as readTransfer deletes them), and a
//!   target the http crate refuses or reads otherwise written as the path
//!   and query Go sees (`Target::for_hyper`).
//! - [`Verdict::More`]: not a whole head yet.
//! - [`Verdict::Ended`]: the client closed before a next request began.

use axum::http::{HeaderName, HeaderValue};
use std::ops::Range;

/// conn.serve's errorHeaders.
const ERROR_HEADERS: &str =
    "\r\nContent-Type: text/plain; charset=utf-8\r\nConnection: close\r\n\r\n";

/// Server.initialReadLimitSize: DefaultMaxHeaderBytes (1 MiB) + 4096.
pub const READ_LIMIT: usize = (1 << 20) + 4096;

/// hyper refuses a head that does not fit its read buffer (8 KiB + 400 KiB,
/// which axum::serve gives no way to raise) with a 431 of its own, where Go
/// reads up to READ_LIMIT. Past this size, the header lines hyper has no use
/// for go around it (`Beside::aside`).
const HYPER_HEAD: usize = 256 << 10;

/// hyper's DEFAULT_MAX_HEADERS: more header lines than this get its 431,
/// where Go takes MAX_HEADER_VALUES. They go around it as well.
const HYPER_HEADERS: usize = 100;

/// The http crate's MAX_HEADER_NAME_LEN.
const HYPER_NAME: usize = 65535;

/// DefaultMaxHeaderValueCount.
const MAX_HEADER_VALUES: usize = 500;

/// What the server does with the bytes in hand.
#[derive(Debug, PartialEq, Eq)]
pub enum Verdict {
    More,
    /// Fewer than four bytes and then the end, after a request: conn.serve's
    /// Peek(4) fails and it returns without an answer.
    Ended,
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
    /// The request body's length as readTransfer frames it: None for a
    /// chunked one (its end is only known once it is read).
    pub body: Option<u64>,
    pub beside: Beside,
}

/// What Go has of a request that hyper cannot carry: it goes to
/// `linger::Turn::begin` beside the head.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Beside {
    /// r.URL.Path is "" although the target is not empty: an absolute-form
    /// target with no path (`GET http://host HTTP/1.1`). The http crate
    /// reads such a target as "/".
    pub empty_path: bool,
    /// r.URL.RawQuery, where hyper gets it escaped (`escaped_query`): what a
    /// redirect repeats.
    pub raw_query: Option<Vec<u8>>,
    /// Header lines left out of a head too large for hyper (its read buffer,
    /// or its number of lines), in their order.
    pub aside: Vec<(HeaderName, HeaderValue)>,
}

/// One header line as readMIMEHeader keeps it.
struct Field {
    /// The key as written.
    raw: Vec<u8>,
    /// CanonicalMIMEHeaderKey's form, or the key unchanged when it has a
    /// space (net/textproto accepts it there and readRequest refuses it).
    key: String,
    value: Vec<u8>,
}

/// The request line, checked.
struct RequestLine {
    method: Range<usize>,
    target: Range<usize>,
    proto: Range<usize>,
    major: u8,
    minor: u8,
    url: Target,
}

/// readRequest over bytes that arrive piece by piece. Each byte is looked at
/// once however the head is cut up: what was read so far (the request line,
/// the finished header lines, the line that may still be continued) stays
/// here between calls.
pub struct HeadReader {
    /// Not the connection's first request: conn.serve waits for four bytes
    /// first (`c.bufr.Peek(4)`).
    peek: bool,
    /// The previous request on the connection was a POST: leading CR/LF are
    /// skipped (RFC 7230 section 3).
    after_post: bool,
    start: Option<usize>,
    /// Where the next line starts.
    at: usize,
    /// No line end between `at` and here.
    scanned: usize,
    line: Option<RequestLine>,
    /// The header line in hand: the next one may continue it.
    open: Option<Vec<u8>>,
    fields: Vec<Field>,
    /// A header line was folded: hyper refuses those.
    folded: bool,
    /// Bytes searched for a line end.
    #[cfg(test)]
    looked_at: usize,
}

impl HeadReader {
    /// For a connection's first request.
    pub fn first() -> HeadReader {
        HeadReader {
            peek: false,
            after_post: false,
            start: None,
            at: 0,
            scanned: 0,
            line: None,
            open: None,
            fields: Vec::new(),
            folded: false,
            #[cfg(test)]
            looked_at: 0,
        }
    }

    /// For the request after one that was (or was not) a POST.
    pub fn next(after_post: bool) -> HeadReader {
        HeadReader {
            peek: true,
            after_post,
            ..HeadReader::first()
        }
    }

    /// bufio.Reader.ReadLine at `at`: the line without its `\n` and one `\r`
    /// before it, and where the next one starts. None until the `\n` is
    /// there.
    fn read_line(&mut self, buf: &[u8]) -> Option<(Range<usize>, usize)> {
        let from = self.scanned.max(self.at);
        let found = buf[from..].iter().position(|b| *b == b'\n');
        #[cfg(test)]
        {
            self.looked_at += found.map_or(buf.len() - from, |i| i + 1);
        }
        let Some(nl) = found else {
            self.scanned = buf.len();
            return None;
        };
        let nl = from + nl;
        let end = if nl > self.at && buf[nl - 1] == b'\r' {
            nl - 1
        } else {
            nl
        };
        Some((self.at..end, nl + 1))
    }

    /// Judges the bytes read for this request so far: `buf` is what the last
    /// call had with more behind it. `eof`: the client has sent everything
    /// it will send. The caller never calls this with no bytes at all
    /// (io.EOF there is a silent close).
    pub fn judge(&mut self, buf: &[u8], eof: bool) -> Verdict {
        match self.read(buf) {
            // connReader stops at the limit: whatever readRequest then
            // fails on, hitReadLimit turns it into errTooLarge.
            Verdict::More if buf.len() >= READ_LIMIT => Verdict::Refuse(Refusal::TooLarge),
            Verdict::More if eof && self.start.is_none() => Verdict::Ended,
            // io.ErrUnexpectedEOF, unless the line cut short says more.
            Verdict::More if eof => {
                Verdict::Refuse(self.cut_off(buf).unwrap_or(Refusal::BadRequest))
            }
            verdict => verdict,
        }
    }

    /// The read deadline passed with this much of the head there. Reads that
    /// fail so get no answer (isCommonNetReadError), but bufio's ReadLine
    /// gives what it has of a line first and the error only for the next
    /// one: a line that is cut short is judged as if it had ended, and
    /// refused when it is not a whole one.
    pub fn cut_off(&mut self, buf: &[u8]) -> Option<Refusal> {
        self.start?;
        let line = self.at..buf.len();
        if self.line.is_none() {
            let refused = !line.is_empty() && request_line(buf, line).is_none();
            return refused.then_some(Refusal::BadRequest);
        }
        let first = self.fields.is_empty();
        let kv = match self.open.take() {
            Some(mut kv) => {
                if !line.is_empty() {
                    kv.push(b' ');
                    kv.extend_from_slice(trim_blank(&buf[line]));
                }
                kv
            }
            None if line.is_empty() => return None,
            None if first && matches!(buf[line.start], b' ' | b'\t') => {
                return Some(first_line_folded(line.len()));
            }
            None if !buf[line.clone()].contains(&b':') => return Some(Refusal::BadRequest),
            None => trim_blank(&buf[line]).to_vec(),
        };
        self.field(&kv).err()
    }

    /// readRequestLimit on what is there: `More` when it would read on.
    fn read(&mut self, buf: &[u8]) -> Verdict {
        let bad = Verdict::Refuse(Refusal::BadRequest);
        if self.start.is_none() {
            if self.peek && buf.len() < 4 {
                return Verdict::More;
            }
            let skip = if self.after_post {
                // c.bufr.Peek(4), then Discard(numLeadingCRorLF(peek)).
                buf.iter()
                    .take(4)
                    .take_while(|b| **b == b'\r' || **b == b'\n')
                    .count()
            } else {
                0
            };
            self.start = Some(skip);
            self.at = skip;
        }
        if self.line.is_none() {
            let Some((line, next)) = self.read_line(buf) else {
                return Verdict::More;
            };
            let Some(line) = request_line(buf, line) else {
                return bad;
            };
            self.line = Some(line);
            self.at = next;
        }
        // readMIMEHeader.
        loop {
            if let Some(kv) = self.open.take() {
                // Continuation lines: leading spaces and tabs skipped, one
                // space in their place.
                match buf.get(self.at) {
                    None => {
                        self.open = Some(kv);
                        return Verdict::More;
                    }
                    Some(b' ' | b'\t') => {
                        let mut kv = kv;
                        let Some((line, next)) = self.read_line(buf) else {
                            self.open = Some(kv);
                            return Verdict::More;
                        };
                        kv.push(b' ');
                        kv.extend_from_slice(trim_blank(&buf[line]));
                        self.open = Some(kv);
                        self.folded = true;
                        self.at = next;
                    }
                    Some(_) => {
                        if let Err(refusal) = self.field(&kv) {
                            return Verdict::Refuse(refusal);
                        }
                    }
                }
                continue;
            }
            let Some(&first) = buf.get(self.at) else {
                return Verdict::More;
            };
            let Some((line, next)) = self.read_line(buf) else {
                return Verdict::More;
            };
            if self.fields.is_empty() && (first == b' ' || first == b'\t') {
                return Verdict::Refuse(first_line_folded(line.len()));
            }
            self.at = next;
            if line.is_empty() {
                break;
            }
            let line = &buf[line];
            // mustHaveFieldNameColon.
            if !line.contains(&b':') {
                return bad;
            }
            self.open = Some(trim_blank(line).to_vec());
        }
        if self.at > READ_LIMIT {
            return Verdict::Refuse(Refusal::TooLarge);
        }
        match self.finish(buf) {
            Ok(head) => Verdict::Accept(head),
            Err(refusal) => Verdict::Refuse(refusal),
        }
    }

    /// A whole header line, with its continuation lines.
    fn field(&mut self, kv: &[u8]) -> Result<(), Refusal> {
        let colon = kv.iter().position(|b| *b == b':').unwrap_or(kv.len());
        let (k, v) = (&kv[..colon], &kv[(colon + 1).min(kv.len())..]);
        let key = canonical_key(k).ok_or(Refusal::BadRequest)?;
        if !v.iter().all(|c| valid_header_value_byte(*c)) {
            return Err(Refusal::BadRequest);
        }
        if self.fields.len() >= MAX_HEADER_VALUES {
            return Err(Refusal::TooLarge);
        }
        self.fields.push(Field {
            raw: k.to_vec(),
            key,
            value: trim_left(v).to_vec(),
        });
        Ok(())
    }

    /// The head is complete: what readRequest checks after readMIMEHeader,
    /// and the head for hyper.
    fn finish(&mut self, buf: &[u8]) -> Result<Accepted, Refusal> {
        let line = self.line.take().ok_or(Refusal::BadRequest)?;
        let (method, target, proto) = (
            &buf[line.method.clone()],
            &buf[line.target.clone()],
            &buf[line.proto.clone()],
        );
        let (major, minor, url) = (line.major, line.minor, &line.url);
        let connect = method == b"CONNECT";
        let (start, head_end) = (self.start.unwrap_or(0), self.at);
        let fields = std::mem::take(&mut self.fields);
        let all = |name: &'static str| fields.iter().filter(move |f| f.key == name);
        if all("Host").count() > 1 {
            // "too many Host headers"
            return Err(Refusal::BadRequest);
        }
        // readTransfer: parseTransferEncoding, fixLength, fixTrailer.
        let at_least_11 = major > 1 || (major == 1 && minor >= 1);
        let te: Vec<&Field> = all("Transfer-Encoding").collect();
        let mut chunked = false;
        if !te.is_empty() && at_least_11 {
            if te.len() != 1 || !te[0].value.eq_ignore_ascii_case(b"chunked") {
                return Err(Refusal::UnsupportedTransferEncoding);
            }
            chunked = true;
        }
        let lengths: Vec<&[u8]> = all("Content-Length").map(|f| trim(&f.value)).collect();
        if let Some(first) = lengths.first()
            && (lengths.iter().any(|l| l != first) || !parse_content_length(first))
        {
            return Err(Refusal::BadRequest);
        }
        if chunked {
            check_trailers(all("Trailer").map(|f| f.value.as_slice()))?;
        }
        // What readTransfer leaves of the header map (isH2Upgrade counts it).
        let nothing_left = fields.iter().all(|f| match f.key.as_str() {
            "Transfer-Encoding" => true,
            "Content-Length" | "Trailer" => chunked,
            _ => false,
        });
        let h2_upgrade = method == b"PRI" && nothing_left && target == b"*" && proto == b"HTTP/2.0";
        // http1ServerSupportsRequest.
        if !(major == 1 || (major == 2 && minor == 0 && method == b"PRI" && target == b"*")) {
            return Err(Refusal::Status(505, "unsupported protocol version"));
        }
        let host = all("Host").next();
        if at_least_11 && host.is_none() && !h2_upgrade && !connect {
            return Err(Refusal::Status(400, "missing required Host header"));
        }
        if host.is_some_and(|h| !h.value.iter().all(|b| valid_host_byte(*b))) {
            return Err(Refusal::Status(400, "malformed Host header"));
        }
        if fields.iter().any(|f| !is_token(f.key.as_bytes())) {
            return Err(Refusal::Status(400, "invalid header name"));
        }

        // Accepted. What hyper would read differently is rewritten.
        let version_11 = (major == 1 && minor > 1) || h2_upgrade;
        let large = head_end - start > HYPER_HEAD || fields.len() > HYPER_HEADERS;
        // serverHandler and the ServeMux look at r.RequestURI for "*", which
        // is a CONNECT's host otherwise.
        let hyper_target = if target == b"*" {
            target.to_vec()
        } else {
            url.for_hyper(connect)
        };
        let hyper_query = url.query.as_deref().map(escaped_query);
        let mut aside = Vec::new();
        let rewritten = (self.folded
            || start > 0
            || (!te.is_empty() && !at_least_11)
            || (chunked && !lengths.is_empty())
            || version_11
            || large
            || hyper_target != target
            || fields.iter().any(|f| f.raw.len() > HYPER_NAME))
        .then(|| {
            let mut out = Vec::with_capacity((head_end - start).min(HYPER_HEAD));
            out.extend_from_slice(method);
            out.push(b' ');
            out.extend_from_slice(&hyper_target);
            out.push(b' ');
            out.extend_from_slice(if version_11 { b"HTTP/1.1" } else { proto });
            out.extend_from_slice(b"\r\n");
            let mut line = |name: &[u8], value: &[u8]| {
                out.extend_from_slice(name);
                out.extend_from_slice(b": ");
                out.extend_from_slice(value);
                out.extend_from_slice(b"\r\n");
            };
            // r.Host is r.URL.Host when the target has one.
            if !url.host.is_empty() {
                line(b"Host", &url.host);
            }
            let mut expect = false;
            for f in &fields {
                // No handler can ask for a name the http crate cannot hold.
                if f.raw.len() > HYPER_NAME {
                    continue;
                }
                let around = match f.key.as_str() {
                    "Host" if !url.host.is_empty() => continue,
                    "Transfer-Encoding" if !at_least_11 => continue,
                    "Content-Length" if chunked => continue,
                    // The lines hyper frames the message and the connection
                    // by; the ones that may repeat are joined below, and of
                    // several Expect lines the first counts (Header.get).
                    "Host" | "Transfer-Encoding" | "Content-Length" => false,
                    "Connection" | "Upgrade" if large => continue,
                    "Expect" => std::mem::replace(&mut expect, true),
                    _ => true,
                };
                if large
                    && around
                    // Header.Get's values have both ends trimmed, as hyper's
                    // do.
                    && let (Ok(name), Ok(value)) = (
                        HeaderName::from_bytes(&f.raw),
                        HeaderValue::from_bytes(trim(&f.value)),
                    )
                {
                    aside.push((name, value));
                    continue;
                }
                line(&f.raw, &f.value);
            }
            if large {
                for name in ["Connection", "Upgrade"] {
                    let values: Vec<&[u8]> = all(name).map(|f| trim(&f.value)).collect();
                    if !values.is_empty() {
                        line(name.as_bytes(), &values.join(b", ".as_slice()));
                    }
                }
            }
            out.extend_from_slice(b"\r\n");
            out
        });
        Ok(Accepted {
            consumed: head_end,
            rewritten,
            method: String::from_utf8_lossy(method).into_owned(),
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
            beside: Beside {
                empty_path: !connect && url.path.is_empty(),
                raw_query: url
                    .query
                    .clone()
                    .filter(|q| hyper_query.as_ref() != Some(q)),
                aside,
            },
        })
    }
}

/// "malformed MIME header initial line", which is read with a limit of 80.
fn first_line_folded(len: usize) -> Refusal {
    if len > 80 {
        Refusal::TooLarge
    } else {
        Refusal::BadRequest
    }
}

/// fixTrailer: the names a Trailer header may not announce.
fn check_trailers<'a>(values: impl Iterator<Item = &'a [u8]> + Clone) -> Result<(), Refusal> {
    let names: usize = values
        .clone()
        .map(|v| v.iter().filter(|b| **b == b',').count() + 1)
        .sum();
    if names > MAX_HEADER_VALUES {
        return Err(Refusal::TooLarge);
    }
    for name in values.flat_map(|v| v.split(|b| *b == b',')) {
        let key = canonical_key(trim(name)).unwrap_or_default();
        if matches!(
            key.as_str(),
            "Transfer-Encoding" | "Trailer" | "Content-Length"
        ) {
            return Err(Refusal::BadRequest);
        }
    }
    Ok(())
}

/// readRequestLimit's first line: parseRequestLine (two cuts at a space),
/// validMethod, ParseHTTPVersion, url.ParseRequestURI.
fn request_line(buf: &[u8], line: Range<usize>) -> Option<RequestLine> {
    let space = |from: usize| {
        let at = buf[from..line.end].iter().position(|b| *b == b' ')?;
        Some(from + at)
    };
    let first = space(line.start)?;
    let second = space(first + 1)?;
    let method = line.start..first;
    if !is_token(&buf[method.clone()]) {
        return None;
    }
    let proto = second + 1..line.end;
    let (major, minor) = parse_http_version(&buf[proto.clone()])?;
    let target = first + 1..second;
    let connect = &buf[method.clone()] == b"CONNECT";
    let url = parse_request_uri(&buf[target.clone()], connect)?;
    Some(RequestLine {
        method,
        target,
        proto,
        major,
        minor,
        url,
    })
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

/// textproto's trim: spaces and tabs off both ends of a line. (A CR stays,
/// and is no byte of a value.)
fn trim_blank(s: &[u8]) -> &[u8] {
    let s = trim_left(s);
    let end = s
        .iter()
        .rposition(|b| *b != b' ' && *b != b'\t')
        .map_or(0, |e| e + 1);
    &s[..end]
}

/// textproto's TrimString: ASCII space, tab, CR and LF off both ends.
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

/// r.URL of a request target.
#[derive(Debug, Default, PartialEq, Eq)]
struct Target {
    /// The path as sent (r.URL.Path is its unescaped form): empty for an
    /// absolute-form target without a path, or an opaque one.
    path: Vec<u8>,
    /// r.URL.RawQuery; Some("") for a lone `?` at the end (ForceQuery).
    query: Option<Vec<u8>>,
    /// r.URL.Host.
    host: Vec<u8>,
}

impl Target {
    /// The target hyper gets: the path as r.URL.EscapedPath() has it (what
    /// the ServeMux matches on) and the query, in a form the http crate
    /// takes and reads the same. The host of an absolute target goes into
    /// the Host header, where Go's r.Host has it as well.
    fn for_hyper(&self, connect: bool) -> Vec<u8> {
        if connect && self.path.is_empty() {
            // An authority: r.URL.Path is "" as it is in the http crate.
            return b"connect:0".to_vec();
        }
        let mut out = if self.path.is_empty() {
            b"/".to_vec()
        } else {
            escaped_path(&self.path)
        };
        if let Some(q) = &self.query {
            out.push(b'?');
            out.extend(escaped_query(q));
        }
        out
    }
}

/// url.URL.EscapedPath for a path as sent: the path itself when it is a
/// valid encoding (validEncoded), its unescaped form escaped otherwise.
fn escaped_path(raw: &[u8]) -> Vec<u8> {
    // shouldEscape(c, encodePath).
    let plain = |c: u8| c.is_ascii_alphanumeric() || b"-_.~$&+,/:;=@".contains(&c);
    if raw.iter().all(|c| plain(*c) || b"!'()*[]%".contains(c)) {
        return raw.to_vec();
    }
    let path = unescape(raw, Mode::Path).unwrap_or_else(|| raw.to_vec());
    escape_unless(&path, plain)
}

/// A query with the bytes the http crate refuses, or takes for the start of
/// a fragment, escaped one by one: it unescapes to what the raw one does.
fn escaped_query(raw: &[u8]) -> Vec<u8> {
    escape_unless(raw, |c| (0x21..0x7f).contains(&c) && !b"\"#<>".contains(&c))
}

fn escape_unless(s: &[u8], plain: impl Fn(u8) -> bool) -> Vec<u8> {
    const UPPER_HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = Vec::with_capacity(s.len());
    for &c in s {
        if plain(c) {
            out.push(c);
        } else {
            out.extend([
                b'%',
                UPPER_HEX[usize::from(c >> 4)],
                UPPER_HEX[usize::from(c & 15)],
            ]);
        }
    }
    out
}

/// url.ParseRequestURI (with readRequest's "http://" in front of a CONNECT
/// authority): None when the target is refused.
fn parse_request_uri(target: &[u8], connect: bool) -> Option<Target> {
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
        return Some(Target {
            path: b"*".to_vec(),
            ..Target::default()
        });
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
    let mut url = Target::default();
    if rest.ends_with(b"?") && rest.iter().filter(|b| **b == b'?').count() == 1 {
        rest = &rest[..rest.len() - 1];
        url.query = Some(Vec::new());
    } else if let Some(q) = rest.iter().position(|b| *b == b'?') {
        url.query = Some(rest[q + 1..].to_vec());
        rest = &rest[..q];
    }
    if !rest.starts_with(b"/") {
        if !scheme.is_empty() {
            // Opaque: r.URL.Path stays empty.
            return Some(url);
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
        url.host = parse_authority(&lower, authority)?;
    }
    // setPath: unescape in path mode.
    unescape(rest, Mode::Path)?;
    url.path = rest.to_vec();
    Some(url)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Path,
    Host,
    Zone,
    UserPassword,
}

/// url.unescape: a `%`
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

/// parseAuthority: userinfo (validUserinfo and its escapes) and parseHost,
/// which gives r.URL.Host.
fn parse_authority(scheme: &[u8], authority: &[u8]) -> Option<Vec<u8>> {
    let at = authority.iter().rposition(|b| *b == b'@');
    let host = at.map_or(authority, |i| &authority[i + 1..]);
    let host = parse_host(scheme, host)?;
    let Some(i) = at else {
        return Some(host);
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
        return None;
    }
    let escapes = userinfo
        .split(|b| *b == b':')
        .take(2)
        .all(|part| unescape(part, Mode::UserPassword).is_some())
        && (userinfo.contains(&b':') || unescape(userinfo, Mode::UserPassword).is_some());
    escapes.then_some(host)
}

/// validOptionalPort.
fn valid_optional_port(port: &[u8]) -> bool {
    port.is_empty() || (port[0] == b':' && port[1..].iter().all(u8::is_ascii_digit))
}

/// parseHost (urlstrictcolons on: for http and https the first colon starts
/// the port).
fn parse_host(scheme: &[u8], host: &[u8]) -> Option<Vec<u8>> {
    match host.iter().rposition(|b| *b == b'[') {
        Some(i) if i > 0 => return None,
        Some(_) => {
            let Some(close) = host.iter().rposition(|b| *b == b']') else {
                return None;
            };
            let colon_port = &host[close + 1..];
            if !valid_optional_port(colon_port) || unescape(colon_port, Mode::Host).is_none() {
                return None;
            }
            let Some(name) = host.get(1..close) else {
                return None;
            };
            let zone = name.windows(3).position(|w| w == b"%25");
            let unescaped = match zone {
                Some(z) => {
                    let (Some(h), Some(zp)) = (
                        unescape(&name[..z], Mode::Host),
                        unescape(&name[z..], Mode::Zone),
                    ) else {
                        return None;
                    };
                    [h, zp].concat()
                }
                None => match unescape(name, Mode::Host) {
                    Some(h) => h,
                    None => return None,
                },
            };
            // netip.ParseAddr, IPv6 only (a zone after '%').
            let whole = [b"[", unescaped.as_slice(), b"]", colon_port].concat();
            let text = String::from_utf8_lossy(&unescaped).into_owned();
            let (addr, zone) = match text.split_once('%') {
                Some((a, z)) => (a.to_string(), Some(z.to_string())),
                None => (text, None),
            };
            if zone.as_deref() == Some("") {
                return None;
            }
            return addr.parse::<std::net::Ipv6Addr>().is_ok().then_some(whole);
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
            return None;
        }
    }
    unescape(host, Mode::Host)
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

    /// The bytes in one piece, and again one by one: the verdict comes out
    /// the same, a refusal perhaps before the last byte.
    fn judge(buf: &[u8], after_post: bool, eof: bool) -> Verdict {
        let reader = || match after_post {
            true => HeadReader::next(true),
            false => HeadReader::first(),
        };
        let whole = reader().judge(buf, eof);
        if buf.len() < 10_000 {
            let mut reader = reader();
            let mut cut = Verdict::More;
            for end in 1..=buf.len() {
                cut = reader.judge(&buf[..end], eof && end == buf.len());
                if cut != Verdict::More {
                    break;
                }
            }
            assert_eq!(cut, whole, "{:?}", String::from_utf8_lossy(buf));
        }
        whole
    }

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
        // The target hyper gets, where it is not the one sent.
        for (line, empty_path, hyper) in [
            ("GET /api/nope HTTP/1.1", false, None),
            ("get /api/nope HTTP/1.1", false, None),
            (
                "GET /api/nope#frag HTTP/1.1",
                false,
                Some("/api/nope%23frag"),
            ),
            ("GET /api/nope?x=%zz HTTP/1.1", false, None),
            (
                "GET /api/nope?x=1#y HTTP/1.1",
                false,
                Some("/api/nope?x=1%23y"),
            ),
            (
                "GET /api/\"nope\"{x} HTTP/1.1",
                false,
                Some("/api/%22nope%22%7Bx%7D"),
            ),
            // EscapedPath escapes the whole path anew once one byte of it
            // is not a valid encoding.
            ("GET /a%2fb[%7e<?< HTTP/1.1", false, Some("/a/b%5B~%3C?%3C")),
            ("GET /a%2fb[%7e HTTP/1.1", false, None),
            ("GET http://127.0.0.1:1 HTTP/1.1", true, Some("/")),
            ("GET http://127.0.0.1:1?x=1 HTTP/1.1", true, Some("/?x=1")),
            (
                "GET http://127.0.0.1:1/api/nope HTTP/1.1",
                false,
                Some("/api/nope"),
            ),
            ("GET http:/api/nope HTTP/1.1", false, Some("/api/nope")),
            ("GET http:///api/nope HTTP/1.1", false, Some("/api/nope")),
            ("GET mailto:x HTTP/1.1", true, Some("/")),
            ("CONNECT 127.0.0.1:1 HTTP/1.1", false, Some("connect:0")),
            (
                "CONNECT 127.0.0.1:1/api/nope HTTP/1.1",
                false,
                Some("/api/nope"),
            ),
            ("CONNECT /api/nope HTTP/1.1", false, None),
            ("CONNECT * HTTP/1.1", false, None),
            ("GET * HTTP/1.1", false, None),
        ] {
            let a = accepted(&format!("{line}\r\n{H}\r\n"));
            assert_eq!(a.beside.empty_path, empty_path, "{line}");
            let got = a.rewritten.map(|head| {
                let head = String::from_utf8(head).unwrap();
                head.split(' ').nth(1).unwrap().to_string()
            });
            assert_eq!(got.as_deref(), hyper, "{line}");
        }
        // r.Host is the target's host, the Host line only without one.
        for (target, host) in [
            ("http://h.test:8/x", "h.test:8"),
            ("http://[fe80::1%25en0]:8/x", "[fe80::1%en0]:8"),
            ("http://u:p@h/x", "h"),
            ("http:/x", "127.0.0.1:9824"),
            ("http://", "127.0.0.1:9824"),
        ] {
            let a = accepted(&format!("GET {target} HTTP/1.1\r\nX: y\r\n{H}\r\n"));
            let head = String::from_utf8(a.rewritten.unwrap()).unwrap();
            let hosts: Vec<&str> = head
                .lines()
                .filter_map(|l| l.strip_prefix("Host: "))
                .collect();
            assert_eq!(hosts, [host], "{target}");
        }
        // What a redirect repeats is the query as sent.
        let raw_query = |t: &str| {
            accepted(&format!("GET {t} HTTP/1.1\r\n{H}\r\n"))
                .beside
                .raw_query
        };
        assert_eq!(raw_query("/a?b=<c>"), Some(b"b=<c>".to_vec()));
        assert_eq!(raw_query("/<a>?b=c"), None);
        assert_eq!(raw_query("/a?"), None);
        // HTTP/1.2 is HTTP/1.1 to Go (ProtoAtLeast(1, 1)); hyper refuses it.
        let a = accepted(&format!("GET /api/nope HTTP/1.2\r\n{H}\r\n"));
        assert_eq!(
            a.rewritten.as_deref(),
            Some(format!("GET /api/nope HTTP/1.1\r\n{H}\r\n").as_bytes())
        );
        // A long target is no reason to refuse.
        accepted(&format!("GET /{} HTTP/1.1\r\n{H}\r\n", "a".repeat(70000)));
    }

    /// Every byte Go takes in a path or a query reaches the http crate in a
    /// target it takes, and unescapes there to what Go has.
    #[test]
    fn every_byte_go_takes_gets_to_the_handler() {
        let mut taken = 0;
        for byte in 0..=255u8 {
            for (before, query) in [("/n", false), ("/n?a=", true)] {
                let target = [before.as_bytes(), &[byte], b"x"].concat();
                let raw = [b"GET ", target.as_slice(), b" HTTP/1.1\r\nHost: x\r\n\r\n"].concat();
                let head = match judge(&raw, false, false) {
                    Verdict::Accept(head) => head.rewritten.unwrap_or(raw),
                    Verdict::Refuse(_) => {
                        let refused = byte <= b' ' || byte == 0x7f || (byte == b'%' && !query);
                        assert!(refused, "{byte:#x}");
                        continue;
                    }
                    other => panic!("{byte:#x}: {other:?}"),
                };
                taken += 1;
                let got = head.split(|b| *b == b' ').nth(1).unwrap();
                let uri = axum::http::Uri::try_from(got).unwrap();
                if query {
                    assert_eq!(uri.path(), "/n");
                    let want = [b"a=", [byte].as_slice(), b"x"].concat();
                    let got = uri.query().unwrap().as_bytes();
                    // A lone '%' is the query parser's business.
                    let got = unescape(got, Mode::Path).unwrap_or_else(|| got.to_vec());
                    assert_eq!(got, want);
                } else if byte == b'?' {
                    assert_eq!((uri.path(), uri.query()), ("/n", Some("x")));
                } else {
                    let path = unescape(uri.path().as_bytes(), Mode::Path).unwrap();
                    assert_eq!(path, target);
                    assert_eq!(uri.query(), None);
                }
            }
        }
        assert_eq!(taken, 2 * (256 - 34) - 1);
    }

    /// The cost of a head does not grow with the number of pieces it comes
    /// in: every byte is searched for a line end once, folded lines (which
    /// count as one value however many they are) included.
    #[test]
    fn a_head_in_pieces_is_read_once() {
        let folded = format!(" {}\r\n", "a".repeat(97)).repeat(5000);
        for raw in [
            format!("GET / HTTP/1.1\r\n{H}X-A: b\r\n{folded}\r\n"),
            format!("GET / HTTP/1.1\r\n{H}X-A: {}\r\n\r\n", "b".repeat(500_000)),
        ] {
            let mut reader = HeadReader::first();
            let mut end = 0;
            loop {
                end = (end + 40).min(raw.len());
                match reader.judge(&raw.as_bytes()[..end], false) {
                    Verdict::More => assert!(end < raw.len()),
                    Verdict::Accept(a) => {
                        assert_eq!(a.consumed, raw.len());
                        break;
                    }
                    other => panic!("{other:?}"),
                }
            }
            assert_eq!(reader.looked_at, raw.len());
        }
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
        for line in [
            "NoColon",
            ": x",
            "X-A: a\r",
            "\rX-A: a",
            "X(a): x",
            "X-A: a\x01b",
            "X-A: a\x7fb",
        ] {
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
        // At the read deadline a line cut short is judged as it is, and
        // what is whole up to there gets no answer.
        for (raw, refused) in [
            ("GET /api/no", true),
            ("GET /api/nope HTTP/1.", true),
            ("GET /api/nope HTTP/1.1", false),
            ("GET /api/nope HTTP/1.1\r\n", false),
            ("GET /api/nope HTTP/1.1\r\nHo", true),
            ("GET /api/nope HTTP/1.1\r\nHost: x", false),
            ("GET /api/nope HTTP/1.1\r\nHost: x\r\n", false),
            ("GET /api/nope HTTP/1.1\r\nHost: x\r\n y", false),
            ("GET /api/nope HTTP/1.1\r\nHost: x\r\n\x01", true),
            ("GET /api/nope HTTP/1.1\r\nX(: x\r\n", true),
            ("GET /api/nope HTTP/1.1\r\n x", true),
        ] {
            let mut reader = HeadReader::first();
            assert_eq!(
                reader.judge(raw.as_bytes(), false),
                Verdict::More,
                "{raw:?}"
            );
            let got = reader.cut_off(raw.as_bytes());
            assert_eq!(got, refused.then_some(Refusal::BadRequest), "{raw:?}");
        }
        let mut reader = HeadReader::next(false);
        assert_eq!(reader.judge(b"GET", false), Verdict::More);
        assert_eq!(reader.cut_off(b"GET"), None);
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
        // Go waits for four bytes of a next request (Peek), and leaves
        // without a word when the client closes before that.
        for end in ["\r\n", "GET"] {
            assert_eq!(judge(end.as_bytes(), true, false), Verdict::More);
            assert_eq!(judge(end.as_bytes(), true, true), Verdict::Ended);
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
        let aside: Vec<(&str, usize)> = a
            .beside
            .aside
            .iter()
            .map(|(n, v)| (n.as_str(), v.len()))
            .collect();
        assert_eq!(aside, [("x-big", 500_000), ("x-one", 1), ("x-one", 1)]);
        assert_eq!(a.beside.aside[2].1, "2");
        // More lines than hyper takes: 100 with Host stay, 101 do not.
        let lines = |n: usize| {
            let lines: String = (0..n).map(|i| format!("X-H{i}: v\r\n")).collect();
            accepted(&format!("GET /a HTTP/1.1\r\nHost: x\r\n{lines}\r\n"))
        };
        assert!(lines(99).rewritten.is_none());
        let a = lines(100);
        assert_eq!(a.beside.aside.len(), 100);
        assert_eq!(
            a.rewritten.as_deref(),
            Some(&b"GET /a HTTP/1.1\r\nHost: x\r\n\r\n"[..])
        );
        // Repeated framing lines go to hyper as one.
        let lines = "Connection: x\r\nExpect: 100-continue\r\n".repeat(100);
        let a = accepted(&format!(
            "GET /a HTTP/1.1\r\nHost: x\r\n{lines}Connection: close\r\n\r\n"
        ));
        let joined = format!("{}close", "x, ".repeat(100));
        assert_eq!(
            String::from_utf8(a.rewritten.unwrap()).unwrap(),
            format!(
                "GET /a HTTP/1.1\r\nHost: x\r\nExpect: 100-continue\r\nConnection: {joined}\r\n\r\n"
            )
        );
        assert_eq!(a.beside.aside.len(), 99);
        // A name the http crate cannot hold is dropped.
        let a = accepted(&format!(
            "GET /a HTTP/1.1\r\nHost: x\r\nX{}: v\r\n\r\n",
            "n".repeat(70_000)
        ));
        assert_eq!(
            a.rewritten.as_deref(),
            Some(&b"GET /a HTTP/1.1\r\nHost: x\r\n\r\n"[..])
        );
        assert!(a.beside.aside.is_empty());
        let a = accepted("GET /a HTTP/1.1\r\nHost: x\r\nX-One: 1\r\n\r\n");
        assert!(a.rewritten.is_none() && a.beside.aside.is_empty());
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
                parse_request_uri(ok.as_bytes(), false)
                    .map(|t| String::from_utf8(t.path).unwrap())
                    .as_deref(),
                Some(path),
                "{ok}"
            );
        }
        // A CONNECT authority is read behind "http://".
        assert!(parse_request_uri(b"example.invalid:443", true).is_some());
        assert!(parse_request_uri(b"example.invalid:x", true).is_none());
    }
}
