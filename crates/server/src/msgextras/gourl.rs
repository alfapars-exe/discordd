//! net/url as Go 1.27.5 runs it, over bytes (a Go string may hold invalid
//! UTF-8): Parse, String, ResolveReference, Hostname, Port, RequestURI and
//! QueryEscape, the pieces the link preview uses. Strict host colons apply
//! to http and https (the urlstrictcolons default). Vectors from Go:
//! tools/preview-vectors.go.

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Userinfo {
    pub username: Vec<u8>,
    pub password: Option<Vec<u8>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Url {
    pub scheme: Vec<u8>,
    pub opaque: Vec<u8>,
    pub user: Option<Userinfo>,
    pub host: Vec<u8>,
    pub path: Vec<u8>,
    pub fragment: Vec<u8>,
    pub raw_query: Vec<u8>,
    pub raw_path: Vec<u8>,
    pub raw_fragment: Vec<u8>,
    pub force_query: bool,
    pub omit_host: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Path,
    Host,
    Zone,
    UserPassword,
    QueryComponent,
    Fragment,
}

fn is_hex(c: u8) -> bool {
    c.is_ascii_hexdigit()
}

fn unhex(c: u8) -> u8 {
    match c {
        b'0'..=b'9' => c - b'0',
        b'a'..=b'f' => c - b'a' + 10,
        _ => c - b'A' + 10,
    }
}

/// shouldEscape (gen_encoding_table.go).
fn should_escape(c: u8, mode: Mode) -> bool {
    if c.is_ascii_alphanumeric() {
        return false;
    }
    if (mode == Mode::Host || mode == Mode::Zone)
        && matches!(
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
        )
    {
        return false;
    }
    match c {
        b'-' | b'_' | b'.' | b'~' => return false,
        b'$' | b'&' | b'+' | b',' | b'/' | b':' | b';' | b'=' | b'?' | b'@' => match mode {
            Mode::Path => return c == b'?',
            Mode::UserPassword => return matches!(c, b'@' | b'/' | b'?' | b':'),
            Mode::QueryComponent => return true,
            Mode::Fragment => return false,
            _ => {}
        },
        _ => {}
    }
    if mode == Mode::Fragment && matches!(c, b'!' | b'(' | b')' | b'*') {
        return false;
    }
    true
}

/// unescape; Err where Go returns an error.
fn unescape(s: &[u8], mode: Mode) -> Result<Vec<u8>, ()> {
    let mut i = 0;
    while i < s.len() {
        match s[i] {
            b'%' => {
                if i + 2 >= s.len() || !is_hex(s[i + 1]) || !is_hex(s[i + 2]) {
                    return Err(());
                }
                let pct25 = &s[i..i + 3] == b"%25";
                if mode == Mode::Host && unhex(s[i + 1]) < 8 && !pct25 {
                    return Err(());
                }
                if mode == Mode::Zone {
                    let v = unhex(s[i + 1]) << 4 | unhex(s[i + 2]);
                    if !pct25 && v != b' ' && should_escape(v, Mode::Host) {
                        return Err(());
                    }
                }
                i += 3;
            }
            c => {
                if (mode == Mode::Host || mode == Mode::Zone) && c < 0x80 && should_escape(c, mode)
                {
                    return Err(());
                }
                i += 1;
            }
        }
    }
    let mut out = Vec::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        match s[i] {
            b'%' => {
                out.push(unhex(s[i + 1]) << 4 | unhex(s[i + 2]));
                i += 3;
            }
            b'+' if mode == Mode::QueryComponent => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    Ok(out)
}

const UPPERHEX: &[u8; 16] = b"0123456789ABCDEF";

fn escape(s: &[u8], mode: Mode) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len());
    for &c in s {
        if c == b' ' && mode == Mode::QueryComponent {
            out.push(b'+');
        } else if should_escape(c, mode) {
            out.extend([
                b'%',
                UPPERHEX[(c >> 4) as usize],
                UPPERHEX[(c & 15) as usize],
            ]);
        } else {
            out.push(c);
        }
    }
    out
}

/// url.QueryEscape.
pub fn query_escape(s: &[u8]) -> Vec<u8> {
    escape(s, Mode::QueryComponent)
}

/// getScheme: Err is "missing protocol scheme".
fn get_scheme(raw: &[u8]) -> Result<(&[u8], &[u8]), ()> {
    for (i, &c) in raw.iter().enumerate() {
        match c {
            b'a'..=b'z' | b'A'..=b'Z' => {}
            b'0'..=b'9' | b'+' | b'-' | b'.' => {
                if i == 0 {
                    return Ok((b"", raw));
                }
            }
            b':' => {
                if i == 0 {
                    return Err(());
                }
                return Ok((&raw[..i], &raw[i + 1..]));
            }
            _ => return Ok((b"", raw)),
        }
    }
    Ok((b"", raw))
}

fn find(s: &[u8], c: u8) -> Option<usize> {
    s.iter().position(|&b| b == c)
}

fn rfind(s: &[u8], c: u8) -> Option<usize> {
    s.iter().rposition(|&b| b == c)
}

fn find_sub(s: &[u8], sub: &[u8]) -> Option<usize> {
    s.windows(sub.len()).position(|w| w == sub)
}

/// validOptionalPort.
fn valid_optional_port(port: &[u8]) -> bool {
    port.is_empty() || (port[0] == b':' && port[1..].iter().all(u8::is_ascii_digit))
}

/// netip.ParseAddr(s) succeeding with an address that is not IPv4 (an
/// IPv6 address, zone allowed, IPv4-mapped allowed).
fn ipv6_literal(s: &[u8]) -> bool {
    let Ok(s) = std::str::from_utf8(s) else {
        return false;
    };
    let addr = match s.split_once('%') {
        Some((_, "")) => return false,
        Some((addr, _)) => addr,
        None => s,
    };
    addr.contains(':') && addr.parse::<std::net::Ipv6Addr>().is_ok()
}

/// parseHost.
fn parse_host(scheme: &[u8], host: &[u8]) -> Result<Vec<u8>, ()> {
    match rfind(host, b'[') {
        Some(i) if i > 0 => Err(()),
        Some(_) => {
            let close = rfind(host, b']').ok_or(())?;
            let colon_port = &host[close + 1..];
            if !valid_optional_port(colon_port) {
                return Err(());
            }
            let port = unescape(colon_port, Mode::Host)?;
            let hostname = if close >= 1 {
                &host[1..close]
            } else {
                &host[1..1]
            };
            let name = match find_sub(hostname, b"%25") {
                Some(z) => {
                    let mut h = unescape(&hostname[..z], Mode::Host)?;
                    h.extend(unescape(&hostname[z..], Mode::Zone)?);
                    h
                }
                None => unescape(hostname, Mode::Host)?,
            };
            if close == 0 || !ipv6_literal(&name) {
                return Err(());
            }
            let mut out = vec![b'['];
            out.extend(name);
            out.push(b']');
            out.extend(port);
            Ok(out)
        }
        None => {
            if let Some(mut i) = find(host, b':') {
                let last = rfind(host, b':').unwrap_or(i);
                if last != i && scheme != b"http" && scheme != b"https" {
                    i = last;
                }
                if !valid_optional_port(&host[i..]) {
                    return Err(());
                }
            }
            unescape(host, Mode::Host)
        }
    }
}

/// validUserinfo, over runes (invalid bytes are U+FFFD, refused).
fn valid_userinfo(s: &[u8]) -> bool {
    String::from_utf8_lossy(s).chars().all(|r| {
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
}

fn parse_authority(scheme: &[u8], authority: &[u8]) -> Result<(Option<Userinfo>, Vec<u8>), ()> {
    let at = rfind(authority, b'@');
    let host = match at {
        None => parse_host(scheme, authority)?,
        Some(i) => parse_host(scheme, &authority[i + 1..])?,
    };
    let Some(i) = at else {
        return Ok((None, host));
    };
    let userinfo = &authority[..i];
    if !valid_userinfo(userinfo) {
        return Err(());
    }
    let user = match find(userinfo, b':') {
        None => Userinfo {
            username: unescape(userinfo, Mode::UserPassword)?,
            password: None,
        },
        Some(c) => Userinfo {
            username: unescape(&userinfo[..c], Mode::UserPassword)?,
            password: Some(unescape(&userinfo[c + 1..], Mode::UserPassword)?),
        },
    };
    Ok((Some(user), host))
}

impl Url {
    pub(crate) fn set_path(&mut self, p: &[u8]) -> Result<(), ()> {
        let path = unescape(p, Mode::Path)?;
        self.raw_path = if escape(&path, Mode::Path) == p {
            Vec::new()
        } else {
            p.to_vec()
        };
        self.path = path;
        Ok(())
    }

    fn set_fragment(&mut self, f: &[u8]) -> Result<(), ()> {
        let frag = unescape(f, Mode::Fragment)?;
        self.raw_fragment = if escape(&frag, Mode::Fragment) == f {
            Vec::new()
        } else {
            f.to_vec()
        };
        self.fragment = frag;
        Ok(())
    }

    /// EscapedPath.
    pub fn escaped_path(&self) -> Vec<u8> {
        if !self.raw_path.is_empty()
            && valid_encoded(&self.raw_path, Mode::Path)
            && unescape(&self.raw_path, Mode::Path).is_ok_and(|p| p == self.path)
        {
            return self.raw_path.clone();
        }
        if self.path == b"*" {
            return b"*".to_vec();
        }
        escape(&self.path, Mode::Path)
    }

    fn escaped_fragment(&self) -> Vec<u8> {
        if !self.raw_fragment.is_empty()
            && valid_encoded(&self.raw_fragment, Mode::Fragment)
            && unescape(&self.raw_fragment, Mode::Fragment).is_ok_and(|f| f == self.fragment)
        {
            return self.raw_fragment.clone();
        }
        escape(&self.fragment, Mode::Fragment)
    }

    /// URL.String.
    pub fn string(&self) -> Vec<u8> {
        let mut buf = Vec::new();
        if !self.scheme.is_empty() {
            buf.extend(&self.scheme);
            buf.push(b':');
        }
        if !self.opaque.is_empty() {
            buf.extend(&self.opaque);
        } else {
            if (!self.scheme.is_empty() || !self.host.is_empty() || self.user.is_some())
                && !(self.omit_host && self.host.is_empty() && self.user.is_none())
            {
                if !self.host.is_empty() || !self.path.is_empty() || self.user.is_some() {
                    buf.extend(b"//");
                }
                if let Some(u) = &self.user {
                    buf.extend(escape(&u.username, Mode::UserPassword));
                    if let Some(p) = &u.password {
                        buf.push(b':');
                        buf.extend(escape(p, Mode::UserPassword));
                    }
                    buf.push(b'@');
                }
                if !self.host.is_empty() {
                    buf.extend(escape(&self.host, Mode::Host));
                }
            }
            let mut path = self.escaped_path();
            if self.omit_host
                && self.host.is_empty()
                && self.user.is_none()
                && path.starts_with(b"//")
            {
                buf.extend(b"%2F");
                path.remove(0);
            }
            if !path.is_empty() && path[0] != b'/' && !self.host.is_empty() {
                buf.push(b'/');
            }
            if buf.is_empty() {
                let seg = match find(&path, b'/') {
                    Some(i) => &path[..i],
                    None => &path[..],
                };
                if find(seg, b':').is_some() {
                    buf.extend(b"./");
                }
            }
            buf.extend(path);
        }
        if self.force_query || !self.raw_query.is_empty() {
            buf.push(b'?');
            buf.extend(&self.raw_query);
        }
        if !self.fragment.is_empty() {
            buf.push(b'#');
            buf.extend(self.escaped_fragment());
        }
        buf
    }

    /// URL.Hostname.
    pub fn hostname(&self) -> Vec<u8> {
        split_host_port(&self.host).0
    }

    /// URL.Port.
    pub fn port(&self) -> Vec<u8> {
        split_host_port(&self.host).1
    }

    /// URL.RequestURI.
    pub fn request_uri(&self) -> Vec<u8> {
        let mut result = self.opaque.clone();
        if result.is_empty() {
            result = self.escaped_path();
            if result.is_empty() {
                result = b"/".to_vec();
            }
        } else if result.starts_with(b"//") {
            let mut r = self.scheme.clone();
            r.push(b':');
            r.extend(result);
            result = r;
        }
        if self.force_query || !self.raw_query.is_empty() {
            result.push(b'?');
            result.extend(&self.raw_query);
        }
        result
    }

    /// URL.ResolveReference.
    pub fn resolve_reference(&self, r: &Url) -> Url {
        let mut url = r.clone();
        if r.scheme.is_empty() {
            url.scheme = self.scheme.clone();
        }
        if !r.scheme.is_empty() || !r.host.is_empty() || r.user.is_some() {
            let _ = url.set_path(&resolve_path(&r.escaped_path(), b""));
            return url;
        }
        if !r.opaque.is_empty() {
            url.user = None;
            url.host.clear();
            url.path.clear();
            return url;
        }
        if r.path.is_empty() && !r.force_query && r.raw_query.is_empty() {
            url.raw_query = self.raw_query.clone();
            if r.fragment.is_empty() {
                url.fragment = self.fragment.clone();
                url.raw_fragment = self.raw_fragment.clone();
            }
        }
        if r.path.is_empty() && !self.opaque.is_empty() {
            url.opaque = self.opaque.clone();
            url.user = None;
            url.host.clear();
            url.path.clear();
            return url;
        }
        url.host = self.host.clone();
        url.user = self.user.clone();
        let _ = url.set_path(&resolve_path(&self.escaped_path(), &r.escaped_path()));
        url
    }

    /// URL.Parse(ref): None where Go fails.
    pub fn parse_ref(&self, r: &[u8]) -> Option<Url> {
        parse(r).map(|u| self.resolve_reference(&u))
    }
}

/// validEncoded.
fn valid_encoded(s: &[u8], mode: Mode) -> bool {
    s.iter().all(|&c| {
        matches!(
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
                | b'@'
                | b'['
                | b']'
                | b'%'
        ) || !should_escape(c, mode)
    })
}

/// splitHostPort (url's, not net's).
fn split_host_port(host_port: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let mut host = host_port;
    let mut port: &[u8] = b"";
    if let Some(colon) = rfind(host, b':')
        && valid_optional_port(&host[colon..])
    {
        port = &host[colon + 1..];
        host = &host[..colon];
    }
    if host.len() >= 2 && host[0] == b'[' && host[host.len() - 1] == b']' {
        host = &host[1..host.len() - 1];
    }
    (host.to_vec(), port.to_vec())
}

/// resolvePath.
fn resolve_path(base: &[u8], r: &[u8]) -> Vec<u8> {
    let full: Vec<u8> = if r.is_empty() {
        base.to_vec()
    } else if r[0] != b'/' {
        let i = rfind(base, b'/').map_or(0, |i| i + 1);
        let mut f = base[..i].to_vec();
        f.extend(r);
        f
    } else {
        r.to_vec()
    };
    if full.is_empty() {
        return Vec::new();
    }
    let mut dst = vec![b'/'];
    let mut first = true;
    let mut remaining: &[u8] = &full;
    let mut elem: &[u8];
    loop {
        let found = match find(remaining, b'/') {
            Some(i) => {
                elem = &remaining[..i];
                remaining = &remaining[i + 1..];
                true
            }
            None => {
                elem = remaining;
                remaining = b"";
                false
            }
        };
        match elem {
            b"." => first = false,
            b".." => {
                match rfind(&dst[1..], b'/') {
                    Some(i) => dst.truncate(i + 1),
                    None => dst.truncate(1),
                }
                first = dst.len() == 1;
            }
            _ => {
                if !first {
                    dst.push(b'/');
                }
                dst.extend(elem);
                first = false;
            }
        }
        if !found {
            break;
        }
    }
    if elem == b"." || elem == b".." {
        dst.push(b'/');
    }
    if dst.len() > 1 && dst[1] == b'/' {
        dst.remove(0);
    }
    dst
}

/// url.Parse: None where Go returns an error.
pub fn parse(raw: &[u8]) -> Option<Url> {
    let (u, frag) = match find(raw, b'#') {
        Some(i) => (&raw[..i], &raw[i + 1..]),
        None => (raw, &raw[raw.len()..]),
    };
    let mut url = parse_inner(u)?;
    if !frag.is_empty() {
        url.set_fragment(frag).ok()?;
    }
    Some(url)
}

fn parse_inner(raw: &[u8]) -> Option<Url> {
    if raw.iter().any(|&b| b < b' ' || b == 0x7f) {
        return None;
    }
    let mut url = Url::default();
    if raw == b"*" {
        url.path = b"*".to_vec();
        return Some(url);
    }
    let (scheme, rest) = get_scheme(raw).ok()?;
    url.scheme = scheme.to_ascii_lowercase();
    let mut rest: &[u8] = rest;
    if rest.ends_with(b"?") && rest.iter().filter(|&&c| c == b'?').count() == 1 {
        url.force_query = true;
        rest = &rest[..rest.len() - 1];
    } else if let Some(i) = find(rest, b'?') {
        url.raw_query = rest[i + 1..].to_vec();
        rest = &rest[..i];
    }
    if !rest.starts_with(b"/") {
        if !url.scheme.is_empty() {
            url.opaque = rest.to_vec();
            return Some(url);
        }
        let seg = match find(rest, b'/') {
            Some(i) => &rest[..i],
            None => rest,
        };
        if find(seg, b':').is_some() {
            return None;
        }
    }
    if (!url.scheme.is_empty() || !rest.starts_with(b"///")) && rest.starts_with(b"//") {
        let mut authority = &rest[2..];
        rest = b"";
        if let Some(i) = find(authority, b'/') {
            rest = &authority[i..];
            authority = &authority[..i];
        }
        let (user, host) = parse_authority(&url.scheme, authority).ok()?;
        url.user = user;
        url.host = host;
    } else if !url.scheme.is_empty() && rest.starts_with(b"/") {
        url.omit_host = true;
    }
    url.set_path(rest).ok()?;
    Some(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_like_go() {
        let base = parse(b"https://Example.com/a/b/c?q=1").unwrap();
        let cases: &[(&[u8], &[u8])] = &[
            (b"img.png", b"https://Example.com/a/b/img.png"),
            (b"/x/../y.png", b"https://Example.com/y.png"),
            (b"//cdn.example.com/i.png", b"//cdn.example.com/i.png"),
            (b"../../../z", b"https://Example.com/z"),
            (b"?v=2", b"https://Example.com/a/b/c?v=2"),
            (b"", b"https://Example.com/a/b/c?q=1"),
        ];
        for (r, want) in cases {
            let got = base.parse_ref(r).unwrap().string();
            if r.starts_with(b"//") {
                assert_eq!(got, b"https://cdn.example.com/i.png");
            } else {
                assert_eq!(&got, want, "{}", String::from_utf8_lossy(r));
            }
        }
    }
}
