//! http.ProxyFromEnvironment: golang.org/x/net/http/httpproxy as Go 1.27.5
//! vendors it (src/vendor/golang.org/x/net/http/httpproxy/proxy.go).
//!
//! `Config::from_environment` reads HTTP_PROXY, HTTPS_PROXY and NO_PROXY,
//! the upper-case name first and the lower-case one when that is empty.
//! `Config::proxy_func` parses them once, as `config.init` does, and
//! `ProxyFunc::proxy_for` is `config.proxyForURL`: the proxy a request URL
//! goes through, or none.
//!
//! NO_PROXY is a comma-separated list; each entry is trimmed and lowered:
//!
//! - `*` alone turns every proxy off;
//! - `1.2.3.0/24`, `fd00::/8`: an address range, matched against a host that
//!   is an IP address, whatever the port;
//! - `1.2.3.4`, `1.2.3.4:80`, `[::1]:80`: one address, and one port when
//!   the entry names it;
//! - `example.com`, `example.com:8443`: that host and every subdomain;
//! - `.example.com`, `*.example.com`: subdomains only;
//! - a host named `localhost` or a loopback address never uses a proxy.
//!
//! A proxy value that does not parse as a URL with a scheme and a host is
//! read again as `http://` + value; one that fails both ways is no proxy.
//!
//! A non-ASCII host name, in the request URL or in a NO_PROXY domain entry,
//! is compared in its `xn--` form, as Go's idnaASCII gives it
//! (`idna.Lookup.ToASCII`, here `gohttp::idna::lookup_to_ascii`); a name
//! that does not convert is compared as written.
//!
//! Vectors from Go: tests/httpproxy_go_vectors.json, written by
//! tools/httpproxy-vectors.go.

use crate::gohttp::idna;
use crate::msgextras::gourl::{self, Url};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// httpproxy.Config.
#[derive(Debug, Clone, Default)]
pub struct Config {
    pub http_proxy: String,
    pub https_proxy: String,
    pub no_proxy: String,
    /// REQUEST_METHOD is set: the process runs as a CGI handler.
    pub cgi: bool,
}

/// One NO_PROXY entry (the matcher interface's implementations).
#[derive(Debug)]
enum Matcher {
    /// allMatch.
    All,
    /// cidrMatch: an IPv4 range holds 4-byte addresses, an IPv6 one 16-byte
    /// addresses, as net.IPNet.Contains compares them; an address that is
    /// IPv4 in IPv6 form counts as the IPv4 address.
    Cidr4 {
        net: [u8; 4],
        mask: [u8; 4],
    },
    Cidr6 {
        net: [u8; 16],
        mask: [u8; 16],
    },
    /// ipMatch.
    Ip {
        ip: IpAddr,
        port: String,
    },
    /// domainMatch: `host` starts with a dot.
    Domain {
        host: String,
        port: String,
        match_host: bool,
    },
}

/// The 4-byte form of an address (net.IP.To4): IPv4, or IPv4 in IPv6.
fn to4(ip: &IpAddr) -> Option<[u8; 4]> {
    match ip {
        IpAddr::V4(v4) => Some(v4.octets()),
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(|v4| v4.octets()),
    }
}

fn to16(ip: &IpAddr) -> [u8; 16] {
    match ip {
        IpAddr::V4(v4) => v4.to_ipv6_mapped().octets(),
        IpAddr::V6(v6) => v6.octets(),
    }
}

impl Matcher {
    fn matches(&self, host: &str, port: &str, ip: Option<&IpAddr>) -> bool {
        match self {
            Matcher::All => true,
            Matcher::Cidr4 { net, mask } => ip.and_then(to4).is_some_and(|x| {
                x.iter()
                    .zip(net)
                    .zip(mask)
                    .all(|((a, n), m)| a & m == n & m)
            }),
            Matcher::Cidr6 { net, mask } => ip.is_some_and(|ip| {
                to4(ip).is_none()
                    && to16(ip)
                        .iter()
                        .zip(net)
                        .zip(mask)
                        .all(|((a, n), m)| a & m == n & m)
            }),
            // net.IP.Equal: an IPv4 address equals its IPv6 form.
            Matcher::Ip { ip: mine, port: p } => {
                ip.is_some_and(|ip| to16(ip) == to16(mine)) && (p.is_empty() || p == port)
            }
            Matcher::Domain {
                host: suffix,
                port: p,
                match_host,
            } => {
                ip.is_none()
                    && (host.ends_with(suffix.as_str()) || (*match_host && host == &suffix[1..]))
                    && (p.is_empty() || p == port)
            }
        }
    }
}

/// net.SplitHostPort: the host without brackets and the port, None where Go
/// returns an error.
pub fn split_host_port(hostport: &str) -> Option<(&str, &str)> {
    let b = hostport.as_bytes();
    let i = hostport.rfind(':')?;
    let (host, j, k);
    if b[0] == b'[' {
        let end = hostport.find(']')?;
        if end + 1 != i {
            return None;
        }
        host = &hostport[1..end];
        (j, k) = (1, end + 1);
    } else {
        host = &hostport[..i];
        if host.contains(':') {
            return None;
        }
        (j, k) = (0, 0);
    }
    if hostport[j..].contains('[') || hostport[k..].contains(']') {
        return None;
    }
    Some((host, &hostport[i + 1..]))
}

/// net.JoinHostPort.
pub fn join_host_port(host: &str, port: &str) -> String {
    if host.contains(':') || host.contains('%') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

/// netip.ParseAddr without the zone: dotted IPv4, or IPv6 with an optional
/// `%zone` that is dropped (`zoned` says whether one was there).
fn parse_addr(s: &str) -> Option<(IpAddr, bool)> {
    if let Some((addr, zone)) = s.split_once('%') {
        if zone.is_empty() {
            return None;
        }
        return addr
            .parse::<Ipv6Addr>()
            .ok()
            .map(|ip| (IpAddr::V6(ip), true));
    }
    if s.contains(':') {
        return s.parse::<Ipv6Addr>().ok().map(|ip| (IpAddr::V6(ip), false));
    }
    s.parse::<Ipv4Addr>().ok().map(|ip| (IpAddr::V4(ip), false))
}

/// net.ParseIP: no zone.
fn parse_ip(s: &str) -> Option<IpAddr> {
    match parse_addr(s) {
        Some((ip, false)) => Some(ip),
        _ => None,
    }
}

/// net.IP.IsLoopback.
fn is_loopback(ip: &IpAddr) -> bool {
    match to4(ip) {
        Some(v4) => v4[0] == 127,
        None => matches!(ip, IpAddr::V6(v6) if v6.is_loopback()),
    }
}

/// net.ParseCIDR, as a matcher.
fn parse_cidr(s: &str) -> Option<Matcher> {
    let (addr, bits) = s.split_once('/')?;
    let ip = parse_ip(addr)?;
    // dtoi: digits only, and not absurdly many.
    if bits.is_empty() || bits.len() > 7 || !bits.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let n: u32 = bits.parse().ok()?;
    match ip {
        IpAddr::V4(v4) => {
            if n > 32 {
                return None;
            }
            let mask = (u32::MAX.checked_shl(32 - n).unwrap_or(0)).to_be_bytes();
            let mut net = v4.octets();
            for (a, m) in net.iter_mut().zip(mask) {
                *a &= m;
            }
            Some(Matcher::Cidr4 { net, mask })
        }
        IpAddr::V6(v6) => {
            if n > 128 {
                return None;
            }
            let mask = (u128::MAX.checked_shl(128 - n).unwrap_or(0)).to_be_bytes();
            let mut net = v6.octets();
            for (a, m) in net.iter_mut().zip(mask) {
                *a &= m;
            }
            // net.IPNet.Contains takes a network that is still an IPv4
            // address in IPv6 form after masking as the IPv4 network, with
            // the last four bytes of the mask.
            if net[..10] == [0; 10] && net[10..12] == [0xff; 2] {
                return Some(Matcher::Cidr4 {
                    net: [net[12], net[13], net[14], net[15]],
                    mask: [mask[12], mask[13], mask[14], mask[15]],
                });
            }
            Some(Matcher::Cidr6 { net, mask })
        }
    }
}

/// strings.ToLower(strings.TrimSpace(s)).
fn lower_trim(s: &str) -> String {
    let s = s.trim();
    if s.is_ascii() {
        s.to_ascii_lowercase()
    } else {
        s.to_lowercase()
    }
}

/// parseProxy: the URL, or None for an empty value and for one Go rejects.
fn parse_proxy(proxy: &str) -> Option<Url> {
    if proxy.is_empty() {
        return None;
    }
    let first = gourl::parse(proxy.as_bytes());
    if first
        .as_ref()
        .is_none_or(|u| u.scheme.is_empty() || u.host.is_empty())
        && let Some(again) = gourl::parse(format!("http://{proxy}").as_bytes())
    {
        return Some(again);
    }
    first
}

/// The parsed settings (httpproxy's unexported config).
#[derive(Debug)]
pub struct ProxyFunc {
    cgi: bool,
    https_proxy: Option<Url>,
    http_proxy: Option<Url>,
    ip_matchers: Vec<Matcher>,
    domain_matchers: Vec<Matcher>,
}

impl Config {
    /// httpproxy.FromEnvironment.
    pub fn from_environment() -> Config {
        let any = |names: [&str; 2]| {
            names
                .iter()
                .filter_map(|n| std::env::var(n).ok())
                .find(|v| !v.is_empty())
                .unwrap_or_default()
        };
        Config {
            http_proxy: any(["HTTP_PROXY", "http_proxy"]),
            https_proxy: any(["HTTPS_PROXY", "https_proxy"]),
            no_proxy: any(["NO_PROXY", "no_proxy"]),
            cgi: std::env::var("REQUEST_METHOD").is_ok_and(|v| !v.is_empty()),
        }
    }

    /// Config.ProxyFunc (config.init).
    pub fn proxy_func(&self) -> ProxyFunc {
        let mut f = ProxyFunc {
            cgi: self.cgi,
            https_proxy: parse_proxy(&self.https_proxy),
            http_proxy: parse_proxy(&self.http_proxy),
            ip_matchers: Vec::new(),
            domain_matchers: Vec::new(),
        };
        for p in self.no_proxy.split(',') {
            let p = lower_trim(p);
            if p.is_empty() {
                continue;
            }
            if p == "*" {
                f.ip_matchers = vec![Matcher::All];
                f.domain_matchers = vec![Matcher::All];
                return f;
            }
            // IPv4/CIDR, IPv6/CIDR
            if let Some(cidr) = parse_cidr(&p) {
                f.ip_matchers.push(cidr);
                continue;
            }
            // IPv4:port, [IPv6]:port
            let (mut phost, pport) = match split_host_port(&p) {
                Some((host, port)) => {
                    if host.is_empty() {
                        // No host part: the entry is malformed.
                        continue;
                    }
                    let host = match host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
                        Some(inner) => inner,
                        None => host,
                    };
                    (host.to_string(), port.to_string())
                }
                None => (p.clone(), String::new()),
            };
            // IPv4, IPv6
            if let Some(ip) = parse_ip(&phost) {
                f.ip_matchers.push(Matcher::Ip { ip, port: pport });
                continue;
            }
            if phost.is_empty() {
                continue;
            }
            // domain.com, domain.com:80, .domain.com, *.domain.com
            if phost.starts_with("*.") {
                phost.remove(0);
            }
            let match_host = !phost.starts_with('.');
            if match_host {
                phost.insert(0, '.');
            }
            phost = idna_ascii(&phost);
            f.domain_matchers.push(Matcher::Domain {
                host: phost,
                port: pport,
                match_host,
            });
        }
        f
    }
}

/// net/http's schemePort: the port a scheme implies, "" for one it does not
/// know.
pub fn scheme_port(scheme: &[u8]) -> &'static str {
    match scheme {
        b"http" => "80",
        b"https" => "443",
        b"socks5" | b"socks5h" => "1080",
        _ => "",
    }
}

/// idnaASCII: an ASCII name as it is, any other through idna.Lookup's
/// ToASCII; the name as written when that fails.
pub fn idna_ascii(host: &str) -> String {
    match idna::lookup_to_ascii(host.as_bytes()) {
        Ok(v) => String::from_utf8_lossy(&v).into_owned(),
        Err(()) => host.to_string(),
    }
}

/// httpproxy's canonicalAddr: the URL's host, in its IDNA form, with a
/// port, the scheme's when the URL names none (http, https and socks5
/// only).
fn canonical_addr(url: &Url) -> String {
    let host = idna_ascii(&String::from_utf8_lossy(&url.hostname()));
    let mut port = String::from_utf8_lossy(&url.port()).into_owned();
    if port.is_empty() {
        port = match url.scheme.as_slice() {
            b"http" => "80",
            b"https" => "443",
            b"socks5" => "1080",
            _ => "",
        }
        .to_string();
    }
    join_host_port(&host, &port)
}

impl ProxyFunc {
    /// config.proxyForURL: the proxy for a request to `request`, None for a
    /// direct connection. The error is Go's refusal of HTTP_PROXY under CGI.
    pub fn proxy_for(&self, request: &Url) -> Result<Option<&Url>, String> {
        let proxy = match request.scheme.as_slice() {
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
        if !self.use_proxy(&canonical_addr(request)) {
            return Ok(None);
        }
        Ok(Some(proxy))
    }

    /// config.useProxy: whether a request to `addr` (host:port) goes
    /// through the proxy.
    fn use_proxy(&self, addr: &str) -> bool {
        if addr.is_empty() {
            return true;
        }
        let Some((host, port)) = split_host_port(addr) else {
            return false;
        };
        if host == "localhost" {
            return false;
        }
        let ip = parse_addr(host).map(|(ip, _)| ip);
        if ip.as_ref().is_some_and(is_loopback) {
            return false;
        }
        let host = lower_trim(host);
        if ip.is_some()
            && self
                .ip_matchers
                .iter()
                .any(|m| m.matches(&host, port, ip.as_ref()))
        {
            return false;
        }
        !self
            .domain_matchers
            .iter()
            .any(|m| m.matches(&host, port, ip.as_ref()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;

    #[derive(Deserialize)]
    struct Vector {
        https_proxy: String,
        http_proxy: String,
        no_proxy: String,
        cgi: bool,
        url: String,
        /// The proxy URL as Go prints it, "" for none, "error" for Go's
        /// refusal.
        proxy: String,
    }

    #[derive(Deserialize)]
    struct Vectors {
        vectors: Vec<Vector>,
    }

    /// Every case Go's httpproxy answered (tools/httpproxy-vectors.go).
    #[test]
    fn proxies_are_chosen_as_go_chooses_them() {
        let file: Vectors =
            serde_json::from_str(include_str!("../../tests/httpproxy_go_vectors.json"))
                .expect("vectors");
        assert!(file.vectors.len() > 300, "{} vectors", file.vectors.len());
        let mut differing = Vec::new();
        for v in &file.vectors {
            let f = Config {
                http_proxy: v.http_proxy.clone(),
                https_proxy: v.https_proxy.clone(),
                no_proxy: v.no_proxy.clone(),
                cgi: v.cgi,
            }
            .proxy_func();
            let got = match gourl::parse(v.url.as_bytes()) {
                None => "unparsable".to_string(),
                Some(url) => match f.proxy_for(&url) {
                    Err(_) => "error".to_string(),
                    Ok(None) => String::new(),
                    Ok(Some(p)) => String::from_utf8_lossy(&p.string()).into_owned(),
                },
            };
            if got != v.proxy {
                differing.push(format!(
                    "https={:?} http={:?} no={:?} cgi={} url={:?}: go {:?}, rust {got:?}",
                    v.https_proxy, v.http_proxy, v.no_proxy, v.cgi, v.url, v.proxy
                ));
            }
        }
        assert!(
            differing.is_empty(),
            "{} of {} differ:\n{}",
            differing.len(),
            file.vectors.len(),
            differing.join("\n")
        );
    }

    #[test]
    fn host_and_port_split_as_net_does() {
        assert_eq!(split_host_port("a:1"), Some(("a", "1")));
        assert_eq!(split_host_port("[::1]:80"), Some(("::1", "80")));
        assert_eq!(split_host_port("a:"), Some(("a", "")));
        assert_eq!(split_host_port(":80"), Some(("", "80")));
        assert_eq!(split_host_port("a"), None);
        assert_eq!(split_host_port("::1"), None);
        assert_eq!(split_host_port("[::1]"), None);
        assert_eq!(split_host_port("[::1]x:80"), None);
        assert_eq!(split_host_port("a[b:80"), None);
        assert_eq!(split_host_port("a]b:80"), None);
        assert_eq!(join_host_port("::1", "80"), "[::1]:80");
        assert_eq!(join_host_port("a", ""), "a:");
    }
}
