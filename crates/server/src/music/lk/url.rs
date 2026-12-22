//! The signal URLs exactly as server-sdk-go v2.19.0 builds them (plan-v2
//! §5.1): signalling.ConnectQueryParams (with its doubled `&`),
//! ToWebsocketURL / ToHttpURL (case-sensitive prefix swap) and buildURL
//! (url.Parse, the no-host check, URL.JoinPath, RawQuery replaced).

use crate::msgextras::gourl::{self, Url};

/// lksdk.Version and the signal protocol the SDK speaks.
pub const SDK_VERSION: &str = "2.19.0";
pub const PROTOCOL: i32 = 17;

/// signalling.ErrURLNotProvided.
pub const ERR_URL_NOT_PROVIDED: &str = "URL was not provided";

/// runtime.GOOS for this build.
pub fn goos() -> &'static str {
    match std::env::consts::OS {
        "macos" => "darwin",
        os => os,
    }
}

/// ConnectQueryParams for the bot: auto-subscribe on, no attributes.
/// `reconnect` adds `&reconnect=1` and, when there is one, `&sid=`.
pub fn query(reconnect: bool, participant_sid: &str) -> String {
    let mut q = format!("version={SDK_VERSION}&protocol={PROTOCOL}&");
    q.push_str("&auto_subscribe=1");
    if reconnect {
        q.push_str("&reconnect=1");
        if !participant_sid.is_empty() {
            q.push_str("&sid=");
            q.push_str(participant_sid);
        }
    }
    q.push_str("&sdk=go&os=");
    q.push_str(goos());
    q
}

/// ToWebsocketURL: the first "http" becomes "ws" when the URL starts with
/// "http" (so "HTTP://" is left alone).
pub fn to_ws(raw: &str) -> String {
    if raw.starts_with("http") {
        raw.replacen("http", "ws", 1)
    } else {
        raw.to_string()
    }
}

/// ToHttpURL: the same for "ws" to "http".
pub fn to_http(raw: &str) -> String {
    if raw.starts_with("ws") {
        raw.replacen("ws", "http", 1)
    } else {
        raw.to_string()
    }
}

/// path.Clean.
pub fn clean(path: &str) -> String {
    if path.is_empty() {
        return ".".into();
    }
    let p = path.as_bytes();
    let rooted = p[0] == b'/';
    let n = p.len();
    let mut out: Vec<u8> = Vec::with_capacity(n);
    let (mut r, mut dotdot) = (0, 0);
    if rooted {
        out.push(b'/');
        r = 1;
        dotdot = 1;
    }
    while r < n {
        if p[r] == b'/' || (p[r] == b'.' && (r + 1 == n || p[r + 1] == b'/')) {
            // An empty or "." element.
            r += 1;
        } else if p[r] == b'.' && p[r + 1] == b'.' && (r + 2 == n || p[r + 2] == b'/') {
            r += 2;
            if out.len() > dotdot {
                // Back to the last '/', which goes too.
                let mut w = out.len() - 1;
                while w > dotdot && out[w] != b'/' {
                    w -= 1;
                }
                out.truncate(w);
            } else if !rooted {
                if !out.is_empty() {
                    out.push(b'/');
                }
                out.extend(b"..");
                dotdot = out.len();
            }
        } else {
            if rooted && out.len() != 1 || !rooted && !out.is_empty() {
                out.push(b'/');
            }
            while r < n && p[r] != b'/' {
                out.push(p[r]);
                r += 1;
            }
        }
    }
    if out.is_empty() {
        return ".".into();
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// path.Join.
pub fn join(elems: &[&str]) -> String {
    if elems.iter().all(|e| e.is_empty()) {
        return String::new();
    }
    let mut buf = String::new();
    for e in elems {
        if !buf.is_empty() || !e.is_empty() {
            if !buf.is_empty() {
                buf.push('/');
            }
            buf.push_str(e);
        }
    }
    clean(&buf)
}

/// URL.JoinPath(elem) for one element.
fn join_path(u: &Url, elem: &str) -> Url {
    let first = String::from_utf8_lossy(&u.escaped_path()).into_owned();
    let relative = !first.starts_with('/');
    let mut p = if relative {
        join(&[&format!("/{first}"), elem])[1..].to_string()
    } else {
        join(&[&first, elem])
    };
    if elem.ends_with('/') && !p.ends_with('/') {
        p.push('/');
    }
    // URL.setPath(p): the unescaped path, and p itself as RawPath when the
    // default encoding of that path differs. gourl does this when parsing
    // a path; '?' and '#' cannot occur in p (EscapedPath escapes them).
    // p is cleaned, so it never starts with "//" and parses as a path.
    let mut out = u.clone();
    if let Some(x) = gourl::parse(format!("/{}", p.trim_start_matches('/')).as_bytes()) {
        let fix = |v: Vec<u8>| {
            if relative && v.first() == Some(&b'/') {
                v[1..].to_vec()
            } else {
                v
            }
        };
        out.path = fix(x.path);
        out.raw_path = fix(x.raw_path);
    }
    out
}

/// Go's `%q` of a string (strconv.Quote).
fn quote(s: &str) -> String {
    crate::social::go_quote(s)
}

/// URL.Redacted.
fn redacted(u: &Url) -> String {
    let mut r = u.clone();
    if let Some(user) = &mut r.user
        && user.password.is_some()
    {
        user.password = Some(b"xxxxx".to_vec());
    }
    String::from_utf8_lossy(&r.string()).into_owned()
}

/// buildURL(prefix, path, rawQuery).
pub fn build(prefix: &str, path: &str, raw_query: &str) -> Result<String, String> {
    build_url(prefix, path, raw_query).map(|u| String::from_utf8_lossy(&u.string()).into_owned())
}

fn build_url(prefix: &str, path: &str, raw_query: &str) -> Result<Url, String> {
    let u = parse_url(prefix)?;
    if u.host.is_empty() {
        return Err(format!(
            "invalid parameter: server url {} has no host",
            quote(&redacted(&u))
        ));
    }
    let mut j = join_path(&u, path);
    j.raw_query = raw_query.as_bytes().to_vec();
    Ok(j)
}

/// The URL signalTransportWebSocket.Join dials ("/rtc").
pub fn join_url(prefix: &str) -> Result<String, String> {
    if prefix.is_empty() {
        return Err(ERR_URL_NOT_PROVIDED.into());
    }
    build(&to_ws(prefix), "/rtc", &query(false, ""))
}

/// The URL of a resume (Reconnect with reconnect=1 and the SID).
#[allow(dead_code)] // recovery (plan-v2 step 12)
pub fn resume_url(prefix: &str, participant_sid: &str) -> Result<String, String> {
    if prefix.is_empty() {
        return Err(ERR_URL_NOT_PROVIDED.into());
    }
    build(&to_ws(prefix), "/rtc", &query(true, participant_sid))
}

/// The URL of HTTPRequestForValidate ("/rtc/validate"). Always the
/// join's query: the SDK validates only after a failed join or resume,
/// with getConnectParams(), whose Reconnect is false (engine.go:969-975;
/// the only `Reconnect = true` is Reconnect's own copy,
/// signaltransport_websocket.go:118).
///
/// The URL is the request's (http.NewRequestWithContext): an empty port
/// is dropped from the host (net/http removeEmptyPort).
pub fn validate_url(prefix: &str) -> Result<String, String> {
    if prefix.is_empty() {
        return Err(ERR_URL_NOT_PROVIDED.into());
    }
    let mut u = build_url(&to_http(prefix), "/rtc/validate", &query(false, ""))?;
    let colon = u.host.iter().rposition(|&c| c == b':');
    let bracket = u.host.iter().rposition(|&c| c == b']');
    if colon.is_some_and(|c| bracket.is_none_or(|b| c > b)) && u.host.ends_with(b":") {
        u.host.pop();
    }
    Ok(String::from_utf8_lossy(&u.string()).into_owned())
}

// ---------------------------------------------------------------- url.Parse errors

/// url.Parse as the SDK and gorilla call it: the URL, or Go's error text
/// `parse "<url>": <reason>`. gourl gives no reason, so the reason is
/// worked out here along Go 1.27.5's net/url error path.
pub fn parse_url(raw: &str) -> Result<Url, String> {
    gourl::parse(raw.as_bytes()).ok_or_else(|| parse_error(raw.as_bytes()))
}

/// url.Error for a URL url.Parse refuses. The URL quoted is the part
/// before '#', or the whole URL when the fragment is at fault.
fn parse_error(raw: &[u8]) -> String {
    let (u, frag) = match raw.iter().position(|&b| b == b'#') {
        Some(i) => (&raw[..i], Some(&raw[i + 1..])),
        None => (raw, None),
    };
    if let Err(e) = parse_reason(u) {
        return format!("parse {}: {e}", quote_bytes(u));
    }
    if let Some(f) = frag
        && let Err(e) = unescape(f, Esc::Other)
    {
        return format!("parse {}: {e}", quote_bytes(raw));
    }
    format!("parse {}: invalid URL", quote_bytes(raw))
}

/// strconv.Quote of a Go string, which may hold invalid UTF-8.
fn quote_bytes(b: &[u8]) -> String {
    let mut out = String::from("\"");
    for chunk in b.utf8_chunks() {
        let q = quote(chunk.valid());
        out.push_str(&q[1..q.len() - 1]);
        for x in chunk.invalid() {
            out.push_str(&format!("\\x{x:02x}"));
        }
    }
    out.push('"');
    out
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Esc {
    Host,
    Zone,
    /// Path, user info, fragment: only the %-escapes are checked.
    Other,
}

/// shouldEscape(c, encodeHost) for an ASCII byte.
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

fn unhex(c: u8) -> u8 {
    match c {
        b'0'..=b'9' => c - b'0',
        b'a'..=b'f' => c - b'a' + 10,
        _ => c - b'A' + 10,
    }
}

/// unescape's checks: EscapeError (`invalid URL escape "%zz"`) and, for
/// a host or zone, InvalidHostError (`invalid character " " in host
/// name`).
fn unescape(s: &[u8], mode: Esc) -> Result<(), String> {
    let mut i = 0;
    while i < s.len() {
        if s[i] == b'%' {
            if i + 2 >= s.len() || !s[i + 1].is_ascii_hexdigit() || !s[i + 2].is_ascii_hexdigit() {
                let e = &s[i..s.len().min(i + 3)];
                return Err(format!("invalid URL escape {}", quote_bytes(e)));
            }
            let e = &s[i..i + 3];
            if mode == Esc::Host && unhex(s[i + 1]) < 8 && e != b"%25" {
                return Err(format!("invalid URL escape {}", quote_bytes(e)));
            }
            if mode == Esc::Zone {
                let v = (unhex(s[i + 1]) << 4) | unhex(s[i + 2]);
                if e != b"%25" && v != b' ' && (v >= 0x80 || host_should_escape(v)) {
                    return Err(format!("invalid URL escape {}", quote_bytes(e)));
                }
            }
            i += 3;
        } else {
            let c = s[i];
            if mode != Esc::Other && c < 0x80 && host_should_escape(c) {
                return Err(format!(
                    "invalid character {} in host name",
                    quote_bytes(&s[i..i + 1])
                ));
            }
            i += 1;
        }
    }
    Ok(())
}

/// The reason url.Parse (viaRequest false) refuses `raw`, the part before
/// '#'.
fn parse_reason(raw: &[u8]) -> Result<(), String> {
    if raw.iter().any(|&b| b < b' ' || b == 0x7f) {
        return Err("net/url: invalid control character in URL".into());
    }
    if raw == b"*" {
        return Ok(());
    }
    // getScheme.
    let mut scheme: &[u8] = b"";
    let mut rest = raw;
    for (i, &c) in raw.iter().enumerate() {
        match c {
            b'a'..=b'z' | b'A'..=b'Z' => {}
            b'0'..=b'9' | b'+' | b'-' | b'.' if i > 0 => {}
            b':' if i == 0 => return Err("missing protocol scheme".into()),
            b':' => {
                scheme = &raw[..i];
                rest = &raw[i + 1..];
                break;
            }
            _ => break,
        }
    }
    let scheme = scheme.to_ascii_lowercase();
    if rest.ends_with(b"?") && rest.iter().filter(|&&c| c == b'?').count() == 1 {
        rest = &rest[..rest.len() - 1];
    } else if let Some(i) = rest.iter().position(|&c| c == b'?') {
        rest = &rest[..i];
    }
    if !rest.starts_with(b"/") {
        if !scheme.is_empty() {
            return Ok(());
        }
        let segment = rest.split(|&c| c == b'/').next().unwrap_or_default();
        if segment.contains(&b':') {
            return Err("first path segment in URL cannot contain colon".into());
        }
    }
    if (!scheme.is_empty() || !rest.starts_with(b"///")) && rest.starts_with(b"//") {
        let authority = &rest[2..];
        let (authority, path) = match authority.iter().position(|&c| c == b'/') {
            Some(i) => (&authority[..i], &authority[i..]),
            None => (authority, &b""[..]),
        };
        parse_authority(&scheme, authority)?;
        rest = path;
    }
    unescape(rest, Esc::Other)
}

fn parse_authority(scheme: &[u8], authority: &[u8]) -> Result<(), String> {
    let at = authority.iter().rposition(|&c| c == b'@');
    parse_host(scheme, &authority[at.map_or(0, |i| i + 1)..])?;
    let Some(at) = at else {
        return Ok(());
    };
    let userinfo = &authority[..at];
    // validUserinfo, over runes.
    let valid = String::from_utf8_lossy(userinfo)
        .chars()
        .all(|r| r.is_ascii_alphanumeric() || "-._:~!$&'()*+,;=%@".contains(r));
    if !valid {
        return Err("net/url: invalid userinfo".into());
    }
    match userinfo.iter().position(|&c| c == b':') {
        None => unescape(userinfo, Esc::Other),
        Some(i) => {
            unescape(&userinfo[..i], Esc::Other)?;
            unescape(&userinfo[i + 1..], Esc::Other)
        }
    }
}

/// validOptionalPort.
fn valid_optional_port(port: &[u8]) -> bool {
    port.is_empty() || (port[0] == b':' && port[1..].iter().all(u8::is_ascii_digit))
}

fn parse_host(scheme: &[u8], host: &[u8]) -> Result<(), String> {
    let invalid_port = |p: &[u8]| format!("invalid port {} after host", quote_bytes(p));
    match host.iter().rposition(|&c| c == b'[') {
        Some(i) if i > 0 => Err("invalid IP-literal".into()),
        Some(_) => {
            let close = host
                .iter()
                .rposition(|&c| c == b']')
                .ok_or_else(|| "missing ']' in host".to_string())?;
            let colon_port = &host[close + 1..];
            if !valid_optional_port(colon_port) {
                return Err(invalid_port(colon_port));
            }
            unescape(colon_port, Esc::Host)?;
            let hostname = &host[1..close.max(1)];
            let mut name = Vec::new();
            match hostname.windows(3).position(|w| w == b"%25") {
                Some(z) => {
                    unescape(&hostname[..z], Esc::Host)?;
                    unescape(&hostname[z..], Esc::Zone)?;
                    name.extend(percent_decode(&hostname[..z]));
                    name.extend(percent_decode(&hostname[z..]));
                }
                None => {
                    unescape(hostname, Esc::Host)?;
                    name.extend(percent_decode(hostname));
                }
            }
            match parse_addr(&name) {
                Err(e) => Err(format!("invalid host: {e}")),
                Ok(true) => Err("invalid IP-literal".into()),
                Ok(false) => Ok(()),
            }
        }
        None => {
            if let Some(mut i) = host.iter().position(|&c| c == b':') {
                let last = host.iter().rposition(|&c| c == b':').unwrap_or(i);
                if last != i && scheme != b"http" && scheme != b"https" {
                    i = last;
                }
                let colon_port = &host[i..];
                if !valid_optional_port(colon_port) {
                    return Err(invalid_port(colon_port));
                }
            }
            unescape(host, Esc::Host)
        }
    }
}

/// The bytes of a string unescape accepted.
fn percent_decode(s: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        if s[i] == b'%' && i + 2 < s.len() {
            out.push((unhex(s[i + 1]) << 4) | unhex(s[i + 2]));
            i += 3;
        } else {
            out.push(s[i]);
            i += 1;
        }
    }
    out
}

/// netip.ParseAddr: whether the address is IPv4 (Is4), or the error text
/// `ParseAddr("<in>"): <msg>[ (at "<rest>")]`.
fn parse_addr(s: &[u8]) -> Result<bool, String> {
    let err = |(msg, at): AddrErr<'_>| {
        let mut e = format!("ParseAddr({}): {msg}", quote_bytes(s));
        if !at.is_empty() {
            e.push_str(&format!(" (at {})", quote_bytes(at)));
        }
        e
    };
    for &c in s {
        match c {
            b'.' => return ipv4_fields(s, 0, s.len()).map(|_| true).map_err(err),
            b':' => return parse_ipv6(s).map(|_| false).map_err(err),
            b'%' => return Err(err(("missing IPv6 address", b""))),
            _ => {}
        }
    }
    Err(err(("unable to parse IP", b"")))
}

type AddrErr<'a> = (&'static str, &'a [u8]);

/// parseIPv4Fields over in[off..end].
fn ipv4_fields(input: &[u8], off: usize, end: usize) -> Result<(), AddrErr<'_>> {
    let s = &input[off..end];
    let (mut val, mut pos, mut dig) = (0u32, 0, 0);
    for (i, &c) in s.iter().enumerate() {
        if c.is_ascii_digit() {
            if dig == 1 && val == 0 {
                return Err(("IPv4 field has octet with leading zero", b""));
            }
            val = val * 10 + u32::from(c - b'0');
            dig += 1;
            if val > 255 {
                return Err(("IPv4 field has value >255", b""));
            }
        } else if c == b'.' {
            if i == 0 || i == s.len() - 1 || s[i - 1] == b'.' {
                return Err(("IPv4 field must have at least one digit", &s[i..]));
            }
            if pos == 3 {
                return Err(("IPv4 address too long", b""));
            }
            pos += 1;
            val = 0;
            dig = 0;
        } else {
            return Err(("unexpected character", &s[i..]));
        }
    }
    if pos < 3 {
        return Err(("IPv4 address too short", b""));
    }
    Ok(())
}

/// parseIPv6's checks.
fn parse_ipv6(input: &[u8]) -> Result<(), AddrErr<'_>> {
    let mut s = input;
    let mut zone_len = 0;
    if let Some(z) = s.iter().position(|&c| c == b'%') {
        zone_len = s.len() - z;
        if zone_len == 1 {
            return Err(("zone must be a non-empty string", b""));
        }
        s = &s[..z];
    }
    let mut ellipsis = false;
    if s.len() >= 2 && s[0] == b':' && s[1] == b':' {
        ellipsis = true;
        s = &s[2..];
        if s.is_empty() {
            return Ok(());
        }
    }
    let mut i = 0;
    while i < 16 {
        let mut off = 0;
        let mut acc: u32 = 0;
        while off < s.len() {
            let c = s[off];
            let d = match c {
                b'0'..=b'9' => c - b'0',
                b'a'..=b'f' => c - b'a' + 10,
                b'A'..=b'F' => c - b'A' + 10,
                _ => break,
            };
            acc = (acc << 4) + u32::from(d);
            if off > 3 {
                return Err(("each group must have 4 or less digits", s));
            }
            if acc > 0xffff {
                return Err(("IPv6 field has value >=2^16", s));
            }
            off += 1;
        }
        if off == 0 {
            return Err(("each colon-separated field must have at least one digit", s));
        }
        if off < s.len() && s[off] == b'.' {
            if !ellipsis && i != 12 {
                return Err((
                    "embedded IPv4 address must replace the final 2 fields of the address",
                    s,
                ));
            }
            if i + 4 > 16 {
                return Err((
                    "too many hex fields to fit an embedded IPv4 at the end of the address",
                    s,
                ));
            }
            let end = input.len() - zone_len;
            ipv4_fields(input, end - s.len(), end)?;
            s = b"";
            i += 4;
            break;
        }
        i += 2;
        s = &s[off..];
        if s.is_empty() {
            break;
        }
        if s[0] != b':' {
            return Err(("unexpected character, want colon", s));
        } else if s.len() == 1 {
            return Err(("colon must be followed by more characters", s));
        }
        s = &s[1..];
        if s[0] == b':' {
            if ellipsis {
                return Err(("multiple :: in address", s));
            }
            ellipsis = true;
            s = &s[1..];
            if s.is_empty() {
                break;
            }
        }
    }
    if !s.is_empty() {
        return Err(("trailing garbage after address", s));
    }
    if i < 16 {
        if !ellipsis {
            return Err(("address string too short", b""));
        }
    } else if ellipsis {
        return Err(("the :: must expand to at least one field of zeros", b""));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::music::lk::proto::tests_support::{lines, text};

    fn mask(s: &str) -> String {
        s.replace(&format!("os={}", goos()), "os=GOOS")
    }

    /// U4: every URL Go built (captured from the dialer and the validate
    /// request) for each input, or Go's error; the WS dial's own URL check
    /// (gorilla: scheme ws/wss, no user info) applies to join and resume.
    #[test]
    fn urls_equal_go() {
        let l = lines("url");
        assert!(l.len() >= 60);
        for f in l {
            let input = text(f[2]);
            let out = text(f[3]);
            let want = match out.strip_prefix('!') {
                Some(e) => Err(e.to_string()),
                None => Ok(out.clone()),
            };
            let got = match f[1] {
                "join" => {
                    join_url(&input).and_then(|u| crate::music::lk::ws::check_url(&u).map(|_| u))
                }
                "resume" => resume_url(&input, "PA_abc")
                    .and_then(|u| crate::music::lk::ws::check_url(&u).map(|_| u)),
                "resume-nosid" => resume_url(&input, "")
                    .and_then(|u| crate::music::lk::ws::check_url(&u).map(|_| u)),
                // The validate URL after a failed resume (sid PA_abc):
                // still the join's query.
                "validate" | "validate-after-resume" => validate_url(&input),
                k => panic!("{k}"),
            };
            assert_eq!(got.map(|u| mask(&u)), want, "{} {input:?}", f[1]);
        }
    }

    #[test]
    fn clean_like_go() {
        for (i, o) in [
            ("", "."),
            ("/", "/"),
            ("a/b/../../..", ".."),
            ("/../a", "/a"),
            ("a//b/./c/", "a/b/c"),
            ("../../x/..", "../.."),
        ] {
            assert_eq!(clean(i), o, "{i}");
        }
    }
}
