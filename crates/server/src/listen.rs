//! net.Listen("tcp", addr) as http.Server.ListenAndServe calls it: which
//! address family a host gets, and the *OpError text of a failure.
//!
//! An empty host and both wildcard literals, "0.0.0.0" (the default
//! SERVER_HOST) included, listen on IPv4 and IPv6 with one dual-stack
//! socket (net/ipsock_posix.go favoriteAddrFamily: `mode == "listen" &&
//! (laddr == nil || laddr.isWildcard())`). A name listens on its first
//! IPv4 address, else its first address (addrList.forResolve). IPv4
//! clients of the dual-stack socket show up as `::ffff:a.b.c.d`;
//! `LingerListener` unmaps them, as Go's sockaddrToTCP does.

use crate::ops::backup::os_text;
use socket2::{Domain, Protocol, Socket, Type};
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use tokio::net::TcpListener;

/// net.JoinHostPort.
pub fn join_host_port(host: &str, port: i64) -> String {
    if host.contains([':', '%']) {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

/// net.SplitHostPort, with its AddrError text.
fn split_host_port(addr: &str) -> Result<(&str, &str), String> {
    let fail = |why: &str| Err(format!("address {addr}: {why}"));
    let Some(colon) = addr.rfind(':') else {
        return fail("missing port in address");
    };
    let (host, open_from, close_from) = if addr.starts_with('[') {
        let Some(end) = addr.find(']') else {
            return fail("missing ']' in address");
        };
        if end + 1 != colon {
            return fail(if addr[end + 1..].starts_with(':') {
                "too many colons in address"
            } else {
                "missing port in address"
            });
        }
        (&addr[1..end], 1, end + 1)
    } else {
        if addr[..colon].contains(':') {
            return fail("too many colons in address");
        }
        (&addr[..colon], 0, 0)
    };
    if addr[open_from..].contains('[') {
        return fail("unexpected '[' in address");
    }
    if addr[close_from..].contains(']') {
        return fail("unexpected ']' in address");
    }
    Ok((host, &addr[colon + 1..]))
}

/// The listening socket for http.Server.Addr, or the error's text.
pub async fn tcp(addr: &str) -> Result<TcpListener, String> {
    let (host, port) = split_host_port(addr).map_err(|e| format!("listen tcp: {e}"))?;
    let Ok(number) = port.parse::<u16>() else {
        return Err(format!("listen tcp: address {port}: invalid port"));
    };
    let ip = match host.parse::<IpAddr>() {
        _ if host.is_empty() => None,
        Ok(ip) if ip.is_unspecified() => None,
        Ok(ip) => Some(ip),
        Err(_) => {
            let found: Vec<SocketAddr> = match tokio::net::lookup_host((host, number)).await {
                Ok(addrs) => addrs.collect(),
                Err(_) => Vec::new(),
            };
            let Some(addr) = found.iter().find(|a| a.is_ipv4()).or(found.first()) else {
                return Err(format!("listen tcp: lookup {host}: no such host"));
            };
            Some(addr.ip())
        }
    };
    bind(ip, number).map_err(|e| {
        // The OpError names the resolved address.
        let name = match ip {
            Some(ip) => ip.to_string(),
            None => host.to_string(),
        };
        format!(
            "listen tcp {}: bind: {}",
            join_host_port(&name, i64::from(number)),
            os_text(&e)
        )
    })
}

/// None is the wildcard.
fn bind(ip: Option<IpAddr>, port: u16) -> io::Result<TcpListener> {
    let (socket, ip) = match ip {
        Some(ip) => (new_socket(ip)?, ip),
        None => match dual_stack() {
            Ok(socket) => (socket, IpAddr::V6(Ipv6Addr::UNSPECIFIED)),
            // supportsIPv4map() is false: no IPv6 on this host.
            Err(_) => {
                let any = IpAddr::V4(Ipv4Addr::UNSPECIFIED);
                (new_socket(any)?, any)
            }
        },
    };
    // setDefaultListenerSockopts: SO_REUSEADDR on Unix only.
    #[cfg(unix)]
    socket.set_reuse_address(true)?;
    socket.set_nonblocking(true)?;
    socket.bind(&SocketAddr::new(ip, port).into())?;
    socket.listen(1024)?;
    TcpListener::from_std(socket.into())
}

fn new_socket(ip: IpAddr) -> io::Result<Socket> {
    let domain = match ip {
        IpAddr::V4(_) => Domain::IPV4,
        IpAddr::V6(_) => Domain::IPV6,
    };
    let socket = Socket::new(domain, Type::STREAM, Some(Protocol::TCP))?;
    if ip.is_ipv6() {
        socket.set_only_v6(true)?;
    }
    Ok(socket)
}

fn dual_stack() -> io::Result<Socket> {
    let socket = Socket::new(Domain::IPV6, Type::STREAM, Some(Protocol::TCP))?;
    socket.set_only_v6(false)?;
    Ok(socket)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpStream;

    // Go 1.27.5: SERVER_HOST "", "0.0.0.0" and "::" answer on 127.0.0.1 and
    // on [::1]; "127.0.0.1" and "localhost" on 127.0.0.1 only.
    #[tokio::test]
    async fn a_wildcard_host_listens_on_both_families() {
        for (host, v6) in [
            ("", true),
            ("0.0.0.0", true),
            ("::", true),
            ("127.0.0.1", false),
            ("localhost", false),
        ] {
            let listener = tcp(&join_host_port(host, 0)).await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let v4 = TcpStream::connect(("127.0.0.1", port)).await;
            assert!(v4.is_ok(), "{host:?} on IPv4");
            // A host without IPv6 says nothing about the second family.
            if std::net::TcpListener::bind("[::1]:0").is_ok() {
                let got = TcpStream::connect(("::1", port)).await;
                assert_eq!(got.is_ok(), v6, "{host:?} on IPv6");
            }
        }
    }

    #[tokio::test]
    async fn listen_errors_read_like_go() {
        for port in [70000, -1] {
            assert_eq!(
                tcp(&format!("0.0.0.0:{port}")).await.unwrap_err(),
                format!("listen tcp: address {port}: invalid port")
            );
        }
        let held = tcp("127.0.0.1:0").await.unwrap();
        let port = held.local_addr().unwrap().port();
        let err = tcp(&format!("127.0.0.1:{port}")).await.unwrap_err();
        let prefix = format!("listen tcp 127.0.0.1:{port}: bind: ");
        assert!(err.starts_with(&prefix), "{err}");
        assert!(!err.contains("os error"), "{err}");
        // ServerConfig.Addr puts no brackets around an IPv6 host.
        for (addr, want) in [
            (":::9", "address :::9: too many colons in address"),
            ("[::1:9", "address [::1:9: missing ']' in address"),
            ("[::1]9", "address [::1]9: missing port in address"),
            ("[::1]::9", "address [::1]::9: too many colons in address"),
            ("a[b:9", "address a[b:9: unexpected '[' in address"),
            ("a]b:9", "address a]b:9: unexpected ']' in address"),
        ] {
            let err = tcp(addr).await.unwrap_err();
            assert_eq!(err, format!("listen tcp: {want}"));
        }
        assert_eq!(split_host_port("[::1]:9"), Ok(("::1", "9")));
        assert_eq!(join_host_port("::1", 9), "[::1]:9");
        assert_eq!(join_host_port("127.0.0.1", 9), "127.0.0.1:9");
    }
}
