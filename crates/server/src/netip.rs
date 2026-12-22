//! net/netip ParseAddr (Go 1.27.5, netip.go:114-370) with its error texts,
//! which TRUSTED_PROXIES' boot failure prints.

use crate::social::go_quote;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// parseAddrError.Error.
fn failed(input: &str, msg: &str, at: &str) -> String {
    let q = go_quote(input);
    if at.is_empty() {
        format!("ParseAddr({q}): {msg}")
    } else {
        format!("ParseAddr({q}): {msg} (at {})", go_quote(at))
    }
}

/// ParseAddr: the address and whether it carries a zone.
pub fn parse_addr(s: &str) -> Result<(IpAddr, bool), String> {
    match s.bytes().find(|b| matches!(b, b'.' | b':' | b'%')) {
        Some(b'.') => parse_v4_fields(s, s).map(|f| (Ipv4Addr::from(f).into(), false)),
        Some(b':') => parse_v6(s).map(|(ip, zone)| (ip.into(), zone)),
        Some(_) => Err(failed(s, "missing IPv6 address", "")),
        None => Err(failed(s, "unable to parse IP", "")),
    }
}

/// parseIPv4Fields over `s`, a part of `input`.
fn parse_v4_fields(input: &str, s: &str) -> Result<[u8; 4], String> {
    let b = s.as_bytes();
    let mut fields = [0u8; 4];
    let (mut val, mut pos, mut digits) = (0u32, 0usize, 0usize);
    for (i, c) in b.iter().copied().enumerate() {
        if c.is_ascii_digit() {
            if digits == 1 && val == 0 {
                return Err(failed(input, "IPv4 field has octet with leading zero", ""));
            }
            val = val * 10 + u32::from(c - b'0');
            digits += 1;
            if val > 255 {
                return Err(failed(input, "IPv4 field has value >255", ""));
            }
        } else if c == b'.' {
            if i == 0 || i == b.len() - 1 || b[i - 1] == b'.' {
                return Err(failed(
                    input,
                    "IPv4 field must have at least one digit",
                    &s[i..],
                ));
            }
            if pos == 3 {
                return Err(failed(input, "IPv4 address too long", ""));
            }
            fields[pos] = val as u8;
            pos += 1;
            val = 0;
            digits = 0;
        } else {
            return Err(failed(input, "unexpected character", &s[i..]));
        }
    }
    if pos < 3 {
        return Err(failed(input, "IPv4 address too short", ""));
    }
    fields[3] = val as u8;
    Ok(fields)
}

fn parse_v6(input: &str) -> Result<(Ipv6Addr, bool), String> {
    let fail = |msg: &str, at: &str| Err(failed(input, msg, at));
    let (mut s, zone) = match input.split_once('%') {
        Some((_, "")) => return fail("zone must be a non-empty string", ""),
        Some((s, _)) => (s, true),
        None => (input, false),
    };
    let mut ip = [0u8; 16];
    let mut ellipsis = None;
    if let Some(rest) = s.strip_prefix("::") {
        ellipsis = Some(0);
        s = rest;
        if s.is_empty() {
            return Ok((Ipv6Addr::UNSPECIFIED, zone));
        }
    }
    let mut i = 0;
    while i < 16 {
        // More than four digits fail before the value can pass 0xffff.
        let (mut off, mut acc) = (0, 0u32);
        for c in s.chars() {
            let Some(digit) = c.to_digit(16) else { break };
            acc = (acc << 4) + digit;
            if off > 3 {
                return fail("each group must have 4 or less digits", s);
            }
            off += 1;
        }
        if off == 0 {
            return fail("each colon-separated field must have at least one digit", s);
        }
        if s[off..].starts_with('.') {
            if ellipsis.is_none() && i != 12 {
                return fail(
                    "embedded IPv4 address must replace the final 2 fields of the address",
                    s,
                );
            }
            if i + 4 > 16 {
                return fail(
                    "too many hex fields to fit an embedded IPv4 at the end of the address",
                    s,
                );
            }
            ip[i..i + 4].copy_from_slice(&parse_v4_fields(input, s)?);
            s = "";
            i += 4;
            break;
        }
        ip[i] = (acc >> 8) as u8;
        ip[i + 1] = acc as u8;
        i += 2;
        s = &s[off..];
        if s.is_empty() {
            break;
        }
        match s.strip_prefix(':') {
            None => return fail("unexpected character, want colon", s),
            Some("") => return fail("colon must be followed by more characters", s),
            Some(rest) => s = rest,
        }
        if let Some(rest) = s.strip_prefix(':') {
            if ellipsis.is_some() {
                return fail("multiple :: in address", s);
            }
            ellipsis = Some(i);
            s = rest;
            if s.is_empty() {
                break;
            }
        }
    }
    if !s.is_empty() {
        return fail("trailing garbage after address", s);
    }
    match ellipsis {
        None if i < 16 => return fail("address string too short", ""),
        Some(_) if i >= 16 => {
            return fail("the :: must expand to at least one field of zeros", "");
        }
        Some(at) => {
            ip.copy_within(at..i, 16 - (i - at));
            ip[at..16 - (i - at)].fill(0);
        }
        None => {}
    }
    Ok((Ipv6Addr::from(ip), zone))
}

#[cfg(test)]
mod tests {
    use super::*;

    // [input, address bytes in hex, ParseAddr's error, ParsePrefix(input +
    // "/8")'s error], printed by Go 1.27.5.
    #[test]
    fn addresses_and_errors_match_go() {
        let mut n = 0;
        for line in include_str!("../tests/netip_go_vectors.jsonl").lines() {
            let v: Vec<String> = serde_json::from_str(line).unwrap();
            let [input, hex, err, prefix_err] = &v[..] else {
                panic!("{line}")
            };
            match parse_addr(input) {
                Ok((ip, _)) => {
                    assert_eq!(err, "", "{input:?}");
                    let bytes = match ip {
                        IpAddr::V4(a) => a.octets().to_vec(),
                        IpAddr::V6(a) => a.octets().to_vec(),
                    };
                    assert_eq!(&hex::encode(bytes), hex, "{input:?}");
                }
                Err(e) => assert_eq!(&e, err, "{input:?}"),
            }
            // The same through TRUSTED_PROXIES, where an item is trimmed
            // and an empty one skipped.
            if !input.is_empty() {
                use crate::ratelimit::parse_trusted_proxies;
                let q = go_quote(input);
                let want =
                    (!err.is_empty()).then(|| format!("invalid trusted proxy IP {q}: {err}"));
                assert_eq!(parse_trusted_proxies(input).err(), want, "{input:?}");
                let cidr = format!("{input}/8");
                let want = (!prefix_err.is_empty()).then(|| {
                    format!(
                        "invalid trusted proxy CIDR {}: {prefix_err}",
                        go_quote(&cidr)
                    )
                });
                assert_eq!(parse_trusted_proxies(&cidr).err(), want, "{cidr:?}");
            }
            n += 1;
        }
        assert_eq!(n, 43);
    }
}
