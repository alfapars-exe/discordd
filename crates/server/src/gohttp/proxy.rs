//! golang.org/x/net/http/httpproxy as net/http's ProxyFromEnvironment uses
//! it: HTTP_PROXY, HTTPS_PROXY and NO_PROXY (or their lower-case names),
//! read once; a request to `localhost` or a loopback address is never
//! proxied; NO_PROXY takes `*`, IP addresses, CIDR ranges and domain names,
//! each with an optional port.

use super::idna;
use crate::msgextras::gourl::{self, Url};
use std::net::IpAddr;

/// httpproxy.Config.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Env {
    pub http_proxy: String,
    pub https_proxy: String,
    pub no_proxy: String,
    pub cgi: bool,
}

impl Env {
    /// httpproxy.FromEnvironment.
    pub fn from_environment() -> Env {
        let any = |names: [&str; 2]| {
            names
                .iter()
                .filter_map(|n| std::env::var(n).ok())
                .find(|v| !v.is_empty())
                .unwrap_or_default()
        };
        Env {
            http_proxy: any(["HTTP_PROXY", "http_proxy"]),
            https_proxy: any(["HTTPS_PROXY", "https_proxy"]),
            no_proxy: any(["NO_PROXY", "no_proxy"]),
            cgi: std::env::var("REQUEST_METHOD").is_ok_and(|v| !v.is_empty()),
        }
    }
}

enum Matcher {
    All,
    Cidr(IpAddr, u8),
    Ip(IpAddr, String),
    Domain {
        host: String,
        port: String,
        match_host: bool,
    },
}

/// httpproxy's `config`: the parsed proxies and the NO_PROXY matchers.
pub struct Config {
    cgi: bool,
    https_proxy: Option<Url>,
    http_proxy: Option<Url>,
    ip_matchers: Vec<Matcher>,
    domain_matchers: Vec<Matcher>,
}

/// parseProxy: a value that does not parse as a URL with a scheme and a
/// host is read again as `http://value`.
fn parse_proxy(proxy: &str) -> Option<Url> {
    if proxy.is_empty() {
        return None;
    }
    let parsed = gourl::parse(proxy.as_bytes());
    match &parsed {
        Some(u) if !u.scheme.is_empty() && !u.host.is_empty() => {}
        _ => {
            let mut with_scheme = b"http://".to_vec();
            with_scheme.extend(proxy.as_bytes());
            if let Some(u) = gourl::parse(&with_scheme) {
                return Some(u);
            }
        }
    }
    parsed
}

/// net.ParseIP: dotted IPv4 or IPv6 without a zone.
fn parse_ip(s: &str) -> Option<IpAddr> {
    s.parse::<IpAddr>().ok()
}

/// netip.ParseAddr for a host: an IPv6 zone is accepted and dropped (the
/// loopback and matcher checks look at the address only).
fn parse_addr(s: &str) -> Option<IpAddr> {
    let bare = match s.split_once('%') {
        Some((ip, zone)) if ip.contains(':') && !zone.is_empty() => ip,
        Some(_) => return None,
        None => s,
    };
    bare.parse::<IpAddr>().ok()
}

/// net.ParseCIDR, as (network address bits compared, prefix length).
fn parse_cidr(s: &str) -> Option<(IpAddr, u8)> {
    let (addr, bits) = s.split_once('/')?;
    let ip = parse_ip(addr)?;
    if bits.is_empty() || bits.len() > 3 || !bits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n: u8 = bits.parse().ok()?;
    let max = if ip.is_ipv4() { 32 } else { 128 };
    (n <= max).then_some((ip, n))
}

fn to_v6(ip: IpAddr) -> std::net::Ipv6Addr {
    match ip {
        IpAddr::V4(v4) => v4.to_ipv6_mapped(),
        IpAddr::V6(v6) => v6,
    }
}

/// net.IP.Equal: an IPv4 address equals its IPv4-mapped IPv6 form.
fn ip_equal(a: IpAddr, b: IpAddr) -> bool {
    to_v6(a) == to_v6(b)
}

/// net.IPNet.Contains: an IPv4-mapped address is matched as IPv4, and the
/// families must agree.
fn cidr_contains(net: IpAddr, bits: u8, ip: IpAddr) -> bool {
    let unmap = |ip: IpAddr| match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
        v4 => v4,
    };
    match (unmap(net), unmap(ip)) {
        (IpAddr::V4(n), IpAddr::V4(i)) => {
            // A mapped network keeps its 128-bit prefix length in Go.
            let bits = if net.is_ipv6() {
                bits.saturating_sub(96)
            } else {
                bits
            };
            let mask = if bits == 0 {
                0
            } else {
                u32::MAX << (32 - u32::from(bits.min(32)))
            };
            u32::from(n) & mask == u32::from(i) & mask
        }
        (IpAddr::V6(n), IpAddr::V6(i)) => {
            let mask = if bits == 0 {
                0
            } else {
                u128::MAX << (128 - u32::from(bits.min(128)))
            };
            u128::from(n) & mask == u128::from(i) & mask
        }
        _ => false,
    }
}

impl Matcher {
    fn matches(&self, host: &str, port: &str, ip: Option<IpAddr>) -> bool {
        match self {
            Matcher::All => true,
            Matcher::Cidr(net, bits) => ip.is_some_and(|ip| cidr_contains(*net, *bits, ip)),
            Matcher::Ip(want, want_port) => {
                ip.is_some_and(|ip| ip_equal(*want, ip))
                    && (want_port.is_empty() || want_port == port)
            }
            Matcher::Domain {
                host: suffix,
                port: want_port,
                match_host,
            } => {
                if ip.is_some() {
                    return false;
                }
                if host.ends_with(suffix.as_str()) || (*match_host && host == &suffix[1..]) {
                    return want_port.is_empty() || want_port == port;
                }
                false
            }
        }
    }
}

/// strings.ToLower over a str (Go lower-cases the whole value, not only
/// ASCII).
fn lower(s: &str) -> String {
    s.chars()
        .map(|c| c.to_lowercase().next().unwrap_or(c))
        .collect()
}

impl Config {
    /// Config.ProxyFunc's init.
    pub fn new(env: &Env) -> Config {
        let mut c = Config {
            cgi: env.cgi,
            http_proxy: parse_proxy(&env.http_proxy),
            https_proxy: parse_proxy(&env.https_proxy),
            ip_matchers: Vec::new(),
            domain_matchers: Vec::new(),
        };
        for p in env.no_proxy.split(',') {
            let p = lower(p.trim());
            if p.is_empty() {
                continue;
            }
            if p == "*" {
                c.ip_matchers = vec![Matcher::All];
                c.domain_matchers = vec![Matcher::All];
                return c;
            }
            if let Some((net, bits)) = parse_cidr(&p) {
                c.ip_matchers.push(Matcher::Cidr(net, bits));
                continue;
            }
            let (mut phost, pport) = match idna::split_host_port(p.as_bytes()) {
                Some((h, port)) => {
                    if h.is_empty() {
                        continue;
                    }
                    let h = String::from_utf8_lossy(&h).into_owned();
                    let h = match h.strip_prefix('[').and_then(|r| r.strip_suffix(']')) {
                        Some(inner) => inner.to_string(),
                        None => h,
                    };
                    (h, String::from_utf8_lossy(&port).into_owned())
                }
                None => (p.clone(), String::new()),
            };
            if let Some(ip) = parse_ip(&phost) {
                c.ip_matchers.push(Matcher::Ip(ip, pport));
                continue;
            }
            if phost.is_empty() {
                continue;
            }
            if phost.starts_with("*.") {
                phost.remove(0);
            }
            let mut match_host = false;
            if !phost.starts_with('.') {
                match_host = true;
                phost.insert(0, '.');
            }
            if let Ok(v) = idna::lookup_to_ascii(phost.as_bytes()) {
                phost = String::from_utf8_lossy(&v).into_owned();
            }
            c.domain_matchers.push(Matcher::Domain {
                host: phost,
                port: pport,
                match_host,
            });
        }
        c
    }

    /// The process's proxy settings, read once (envProxyFunc).
    pub fn from_environment() -> &'static Config {
        static CONFIG: std::sync::OnceLock<Config> = std::sync::OnceLock::new();
        CONFIG.get_or_init(|| Config::new(&Env::from_environment()))
    }

    /// config.proxyForURL: the proxy for a request URL, None for a direct
    /// connection, Err for HTTP_PROXY in a CGI environment.
    pub fn proxy_for(&self, url: &Url) -> Result<Option<&Url>, String> {
        let proxy = match url.scheme.as_slice() {
            b"https" => self.https_proxy.as_ref(),
            b"http" => {
                if self.http_proxy.is_some() && self.cgi {
                    return Err("refusing to use HTTP_PROXY value in CGI environment; see golang.org/s/cgihttpproxy".into());
                }
                self.http_proxy.as_ref()
            }
            _ => None,
        };
        let Some(proxy) = proxy else {
            return Ok(None);
        };
        if !self.use_proxy(&canonical_addr(url)) {
            return Ok(None);
        }
        Ok(Some(proxy))
    }

    /// config.useProxy.
    fn use_proxy(&self, addr: &[u8]) -> bool {
        if addr.is_empty() {
            return true;
        }
        let Some((host, port)) = idna::split_host_port(addr) else {
            return false;
        };
        let host = String::from_utf8_lossy(&host).into_owned();
        let port = String::from_utf8_lossy(&port).into_owned();
        if host == "localhost" {
            return false;
        }
        let ip = parse_addr(&host);
        if ip.is_some_and(|ip| match ip {
            IpAddr::V4(v4) => v4.is_loopback(),
            IpAddr::V6(v6) => {
                v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|m| m.is_loopback())
            }
        }) {
            return false;
        }
        let addr = lower(host.trim());
        if ip.is_some() && self.ip_matchers.iter().any(|m| m.matches(&addr, &port, ip)) {
            return false;
        }
        !self
            .domain_matchers
            .iter()
            .any(|m| m.matches(&addr, &port, ip))
    }
}

/// The default port of a scheme (httpproxy's portMap, net/http's
/// schemePort): "" for anything else.
pub fn scheme_port(scheme: &[u8]) -> &'static [u8] {
    match scheme {
        b"http" => b"80",
        b"https" => b"443",
        b"socks5" | b"socks5h" => b"1080",
        _ => b"",
    }
}

/// canonicalAddr: the URL's host, IDNA-converted when it can be, always
/// with a port.
pub fn canonical_addr(url: &Url) -> Vec<u8> {
    let mut host = url.hostname();
    if let Ok(v) = idna::lookup_to_ascii(&host) {
        host = v;
    }
    let mut port = url.port();
    if port.is_empty() {
        port = scheme_port(&url.scheme).to_vec();
    }
    idna::join_host_port(&host, &port)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decide(env: &Env, url: &str) -> String {
        let c = Config::new(env);
        match c.proxy_for(&gourl::parse(url.as_bytes()).unwrap()) {
            Ok(Some(p)) => String::from_utf8_lossy(&p.string()).into_owned(),
            Ok(None) => "-".into(),
            Err(e) => format!("!{e}"),
        }
    }

    /// tests/outbound_go_vectors.txt, from tools/outbound-vectors.go.
    #[test]
    fn proxy_decisions_match_go() {
        let mut n = 0;
        for line in include_str!("../../tests/outbound_go_vectors.txt").lines() {
            let f: Vec<&str> = line.split('\t').collect();
            if f[0] != "proxy" {
                continue;
            }
            let env = Env {
                http_proxy: f[1].to_string(),
                https_proxy: f[2].to_string(),
                no_proxy: f[3].to_string(),
                cgi: f[4] == "1",
            };
            assert_eq!(decide(&env, f[5]), f[6], "{line}");
            n += 1;
        }
        assert!(n > 60, "{n} proxy vectors");
    }

    #[test]
    fn idna_matches_go() {
        let unhex = crate::gohttp::testwire::unhex;
        let mut n = 0;
        for line in include_str!("../../tests/outbound_go_vectors.txt").lines() {
            let f: Vec<&str> = line.split('\t').collect();
            if f[0] != "idna" {
                continue;
            }
            let host = unhex(f[1]);
            let show = |r: Result<Vec<u8>, ()>| {
                r.map_or("!".to_string(), |v| {
                    String::from_utf8_lossy(&v).into_owned()
                })
            };
            assert_eq!(
                show(idna::punycode_host_port(&host)),
                f[2],
                "raw {}",
                String::from_utf8_lossy(&host)
            );
            // The host the dialer is given: canonicalAddr keeps the name as
            // written where the lookup conversion refuses it.
            let dialled = idna::lookup_to_ascii(&host).unwrap_or_else(|()| host.clone());
            assert_eq!(
                String::from_utf8_lossy(&dialled),
                f[3],
                "lookup {}",
                String::from_utf8_lossy(&host)
            );
            n += 1;
        }
        assert!(n > 20, "{n} idna vectors");
    }
}
