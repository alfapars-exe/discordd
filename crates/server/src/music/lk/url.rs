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
    let u = gourl::parse(prefix.as_bytes())
        .ok_or_else(|| format!("parse {}: invalid URL", quote(prefix)))?;
    if u.host.is_empty() {
        return Err(format!(
            "invalid parameter: server url {} has no host",
            quote(&redacted(&u))
        ));
    }
    let mut j = join_path(&u, path);
    j.raw_query = raw_query.as_bytes().to_vec();
    Ok(String::from_utf8_lossy(&j.string()).into_owned())
}

/// The URL signalTransportWebSocket.Join dials ("/rtc").
pub fn join_url(prefix: &str) -> Result<String, String> {
    if prefix.is_empty() {
        return Err(ERR_URL_NOT_PROVIDED.into());
    }
    build(&to_ws(prefix), "/rtc", &query(false, ""))
}

/// The URL of a resume (Reconnect with reconnect=1 and the SID).
pub fn resume_url(prefix: &str, participant_sid: &str) -> Result<String, String> {
    if prefix.is_empty() {
        return Err(ERR_URL_NOT_PROVIDED.into());
    }
    build(&to_ws(prefix), "/rtc", &query(true, participant_sid))
}

/// The URL of HTTPRequestForValidate ("/rtc/validate"): the join's query,
/// or after a failed resume the resume's (reconnect=1 and the SID).
pub fn validate_url(
    prefix: &str,
    reconnect: bool,
    participant_sid: &str,
) -> Result<String, String> {
    if prefix.is_empty() {
        return Err(ERR_URL_NOT_PROVIDED.into());
    }
    build(
        &to_http(prefix),
        "/rtc/validate",
        &query(reconnect, participant_sid),
    )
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
                "validate" => validate_url(&input, false, ""),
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
