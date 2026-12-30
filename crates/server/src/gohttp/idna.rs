//! The two IDNA conversions net/http applies to a request's host
//! (golang.org/x/net/idna as vendored in Go 1.27.5):
//!
//! - `punycode_host_port` is httpguts.PunycodeHostPort: the `Host` header
//!   (and the absolute request target through a proxy). It uses the raw
//!   `idna.ToASCII` (the Punycode profile: no mapping, no validation), so
//!   the labels are encoded exactly as written.
//! - `lookup_to_ascii` is `idna.Lookup.ToASCII`: the address handed to the
//!   dialer and the TLS server name (canonicalAddr / idnaASCIIFromURL), and
//!   the NO_PROXY domain entries. UTS #46 non-transitional with STD3 rules,
//!   CheckHyphens, CheckJoiners and the Bidi rule; the mapping tables come
//!   from the `idna` crate, which `url` already links.

const BASE: i32 = 36;
const DAMP: i32 = 700;
const INITIAL_BIAS: i32 = 72;
const INITIAL_N: i32 = 128;
const SKEW: i32 = 38;
const TMAX: i32 = 26;
const TMIN: i32 = 1;
const MAX_PUNYCODE_LEN: usize = 256;
const ACE_PREFIX: &str = "xn--";

fn adapt(mut delta: i32, num_points: i32, first_time: bool) -> i32 {
    if first_time {
        delta /= DAMP;
    } else {
        delta /= 2;
    }
    delta += delta / num_points;
    let mut k = 0;
    while delta > ((BASE - TMIN) * TMAX) / 2 {
        delta /= BASE - TMIN;
        k += BASE;
    }
    k + (BASE - TMIN + 1) * delta / (delta + SKEW)
}

fn madd(a: i32, b: i32, c: i32) -> Option<i32> {
    let p = i64::from(b) * i64::from(c);
    if p > i64::from(i32::MAX) - i64::from(a) {
        return None;
    }
    Some(a + p as i32)
}

fn encode_digit(d: i32) -> u8 {
    if d < 26 {
        b'a' + d as u8
    } else {
        b'0' + (d - 26) as u8
    }
}

fn decode_digit(x: u8) -> Option<i32> {
    match x {
        b'0'..=b'9' => Some(i32::from(x - b'0') + 26),
        b'A'..=b'Z' => Some(i32::from(x - b'A')),
        b'a'..=b'z' => Some(i32::from(x - b'a')),
        _ => None,
    }
}

/// punycode.go `decode`: the label after "xn--".
fn decode(encoded: &str) -> Option<String> {
    if encoded.is_empty() {
        return Some(String::new());
    }
    let bytes = encoded.as_bytes();
    let mut pos = encoded.rfind('-').map_or(0, |i| i + 1);
    if pos == 1 {
        return None;
    }
    if pos == bytes.len() {
        let head = &encoded[..encoded.len() - 1];
        if head.chars().count() > MAX_PUNYCODE_LEN {
            return None;
        }
        return Some(head.to_string());
    }
    let mut output: Vec<char> = Vec::new();
    if pos != 0 {
        for r in encoded[..pos - 1].chars() {
            if output.len() >= MAX_PUNYCODE_LEN {
                return None;
            }
            output.push(r);
        }
    }
    let (mut i, mut n, mut bias) = (0i32, INITIAL_N, INITIAL_BIAS);
    while pos < bytes.len() {
        let (old_i, mut w) = (i, 1i32);
        let mut k = BASE;
        loop {
            if pos == bytes.len() {
                return None;
            }
            let digit = decode_digit(bytes[pos])?;
            pos += 1;
            i = madd(i, digit, w)?;
            let t = if k <= bias {
                TMIN
            } else if k >= bias + TMAX {
                TMAX
            } else {
                k - bias
            };
            if digit < t {
                break;
            }
            w = madd(0, w, BASE - t)?;
            k += BASE;
        }
        if output.len() >= MAX_PUNYCODE_LEN {
            return None;
        }
        let x = output.len() as i32 + 1;
        bias = adapt(i - old_i, x, old_i == 0);
        n = n.checked_add(i / x)?;
        i %= x;
        let c = char::from_u32(u32::try_from(n).ok()?);
        // Go stores any rune up to utf8.MaxRune; a surrogate becomes U+FFFD
        // when the runes are turned into a string.
        output.insert(i as usize, c.unwrap_or('\u{fffd}'));
        if n > 0x10ffff {
            return None;
        }
        i += 1;
    }
    Some(output.into_iter().collect())
}

/// punycode.go `encode` with the "xn--" prefix. None where Go errors.
fn encode(s: &str) -> Option<String> {
    let mut output: Vec<u8> = ACE_PREFIX.as_bytes().to_vec();
    let (mut delta, mut n, mut bias) = (0i32, INITIAL_N, INITIAL_BIAS);
    let (mut b, mut remaining) = (0i32, 0i32);
    let mut input: Vec<i32> = Vec::new();
    for r in s.chars() {
        // unicode16: U+FFFD (also what an invalid byte decodes to) is A3.
        if r == '\u{fffd}' {
            return None;
        }
        if input.len() >= MAX_PUNYCODE_LEN {
            return None;
        }
        input.push(r as i32);
        if (r as u32) < 0x80 {
            b += 1;
            output.push(r as u8);
        } else {
            remaining += 1;
        }
    }
    let mut h = b;
    if b > 0 {
        output.push(b'-');
    }
    while remaining != 0 {
        let mut m = i32::MAX;
        for &r in &input {
            if m > r && r >= n {
                m = r;
            }
        }
        delta = madd(delta, m - n, h + 1)?;
        n = m;
        for &r in &input {
            if r < n {
                delta = delta.checked_add(1)?;
                continue;
            }
            if r > n {
                continue;
            }
            let mut q = delta;
            let mut k = BASE;
            loop {
                let t = if k <= bias {
                    TMIN
                } else if k >= bias + TMAX {
                    TMAX
                } else {
                    k - bias
                };
                if q < t {
                    break;
                }
                output.push(encode_digit(t + (q - t) % (BASE - t)));
                q = (q - t) / (BASE - t);
                k += BASE;
            }
            output.push(encode_digit(q));
            bias = adapt(delta, h + 1, h == b);
            delta = 0;
            h += 1;
            remaining -= 1;
        }
        delta += 1;
        n += 1;
    }
    String::from_utf8(output).ok()
}

/// `idna.ToASCII` (Punycode.process(s, true)): "xn--" labels are decoded and
/// encoded again, other non-ASCII labels encoded; Err where Go returns one.
pub fn to_ascii_raw(s: &[u8]) -> Result<Vec<u8>, ()> {
    // Go ranges over the string: an invalid byte is U+FFFD, which encode
    // refuses, so a host that is not UTF-8 is an error either way.
    let Ok(text) = std::str::from_utf8(s) else {
        return Err(());
    };
    let mut labels: Vec<String> = text.split('.').map(str::to_string).collect();
    let mut err = false;
    // labelIter skips a last label that is empty.
    let last = labels.len() - 1;
    for (i, label) in labels.iter_mut().enumerate() {
        if label.is_empty() {
            continue;
        }
        if i == last && label.is_empty() {
            continue;
        }
        if let Some(enc) = label.strip_prefix(ACE_PREFIX) {
            match decode(enc) {
                None => err = true,
                Some(u) => {
                    if !err && !u.is_empty() && u.is_ascii() {
                        err = true;
                    }
                    *label = u;
                }
            }
        }
    }
    for label in labels.iter_mut() {
        if !label.is_ascii() {
            match encode(label) {
                Some(a) => *label = a,
                None => {
                    err = true;
                }
            }
        }
    }
    if err {
        return Err(());
    }
    Ok(labels.join(".").into_bytes())
}

/// net.SplitHostPort for the forms a URL host takes: (host, port) with the
/// brackets of an IPv6 literal removed; None where Go reports an error
/// (no port, too many colons, a stray bracket).
pub fn split_host_port(hostport: &[u8]) -> Option<(Vec<u8>, Vec<u8>)> {
    let i = hostport.iter().rposition(|&c| c == b':')?;
    let (host, port) = if hostport.first() == Some(&b'[') {
        let end = hostport.iter().position(|&c| c == b']')?;
        if end + 1 != i {
            return None;
        }
        (&hostport[1..end], &hostport[i + 1..])
    } else {
        let host = &hostport[..i];
        if host.contains(&b':') {
            return None;
        }
        (host, &hostport[i + 1..])
    };
    if host.contains(&b'[') || host.contains(&b']') || port.contains(&b'[') || port.contains(&b']')
    {
        return None;
    }
    Some((host.to_vec(), port.to_vec()))
}

/// net.JoinHostPort.
pub fn join_host_port(host: &[u8], port: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(host.len() + port.len() + 3);
    if host.contains(&b':') || host.contains(&b'%') {
        out.push(b'[');
        out.extend(host);
        out.push(b']');
    } else {
        out.extend(host);
    }
    out.push(b':');
    out.extend(port);
    out
}

/// httpguts.PunycodeHostPort.
pub fn punycode_host_port(v: &[u8]) -> Result<Vec<u8>, ()> {
    if v.is_ascii() {
        return Ok(v.to_vec());
    }
    match split_host_port(v) {
        Some((host, port)) => {
            let host = to_ascii_raw(&host)?;
            if port.is_empty() {
                return Ok(host);
            }
            Ok(join_host_port(&host, &port))
        }
        None => to_ascii_raw(v),
    }
}

/// net/http's idnaASCII: an ASCII name as it is, anything else through
/// `idna.Lookup.ToASCII`. Err where Go returns an error (its callers then
/// keep the name as written).
pub fn lookup_to_ascii(v: &[u8]) -> Result<Vec<u8>, ()> {
    if v.is_ascii() {
        return Ok(v.to_vec());
    }
    use ::idna::uts46::{AsciiDenyList, DnsLength, Hyphens, Uts46};
    Uts46::new()
        .to_ascii(v, AsciiDenyList::STD3, Hyphens::Check, DnsLength::Ignore)
        .map(|s| s.into_owned().into_bytes())
        .map_err(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_punycode() {
        assert_eq!(
            to_ascii_raw("bücher.example".as_bytes()).unwrap(),
            b"xn--bcher-kva.example"
        );
        assert_eq!(
            to_ascii_raw("Bücher.example.".as_bytes()).unwrap(),
            b"xn--Bcher-kva.example."
        );
        assert_eq!(
            to_ascii_raw("日本語.jp".as_bytes()).unwrap(),
            b"xn--wgv71a119e.jp"
        );
        assert!(to_ascii_raw(b"a\xff.b").is_err());
        assert_eq!(
            punycode_host_port("bücher.example:8080".as_bytes()).unwrap(),
            b"xn--bcher-kva.example:8080"
        );
        assert_eq!(
            punycode_host_port(b"plain.example:80").unwrap(),
            b"plain.example:80"
        );
    }

    #[test]
    fn host_port_forms() {
        assert_eq!(
            split_host_port(b"[::1]:80"),
            Some((b"::1".to_vec(), b"80".to_vec()))
        );
        assert_eq!(split_host_port(b"h:"), Some((b"h".to_vec(), Vec::new())));
        assert_eq!(split_host_port(b"h"), None);
        assert_eq!(split_host_port(b"::1"), None);
        assert_eq!(join_host_port(b"::1", b"443"), b"[::1]:443");
        assert_eq!(join_host_port(b"h", b"80"), b"h:80");
    }
}
