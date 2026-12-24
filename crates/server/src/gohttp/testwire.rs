//! The scripted fakes of tools/outbound-vectors.go, for replaying its wire
//! scenarios (tests/outbound_go_vectors.txt) against this crate's clients.
//!
//! A scenario names its listeners on 127.0.0.1, what each accepted
//! connection answers step by step, and what the Go client put on the wire
//! and returned. `Scenario::start` starts the same fakes; the test runs its
//! client against them and compares what the fakes recorded with what they
//! recorded from Go.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const VECTORS: &str = include_str!("../../tests/outbound_go_vectors.txt");

/// A hex field of the vector file (it ends with a dot, so that an empty
/// value is still a field).
pub fn unhex(s: &str) -> Vec<u8> {
    let s = s.trim_end_matches('.');
    (0..s.len() / 2)
        .map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).expect("hex"))
        .collect()
}

#[derive(Clone)]
pub struct Step {
    /// Read a TLS ClientHello instead of an HTTP request.
    pub tls: bool,
    pub delay_ms: u64,
    pub close: bool,
    /// 300 ms after the reply the connection is reset (SO_LINGER 0).
    pub reset: bool,
    pub reply: Vec<u8>,
}

#[derive(Clone)]
pub struct ConnScript {
    pub listener: usize,
    pub socks: bool,
    pub steps: Vec<Step>,
}

pub struct Scenario {
    pub name: String,
    pub client: String,
    pub url: String,
    pub http_proxy: String,
    pub https_proxy: String,
    pub no_proxy: String,
    pub sends: usize,
    pub timeout_ms: u64,
    pub listeners: usize,
    pub conns: Vec<ConnScript>,
    /// What Go's requests looked like: listener, connection, bytes.
    pub expect: Vec<(usize, usize, Vec<u8>)>,
    pub results: Vec<String>,
}

/// The scenarios recorded for one client ("preview" or "email").
pub fn scenarios(client: &str) -> Vec<Scenario> {
    let mut out: Vec<Scenario> = Vec::new();
    let mut cur: Option<Scenario> = None;
    for line in VECTORS.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        match f[0] {
            "scenario" => {
                cur = Some(Scenario {
                    name: f[1].to_string(),
                    client: f[2].to_string(),
                    url: f[3].to_string(),
                    http_proxy: f[4].to_string(),
                    https_proxy: f[5].to_string(),
                    no_proxy: f[6].to_string(),
                    sends: f[7].parse().expect("sends"),
                    timeout_ms: f[8].parse().expect("timeout"),
                    listeners: f[9].parse().expect("listeners"),
                    conns: Vec::new(),
                    expect: Vec::new(),
                    results: Vec::new(),
                });
            }
            "conn" => cur.as_mut().expect("scenario").conns.push(ConnScript {
                listener: f[1].parse().expect("listener"),
                socks: f[2] == "socks",
                steps: Vec::new(),
            }),
            "step" => {
                let sc = cur.as_mut().expect("scenario");
                sc.conns.last_mut().expect("conn").steps.push(Step {
                    tls: f[1] == "tls",
                    delay_ms: f[2].parse().expect("delay"),
                    close: f[3] == "1",
                    reset: f[3] == "2",
                    reply: unhex(f[4]),
                });
            }
            "expect" => cur.as_mut().expect("scenario").expect.push((
                f[1].parse().expect("listener"),
                f[2].parse().expect("conn"),
                unhex(f[3]),
            )),
            "result" => cur
                .as_mut()
                .expect("scenario")
                .results
                .push(String::from_utf8(unhex(f[2])).expect("utf8")),
            "end" => {
                let sc = cur.take().expect("scenario");
                if sc.client == client {
                    out.push(sc);
                }
            }
            _ => {}
        }
    }
    out
}

type Captures = Arc<Mutex<BTreeMap<(usize, usize), Vec<Vec<u8>>>>>;

/// The running fakes of one scenario.
pub struct Fakes {
    pub ports: Vec<u16>,
    captures: Captures,
    stop: Arc<AtomicBool>,
    accepting: Vec<std::thread::JoinHandle<()>>,
}

fn replace_all(hay: &[u8], from: &[u8], to: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(hay.len());
    let mut i = 0;
    while i < hay.len() {
        if hay[i..].starts_with(from) {
            out.extend_from_slice(to);
            i += from.len();
        } else {
            out.push(hay[i]);
            i += 1;
        }
    }
    out
}

/// `PORTn` becomes the port of listener n.
fn substitute(s: &[u8], ports: &[u16]) -> Vec<u8> {
    let mut out = s.to_vec();
    // The longer names first: PORT1 is a prefix of PORT10.
    for (i, p) in ports.iter().enumerate().rev() {
        out = replace_all(
            &out,
            format!("PORT{i}").as_bytes(),
            p.to_string().as_bytes(),
        );
    }
    out
}

/// `:<port of listener n>` becomes `:PORTn`.
fn normalize(s: &[u8], ports: &[u16]) -> Vec<u8> {
    let mut out = s.to_vec();
    for (i, p) in ports.iter().enumerate() {
        out = replace_all(
            &out,
            format!(":{p}").as_bytes(),
            format!(":PORT{i}").as_bytes(),
        );
    }
    out
}

/// One HTTP request: its head and, for a chunked or counted body, the body.
fn read_request(br: &mut BufReader<TcpStream>) -> Vec<u8> {
    let mut out = Vec::new();
    let mut byte = [0u8; 1];
    while !out.ends_with(b"\r\n\r\n") {
        match br.read(&mut byte) {
            Ok(1) => out.push(byte[0]),
            _ => return out,
        }
    }
    let head = String::from_utf8_lossy(&out).into_owned();
    if head.contains("\r\nTransfer-Encoding: chunked\r\n") {
        while !out.ends_with(b"0\r\n\r\n") {
            match br.read(&mut byte) {
                Ok(1) => out.push(byte[0]),
                _ => return out,
            }
        }
    } else if let Some(i) = head.find("\r\nContent-Length: ") {
        let rest = &head[i + "\r\nContent-Length: ".len()..];
        let n: usize = rest[..rest.find("\r\n").unwrap_or(0)].parse().unwrap_or(0);
        let mut body = vec![0u8; n];
        let mut got = 0;
        while got < n {
            match br.read(&mut body[got..]) {
                Ok(0) | Err(_) => break,
                Ok(k) => got += k,
            }
        }
        out.extend_from_slice(&body[..got]);
    }
    out
}

/// A TLS ClientHello record's server name and ALPN protocols.
fn read_hello(br: &mut BufReader<TcpStream>) -> Vec<u8> {
    let none = b"no hello".to_vec();
    let mut head = [0u8; 5];
    if br.read_exact(&mut head).is_err() {
        return none;
    }
    let mut rec = vec![0u8; usize::from(head[3]) << 8 | usize::from(head[4])];
    if br.read_exact(&mut rec).is_err() || head[0] != 22 || rec.len() < 4 || rec[0] != 1 {
        return none;
    }
    fn vec<'a>(p: &mut &'a [u8], len_bytes: usize) -> &'a [u8] {
        if p.len() < len_bytes {
            return &[];
        }
        let n = p[..len_bytes]
            .iter()
            .fold(0usize, |n, b| n << 8 | usize::from(*b));
        *p = &p[len_bytes..];
        if p.len() < n {
            return &[];
        }
        let (v, rest) = p.split_at(n);
        *p = rest;
        v
    }
    let mut p = &rec[4..];
    if p.len() >= 34 {
        p = &p[34..];
    }
    vec(&mut p, 1); // session id
    vec(&mut p, 2); // cipher suites
    vec(&mut p, 1); // compression
    let mut exts = vec(&mut p, 2);
    let mut sni = String::new();
    let mut alpn: Vec<String> = Vec::new();
    while exts.len() >= 4 {
        let typ = usize::from(exts[0]) << 8 | usize::from(exts[1]);
        let n = usize::from(exts[2]) << 8 | usize::from(exts[3]);
        if exts.len() < 4 + n {
            break;
        }
        let body = &exts[4..4 + n];
        exts = &exts[4 + n..];
        match typ {
            0 if body.len() >= 5 => sni = String::from_utf8_lossy(&body[5..]).into_owned(),
            16 if body.len() >= 2 => {
                let mut list = &body[2..];
                while !list.is_empty() {
                    let l = usize::from(list[0]).min(list.len() - 1);
                    alpn.push(String::from_utf8_lossy(&list[1..1 + l]).into_owned());
                    list = &list[1 + l..];
                }
            }
            _ => {}
        }
    }
    format!("sni={sni};alpn={}", alpn.join(",")).into_bytes()
}

/// The SOCKS5 server's side: greeting, the optional user/password
/// exchange, the request; the record names what was asked.
fn socks(br: &mut BufReader<TcpStream>, c: &mut TcpStream) -> Vec<u8> {
    let mut exact = |n: usize| {
        let mut b = vec![0u8; n];
        let _ = br.read_exact(&mut b);
        b
    };
    let g = exact(2);
    let methods = exact(usize::from(g[1]));
    let hexed: String = methods.iter().map(|b| format!("{b:02x}")).collect();
    let mut rec = format!("socks methods={hexed}");
    if methods.contains(&2) {
        let _ = c.write_all(&[5, 2]);
        let h = exact(2);
        let user = exact(usize::from(h[1]));
        let pl = exact(1);
        let pass = exact(usize::from(pl[0]));
        rec.push_str(&format!(
            " user={} pass={}",
            String::from_utf8_lossy(&user),
            String::from_utf8_lossy(&pass)
        ));
        let _ = c.write_all(&[1, 0]);
    } else {
        let _ = c.write_all(&[5, 0]);
    }
    let h = exact(4);
    let host = match h[3] {
        1 => {
            let a = exact(4);
            Ipv4Addr::new(a[0], a[1], a[2], a[3]).to_string()
        }
        3 => {
            let n = exact(1);
            String::from_utf8_lossy(&exact(usize::from(n[0]))).into_owned()
        }
        4 => {
            let a: [u8; 16] = exact(16).try_into().expect("sixteen bytes");
            Ipv6Addr::from(a).to_string()
        }
        _ => String::new(),
    };
    let p = exact(2);
    rec.push_str(&format!(
        " cmd={} atyp={} addr={host}:{}",
        h[1],
        h[3],
        u16::from(p[0]) << 8 | u16::from(p[1])
    ));
    let _ = c.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
    rec.into_bytes()
}

fn serve_conn(
    mut c: TcpStream,
    key: (usize, usize),
    sc: ConnScript,
    ports: Vec<u16>,
    cap: Captures,
) {
    let add = |b: Vec<u8>| {
        cap.lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(key)
            .or_default()
            .push(b);
    };
    let Ok(clone) = super::dup(&c) else { return };
    let mut br = BufReader::new(clone);
    if sc.socks {
        let rec = socks(&mut br, &mut c);
        add(rec);
    }
    for st in &sc.steps {
        let got = if st.tls {
            read_hello(&mut br)
        } else {
            read_request(&mut br)
        };
        if got.is_empty() {
            return;
        }
        add(got);
        std::thread::sleep(Duration::from_millis(st.delay_ms));
        let _ = c.write_all(&substitute(&st.reply, &ports));
        if st.reset {
            std::thread::sleep(Duration::from_millis(300));
            let _ = socket2::SockRef::from(&c).set_linger(Some(Duration::ZERO));
            drop(c);
            return;
        }
        if st.close {
            return;
        }
    }
    // The script is over: wait for the client to hang up.
    loop {
        match br.fill_buf() {
            Ok([]) | Err(_) => return,
            Ok(b) => {
                let n = b.len();
                br.consume(n);
            }
        }
    }
}

impl Scenario {
    /// Starts the scenario's listeners.
    pub fn start(&self) -> Fakes {
        let listeners: Vec<TcpListener> = (0..self.listeners)
            .map(|_| TcpListener::bind("127.0.0.1:0").expect("bind"))
            .collect();
        let ports: Vec<u16> = listeners
            .iter()
            .map(|l| l.local_addr().expect("addr").port())
            .collect();
        let captures: Captures = Arc::default();
        let stop = Arc::new(AtomicBool::new(false));
        let mut accepting = Vec::new();
        for (idx, l) in listeners.into_iter().enumerate() {
            let scripts: Vec<ConnScript> = self
                .conns
                .iter()
                .filter(|c| c.listener == idx)
                .cloned()
                .collect();
            let (ports, cap, stop) = (ports.clone(), captures.clone(), stop.clone());
            l.set_nonblocking(true).expect("nonblocking");
            accepting.push(std::thread::spawn(move || {
                let mut n = 0;
                while !stop.load(Ordering::SeqCst) {
                    let c = match l.accept() {
                        Ok((c, _)) => c,
                        Err(_) => {
                            std::thread::sleep(Duration::from_millis(2));
                            continue;
                        }
                    };
                    let _ = c.set_nonblocking(false);
                    match scripts.get(n) {
                        None => cap
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .entry((idx, n))
                            .or_default()
                            .push(b"unexpected connection".to_vec()),
                        Some(sc) => {
                            let (sc, ports, cap) = (sc.clone(), ports.clone(), cap.clone());
                            std::thread::spawn(move || serve_conn(c, (idx, n), sc, ports, cap));
                        }
                    }
                    n += 1;
                }
            }));
        }
        Fakes {
            ports,
            captures,
            stop,
            accepting,
        }
    }
}

impl Fakes {
    /// A scenario text with its `PORTn` filled in.
    pub fn sub(&self, s: &str) -> String {
        String::from_utf8(substitute(s.as_bytes(), &self.ports)).expect("utf8")
    }

    /// A result text with the ports named again.
    /// A result as the vector file has it: the listeners' ports, the
    /// client's own port of a loopback connection (`LOCAL`) and a reset
    /// (`RECV: RESET`, whichever system words it).
    pub fn norm(&self, s: &str) -> String {
        let mut s = s.to_string();
        let mut from = 0;
        while let Some(i) = s[from..].find("127.0.0.1:").map(|i| i + from) {
            let digits = i + "127.0.0.1:".len();
            let end = digits + s[digits..].bytes().take_while(u8::is_ascii_digit).count();
            if end > digits && s[end..].starts_with("->") {
                s.replace_range(digits..end, "LOCAL");
            }
            from = digits;
        }
        let s = String::from_utf8_lossy(&normalize(s.as_bytes(), &self.ports)).into_owned();
        // Windows words a reset in the system's language.
        let s = match s.find("wsarecv: ") {
            Some(i) => {
                let end = s[i..].find('\n').map_or(s.len(), |n| i + n);
                format!("{}RECV: RESET{}", &s[..i], &s[end..])
            }
            None => s,
        };
        s.replace("read: connection reset by peer", "RECV: RESET")
    }

    /// Lets the fakes record what is still on its way, stops them and
    /// returns what they saw, in the order of the vector file.
    pub fn finish(self) -> Vec<(usize, usize, Vec<u8>)> {
        std::thread::sleep(Duration::from_millis(300));
        self.stop.store(true, Ordering::SeqCst);
        for t in self.accepting {
            let _ = t.join();
        }
        let cap = self.captures.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::new();
        for ((l, c), items) in cap.iter() {
            for b in items {
                out.push((*l, *c, normalize(b, &self.ports)));
            }
        }
        out
    }
}

/// fnv-1a 64, the body digest of the preview results.
pub fn fnv64(b: &[u8]) -> u64 {
    b.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, c| {
        (h ^ u64::from(*c)).wrapping_mul(0x0100_0000_01b3)
    })
}

fn der(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    match content.len() {
        n @ 0..=127 => out.push(n as u8),
        n @ 128..=255 => out.extend([0x81, n as u8]),
        n => out.extend([0x82, (n >> 8) as u8, n as u8]),
    }
    out.extend_from_slice(content);
    out
}

/// A self-signed Ed25519 certificate naming `dns` in its SANs, valid
/// between two UTCTime values (`YYMMDDhhmmssZ`), and its key.
pub fn identity(
    dns: &[&str],
    not_before: &str,
    not_after: &str,
) -> (
    rustls::pki_types::CertificateDer<'static>,
    rustls::pki_types::PrivateKeyDer<'static>,
) {
    use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
    let mut pkcs8 = vec![
        0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04,
        0x20,
    ];
    let mut seed = [0u8; 32];
    getrandom::fill(&mut seed).expect("random");
    pkcs8.extend_from_slice(&seed);
    let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(pkcs8));
    let key = rustls::crypto::ring::sign::any_supported_type(&key_der).expect("key");
    let spki = key.public_key().expect("public key");
    let algorithm = der(0x30, &der(0x06, &[0x2b, 0x65, 0x70]));
    let common_name = [
        der(0x06, &[0x55, 0x04, 0x03]),
        der(0x0c, dns.first().copied().unwrap_or("x").as_bytes()),
    ]
    .concat();
    let name = der(0x30, &der(0x31, &der(0x30, &common_name)));
    let validity = der(
        0x30,
        &[
            der(0x17, not_before.as_bytes()),
            der(0x17, not_after.as_bytes()),
        ]
        .concat(),
    );
    let names: Vec<u8> = dns.iter().flat_map(|d| der(0x82, d.as_bytes())).collect();
    let alt_names = der(0x30, &names);
    let san = der(
        0x30,
        &[der(0x06, &[0x55, 0x1d, 0x11]), der(0x04, &alt_names)].concat(),
    );
    let tbs = der(
        0x30,
        &[
            der(0xa0, &der(0x02, &[2])),
            der(0x02, &[1]),
            algorithm.clone(),
            name.clone(),
            validity,
            name,
            spki.as_ref().to_vec(),
            der(0xa3, &der(0x30, &san)),
        ]
        .concat(),
    );
    let signature = key
        .choose_scheme(&[rustls::SignatureScheme::ED25519])
        .expect("scheme")
        .sign(&tbs)
        .expect("sign");
    let bits = [&[0u8][..], &signature].concat();
    let cert = der(0x30, &[tbs, algorithm, der(0x03, &bits)].concat());
    (CertificateDer::from(cert), key_der)
}
