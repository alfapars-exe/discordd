//! pkg/ratelimit: the fixed-window LoginRateLimiter, ExtractIP with the
//! TRUSTED_PROXIES rules, and FormatRetryMessage.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::Mutex;
use std::time::{Duration, Instant};

struct Bucket {
    count: u64,
    window_start: Instant,
}

pub struct LoginRateLimiter {
    buckets: Mutex<HashMap<String, Bucket>>,
    max_attempts: u64,
    window: Duration,
}

impl LoginRateLimiter {
    pub fn new(max_attempts: u64, window: Duration) -> Self {
        LoginRateLimiter {
            buckets: Mutex::new(HashMap::new()),
            max_attempts,
            window,
        }
    }

    /// Every call counts, allowed or not; a window older than `window` restarts.
    pub fn allow(&self, key: &str) -> bool {
        let now = Instant::now();
        let mut buckets = self.buckets.lock().unwrap_or_else(|e| e.into_inner());
        match buckets.get_mut(key) {
            None => {
                buckets.insert(
                    key.to_string(),
                    Bucket {
                        count: 1,
                        window_start: now,
                    },
                );
                true
            }
            Some(b) if now.duration_since(b.window_start) > self.window => {
                b.count = 1;
                b.window_start = now;
                true
            }
            Some(b) => {
                b.count += 1;
                b.count <= self.max_attempts
            }
        }
    }

    pub fn reset(&self, key: &str) {
        self.buckets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(key);
    }

    /// int(remaining.Seconds()) + 1, or 0 without a live window.
    pub fn retry_after_seconds(&self, key: &str) -> u64 {
        let buckets = self.buckets.lock().unwrap_or_else(|e| e.into_inner());
        let Some(b) = buckets.get(key) else { return 0 };
        match self.window.checked_sub(b.window_start.elapsed()) {
            Some(remaining) => remaining.as_secs() + 1,
            None => 0,
        }
    }

    /// The minute sweep of cleanupLoop.
    pub fn cleanup(&self) {
        let now = Instant::now();
        self.buckets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|_, b| now.duration_since(b.window_start) <= self.window);
    }
}

struct MessageBucket {
    /// Send times inside the sliding window, oldest first.
    times: Vec<Instant>,
    cooldown_until: Option<Instant>,
}

impl MessageBucket {
    fn prune(&mut self, now: Instant, window: Duration) {
        let keep = self
            .times
            .iter()
            .position(|t| now.saturating_duration_since(*t) < window)
            .unwrap_or(self.times.len());
        self.times.drain(..keep);
    }
}

/// pkg/ratelimit.MessageRateLimiter: a sliding window per key with an
/// optional cooldown once the window is full.
pub struct MessageRateLimiter {
    buckets: Mutex<HashMap<String, MessageBucket>>,
    max: usize,
    window: Duration,
    cooldown: Duration,
}

impl MessageRateLimiter {
    pub fn new(max: usize, window: Duration, cooldown: Duration) -> Self {
        MessageRateLimiter {
            buckets: Mutex::new(HashMap::new()),
            max,
            window,
            cooldown,
        }
    }

    pub fn allow(&self, key: &str) -> bool {
        let now = Instant::now();
        let mut buckets = self.buckets.lock().unwrap_or_else(|e| e.into_inner());
        let Some(b) = buckets.get_mut(key) else {
            buckets.insert(
                key.to_string(),
                MessageBucket {
                    times: vec![now],
                    cooldown_until: None,
                },
            );
            return true;
        };
        if let Some(until) = b.cooldown_until {
            if now < until {
                return false;
            }
            b.times.clear();
            b.cooldown_until = None;
        }
        b.prune(now, self.window);
        if b.times.len() >= self.max {
            if !self.cooldown.is_zero() {
                b.cooldown_until = Some(now + self.cooldown);
            }
            return false;
        }
        b.times.push(now);
        true
    }

    /// CooldownSeconds: int(remaining.Seconds()) + 1, or 0.
    pub fn cooldown_seconds(&self, key: &str) -> u64 {
        let now = Instant::now();
        let mut buckets = self.buckets.lock().unwrap_or_else(|e| e.into_inner());
        let Some(b) = buckets.get_mut(key) else {
            return 0;
        };
        if let Some(until) = b.cooldown_until {
            return match until.checked_duration_since(now) {
                Some(d) if !d.is_zero() => d.as_secs() + 1,
                _ => 0,
            };
        }
        b.prune(now, self.window);
        if b.times.len() < self.max {
            return 0;
        }
        match (b.times[0] + self.window).checked_duration_since(now) {
            Some(d) if !d.is_zero() => d.as_secs() + 1,
            _ => 0,
        }
    }

    /// The 30-second sweep of cleanupLoop.
    pub fn cleanup(&self) {
        let now = Instant::now();
        let mut buckets = self.buckets.lock().unwrap_or_else(|e| e.into_inner());
        buckets.retain(|_, b| {
            b.prune(now, self.window);
            let cooled = b.cooldown_until.is_none_or(|u| now > u);
            !(b.times.is_empty() && cooled)
        });
    }
}

pub fn format_retry_message(seconds: u64) -> String {
    if seconds >= 60 {
        format!("{} minute(s)", seconds / 60)
    } else {
        format!("{seconds} second(s)")
    }
}

/// A CIDR prefix of TRUSTED_PROXIES.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Prefix {
    addr: IpAddr,
    bits: u8,
}

impl Prefix {
    fn contains(&self, ip: IpAddr) -> bool {
        match (self.addr, ip) {
            (IpAddr::V4(net), IpAddr::V4(ip)) => {
                let mask = u32::MAX.checked_shl(32 - u32::from(self.bits)).unwrap_or(0);
                u32::from(net) & mask == u32::from(ip) & mask
            }
            (IpAddr::V6(net), IpAddr::V6(ip)) => {
                let mask = u128::MAX
                    .checked_shl(128 - u32::from(self.bits))
                    .unwrap_or(0);
                u128::from(net) & mask == u128::from(ip) & mask
            }
            _ => false,
        }
    }
}

pub fn default_trusted_proxies() -> Vec<Prefix> {
    vec![
        Prefix {
            addr: IpAddr::V4([127, 0, 0, 0].into()),
            bits: 8,
        },
        Prefix {
            addr: IpAddr::V6(std::net::Ipv6Addr::LOCALHOST),
            bits: 128,
        },
    ]
}

/// netip.ParseAddr: no zones accepted by HiChat's proxies, IPv4 in dotted
/// decimal without leading zeros (Rust's parser agrees on both).
fn parse_addr(s: &str) -> Option<IpAddr> {
    s.parse().ok()
}

/// SetTrustedProxies over the comma-split TRUSTED_PROXIES value.
pub fn parse_trusted_proxies(raw: &str) -> Result<Vec<Prefix>, String> {
    let mut parsed = Vec::new();
    for item in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let q = crate::social::go_quote(item);
        // netip.ParsePrefix splits at the last slash (netip.go:1358-1390).
        match item.rsplit_once('/') {
            None => {
                let addr =
                    parse_addr(item).ok_or_else(|| format!("invalid trusted proxy IP {q}"))?;
                let bits = if addr.is_ipv6() { 128 } else { 32 };
                parsed.push(Prefix { addr, bits });
            }
            Some((addr, bits)) => {
                let bad = |msg: &str| {
                    if msg.is_empty() {
                        format!("invalid trusted proxy CIDR {q}")
                    } else {
                        format!("invalid trusted proxy CIDR {q}: netip.ParsePrefix({q}): {msg}")
                    }
                };
                // ParseAddr's own messages are not ported: the error stops
                // at the value.
                let addr = parse_addr(addr).ok_or_else(|| bad(""))?;
                let max = if addr.is_ipv6() { 128 } else { 32 };
                let bad_bits = || {
                    bad(&format!(
                        "bad bits after slash: {}",
                        crate::social::go_quote(bits)
                    ))
                };
                if bits.is_empty()
                    || !bits.bytes().all(|c| c.is_ascii_digit())
                    || (bits.len() > 1 && bits.starts_with('0'))
                {
                    return Err(bad_bits());
                }
                // strconv.Atoi: out of int range is a parse error.
                let bits: u64 = bits.parse().map_err(|_| bad_bits())?;
                if bits > max {
                    return Err(bad("prefix length out of range"));
                }
                parsed.push(Prefix {
                    addr,
                    bits: bits as u8,
                });
            }
        }
    }
    if parsed.is_empty() {
        parsed = default_trusted_proxies();
    }
    Ok(parsed)
}

/// parseHostAddr: optional brackets, then an address, IPv4-mapped unmapped.
fn host_addr(host: &str) -> Option<IpAddr> {
    let host = host.trim();
    let host = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    parse_addr(host).map(|a| match a {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(a),
        v4 => v4,
    })
}

/// ExtractIP. `peer` is the TCP peer; headers are honoured only from a
/// trusted proxy. Go keys by the textual peer host, which for a TCP peer is
/// the address without port (IPv6 without brackets).
pub fn extract_ip(
    peer: Option<SocketAddr>,
    forwarded_for: Option<&str>,
    real_ip: Option<&str>,
    trusted: &[Prefix],
) -> String {
    let peer_host = peer.map(|p| p.ip().to_string()).unwrap_or_default();
    let is_trusted = |a: IpAddr| trusted.iter().any(|p| p.contains(a));
    if host_addr(&peer_host).is_some_and(is_trusted) {
        if let Some(xff) = forwarded_for.filter(|v| !v.is_empty()) {
            let parts: Vec<&str> = xff.split(',').collect();
            for part in parts.iter().rev() {
                let candidate = part.trim();
                if candidate.is_empty() {
                    continue;
                }
                match host_addr(candidate) {
                    None => return candidate.to_string(),
                    Some(a) if !is_trusted(a) => return candidate.to_string(),
                    Some(_) => {}
                }
            }
            let leftmost = parts[0].trim();
            if !leftmost.is_empty() {
                return leftmost.to_string();
            }
        }
        if let Some(xri) = real_ip.filter(|v| !v.is_empty()) {
            return xri.trim().to_string();
        }
    }
    peer_host
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_counts_every_attempt() {
        let rl = LoginRateLimiter::new(3, Duration::from_secs(600));
        assert!(rl.allow("ip") && rl.allow("ip") && rl.allow("ip"));
        assert!(!rl.allow("ip"));
        let retry = rl.retry_after_seconds("ip");
        assert!((599..=600).contains(&retry), "{retry}");
        assert_eq!(format_retry_message(retry), "10 minute(s)");
        rl.reset("ip");
        assert!(rl.allow("ip"));
        assert_eq!(format_retry_message(42), "42 second(s)");
    }

    #[test]
    fn forwarded_headers_only_from_trusted_peers() {
        let trusted = default_trusted_proxies();
        let local: SocketAddr = "127.0.0.1:5000".parse().unwrap();
        let remote: SocketAddr = "203.0.113.9:5000".parse().unwrap();
        assert_eq!(
            extract_ip(Some(local), Some("198.51.100.1, 127.0.0.1"), None, &trusted),
            "198.51.100.1"
        );
        assert_eq!(
            extract_ip(Some(remote), Some("198.51.100.1"), None, &trusted),
            "203.0.113.9"
        );
        assert_eq!(
            extract_ip(Some(local), None, Some(" 10.0.0.1 "), &trusted),
            "10.0.0.1"
        );
        assert_eq!(
            extract_ip(Some(local), Some("127.0.0.2, ::1"), None, &trusted),
            "127.0.0.2"
        );
        assert_eq!(extract_ip(Some(local), None, None, &trusted), "127.0.0.1");
        let v6: SocketAddr = "[::1]:80".parse().unwrap();
        assert_eq!(extract_ip(Some(v6), None, None, &[]), "::1");
    }

    #[test]
    fn trusted_proxy_list() {
        assert_eq!(
            parse_trusted_proxies("").unwrap(),
            default_trusted_proxies()
        );
        let p = parse_trusted_proxies("10.0.0.0/8, 192.168.1.1").unwrap();
        assert!(p[0].contains("10.9.8.7".parse().unwrap()));
        assert!(!p[1].contains("192.168.1.2".parse().unwrap()));
        assert!(parse_trusted_proxies("10.0.0.0/33").is_err());
        assert!(parse_trusted_proxies("nope").is_err());
        // fmt.Errorf("invalid trusted proxy CIDR %q: %w", raw, netip.ParsePrefix's error),
        // as Go 1.27.5 prints them.
        for (raw, want) in [
            (
                "10.0.0.0/33",
                r#"invalid trusted proxy CIDR "10.0.0.0/33": netip.ParsePrefix("10.0.0.0/33"): prefix length out of range"#,
            ),
            (
                "10.0.0.0/300",
                r#"invalid trusted proxy CIDR "10.0.0.0/300": netip.ParsePrefix("10.0.0.0/300"): prefix length out of range"#,
            ),
            (
                "10.0.0.0/08",
                r#"invalid trusted proxy CIDR "10.0.0.0/08": netip.ParsePrefix("10.0.0.0/08"): bad bits after slash: "08""#,
            ),
            (
                "10.0.0.0/",
                r#"invalid trusted proxy CIDR "10.0.0.0/": netip.ParsePrefix("10.0.0.0/"): bad bits after slash: """#,
            ),
            (
                "::1/129",
                r#"invalid trusted proxy CIDR "::1/129": netip.ParsePrefix("::1/129"): prefix length out of range"#,
            ),
        ] {
            assert_eq!(parse_trusted_proxies(raw).unwrap_err(), want, "{raw}");
        }
    }
}
