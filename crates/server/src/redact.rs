//! pkg.RedactSecrets and pkg.ErrText (server/pkg/redact.go): credential
//! shapes masked in error text before it reaches a 4xx body or a log.
//!
//! The patterns are Go's, with one translation: RE2's `\s` is ASCII
//! whitespace (`[\t\n\f\r ]`) while the regex crate's is Unicode, so it is
//! spelled out. Vectors from Go itself: tools/redact-vectors.go.

use regex::Regex;
use std::sync::LazyLock;

const WS: &str = r"[\t\n\f\r ]";

static CONNINFO_PASSWORD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)((?:^|[ \t])(?:ssl)?password[ \t]*=[ \t]*)(?:'(?:[^'\\\r\n]|\\[^\r\n])*(?:'|$)|(?:[^\t\n\f\r \\]|\\[^\r\n])+)"
    )
    .expect("conninfo pattern")
});
static URL_CREDENTIALS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)([a-z][a-z0-9+.-]*://)[^\t\n\f\r /@]+@").expect("url pattern")
});
static AUTHORIZATION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"(?im)((?:authorization|cookie|set-cookie){WS}*[:=]{WS}*)[^\r\n]+"
    ))
    .expect("authorization pattern")
});
static BEARER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(r"(?i)bearer{WS}+[a-z0-9._~+/=-]+")).expect("bearer pattern")
});
static JSON_SECRET: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r#"(?i)("(?:password|password_hash|authorization|cookie|token|access_token|refresh_token|api_key|apikey|secret|ticket)"{WS}*:{WS}*")(?:[^"\\\r\n]|\\[^\r\n])*""#
    ))
    .expect("json secret pattern")
});

const SECRET_PARAMS: [&str; 7] = [
    "authtoken=",
    "password=",
    "apikey=",
    "api_key=",
    "secret=",
    "token=",
    "ticket=",
];
const VALUE_TERMINATORS: &[char] = &['&', '"', '\'', ' ', '\t', '\r', '\n'];

/// pkg.RedactSecrets.
pub fn redact_secrets(s: &str) -> String {
    if !s.contains([':', '=', '?', '"']) && !go_lower(s).contains("bearer") {
        return s.to_string();
    }
    let mut s = s.to_string();
    if go_lower(&s).contains("password") {
        s = CONNINFO_PASSWORD.replace_all(&s, "${1}***").into_owned();
    }
    s = URL_CREDENTIALS.replace_all(&s, "${1}***@").into_owned();
    s = AUTHORIZATION.replace_all(&s, "${1}***").into_owned();
    s = BEARER.replace_all(&s, "Bearer ***").into_owned();
    s = JSON_SECRET.replace_all(&s, "${1}***\"").into_owned();
    for key in SECRET_PARAMS {
        s = redact_param(&s, key);
    }
    s
}

/// strings.ToLower, for the containment checks only: Go lowers every
/// letter with unicode.ToLower, which can only add an ASCII "bearer" or
/// "password" where the Kelvin sign is not involved (it has no letter of
/// either word), so lowering per char is enough.
fn go_lower(s: &str) -> String {
    s.chars().flat_map(char::to_lowercase).collect()
}

/// redactParam: every `key<value>` becomes `key***`, the value ending at the
/// first terminator. The window compare is ASCII case-insensitive: a window
/// of len(key) bytes holding any non-ASCII byte has fewer runes than the key
/// (or decodes to U+FFFD), so strings.EqualFold cannot match it.
fn redact_param(s: &str, key: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    let mut matched = false;
    loop {
        let Some(i) = index_fold(rest, key) else {
            if !matched {
                return s.to_string();
            }
            out.push_str(rest);
            return out;
        };
        matched = true;
        out.push_str(&rest[..i + key.len()]);
        out.push_str("***");
        let value = &rest[i + key.len()..];
        match value.find(VALUE_TERMINATORS) {
            Some(end) => rest = &value[end..],
            None => return out,
        }
    }
}

fn index_fold(s: &str, key: &str) -> Option<usize> {
    let b = s.as_bytes();
    let k = key.as_bytes();
    (0..=b.len().checked_sub(k.len())?).find(|&i| b[i..i + k.len()].eq_ignore_ascii_case(k))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// tools/redact-vectors.go: pkg.RedactSecrets.
    #[test]
    fn redacts_like_go() {
        let vectors = include_str!("../tests/redact_go_vectors.txt");
        let mut n = 0;
        for line in vectors.lines().filter(|l| !l.is_empty()) {
            let (input, want) = line.split_once('\t').unwrap();
            let input = String::from_utf8(hex::decode(input).unwrap()).unwrap();
            let want = String::from_utf8(hex::decode(want).unwrap()).unwrap();
            assert_eq!(redact_secrets(&input), want, "{input:?}");
            n += 1;
        }
        assert!(n > 40, "{n}");
    }
}
