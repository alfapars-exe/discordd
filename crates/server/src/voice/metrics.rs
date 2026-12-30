//! pkg/promparse and the LiveKit /metrics fetch of GetInstanceMetrics and
//! of the metrics collector.

use crate::gohttp;
use std::collections::HashMap;
use std::io::Read;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

struct Entry {
    labels: HashMap<String, String>,
    value: String,
}

/// promparse.Metrics.
#[derive(Default)]
pub struct Metrics {
    data: HashMap<String, Vec<Entry>>,
}

/// strconv.ParseFloat for the forms Prometheus writes.
fn parse_float(s: &str) -> Option<f64> {
    match s {
        "+Inf" | "Inf" | "inf" | "+inf" => Some(f64::INFINITY),
        "-Inf" | "-inf" => Some(f64::NEG_INFINITY),
        "NaN" | "nan" => Some(f64::NAN),
        _ => s.parse().ok(),
    }
}

/// Go's float64 → int / uint64 conversion (saturating like amd64 is not
/// guaranteed; values here are counters well inside range).
fn to_i64(f: f64) -> i64 {
    f as i64
}

impl Metrics {
    pub fn parse(body: &str) -> Metrics {
        let mut m = Metrics::default();
        // bufio.Scanner splits on \n and drops a trailing \r.
        for raw in body.split('\n') {
            let line = raw.strip_suffix('\r').unwrap_or(raw).trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((name, labels, value)) = parse_line(line) else {
                continue;
            };
            if name.is_empty() {
                continue;
            }
            m.data
                .entry(name)
                .or_default()
                .push(Entry { labels, value });
        }
        m
    }

    fn first(&self, name: &str) -> Option<f64> {
        parse_float(&self.data.get(name)?.first()?.value)
    }

    pub fn float64(&self, name: &str) -> f64 {
        self.first(name).unwrap_or(0.0)
    }

    pub fn int(&self, name: &str) -> i64 {
        self.first(name).map(to_i64).unwrap_or(0)
    }

    pub fn uint64(&self, name: &str) -> u64 {
        match self.first(name) {
            Some(f) if f >= 0.0 => f as u64,
            _ => 0,
        }
    }

    pub fn sum_int(&self, name: &str) -> i64 {
        let total: f64 = self
            .data
            .get(name)
            .into_iter()
            .flatten()
            .filter_map(|e| parse_float(&e.value))
            .sum();
        to_i64(total)
    }

    pub fn sum_uint64(&self, name: &str) -> u64 {
        let total: f64 = self
            .data
            .get(name)
            .into_iter()
            .flatten()
            .filter_map(|e| parse_float(&e.value))
            .filter(|f| *f > 0.0)
            .sum();
        total as u64
    }

    pub fn uint64_with_label(&self, name: &str, key: &str, value: &str) -> u64 {
        for e in self.data.get(name).into_iter().flatten() {
            if e.labels.get(key).map(String::as_str).unwrap_or("") == value {
                return match parse_float(&e.value) {
                    Some(f) if f >= 0.0 => f as u64,
                    _ => 0,
                };
            }
        }
        0
    }
}

fn parse_line(line: &str) -> Option<(String, HashMap<String, String>, String)> {
    let (name, labels, rest) = if let Some(brace) = line.find('{') {
        let close = line[brace..].find('}')?;
        let labels = parse_labels(&line[brace + 1..brace + close]);
        (
            line[..brace].to_string(),
            labels,
            line[brace + close + 1..].trim(),
        )
    } else {
        let space = line.find(' ').or_else(|| line.find('\t'))?;
        (
            line[..space].to_string(),
            HashMap::new(),
            line[space..].trim(),
        )
    };
    let value = match rest.find(' ') {
        Some(i) => &rest[..i],
        None => rest,
    };
    Some((name, labels, value.to_string()))
}

fn parse_labels(s: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for pair in s.split(',') {
        let Some(eq) = pair.find('=') else { continue };
        let key = pair[..eq].trim();
        let val = pair[eq + 1..].trim().trim_matches('"');
        if !key.is_empty() {
            out.insert(key.to_string(), val.to_string());
        }
    }
    out
}

/// LiveKitURLToMetrics.
pub fn metrics_url(raw: &str) -> String {
    let u = if let Some(r) = raw.strip_prefix("wss://") {
        format!("https://{r}")
    } else if let Some(r) = raw.strip_prefix("ws://") {
        format!("http://{r}")
    } else {
        raw.to_string()
    };
    format!("{}/metrics", u.trim_end_matches('/'))
}

/// models.LiveKitInstanceMetrics without the Hetzner block (Hetzner is not
/// configured in the Rust server: hetzner_avail stays false).
#[derive(Default)]
pub struct InstanceMetrics {
    pub goroutines: i64,
    pub memory_used: u64,
    pub room_count: i64,
    pub participant_count: i64,
    pub track_publish_count: i64,
    pub track_subscribe_count: i64,
    pub bytes_in: u64,
    pub bytes_out: u64,
    pub packets_in: u64,
    pub packets_out: u64,
    pub nack_total: u64,
    pub available: bool,
}

/// The http.Client that scrapes /metrics: LiveKitAdminService's (5 s,
/// livekit_admin_service.go:92) or the metrics collector's (10 s,
/// metrics_collector.go:107), each `&http.Client{Timeout, Transport:
/// &http.Transport{TLSClientConfig: liveKitTLSConfig()}}` with a transport
/// of its own. Besides its TLS configuration that transport is a zero
/// one: no proxy, no ALPN (a TLS configuration of one's own leaves HTTP/2
/// off), no dial or handshake limit of its own (the zero net.Dialer's
/// fifteen-second keep-alive), kept connections with no idle limit, gzip
/// asked for and undone. LIVEKIT_INSECURE_TLS is deliberately not
/// ported: the certificate is always verified (parity-notes/w9-outbound.md, "w13").
fn client(timeout: Duration) -> gohttp::Client {
    static ADMIN: OnceLock<Arc<gohttp::Transport>> = OnceLock::new();
    static COLLECTOR: OnceLock<Arc<gohttp::Transport>> = OnceLock::new();
    // The collector scrapes with its ten seconds, the admin route with five.
    let cell = if timeout >= Duration::from_secs(10) {
        &COLLECTOR
    } else {
        &ADMIN
    };
    let transport = cell
        .get_or_init(|| {
            // A year stands for "no limit": the client's timeout ends the
            // dial long before.
            let mut t = gohttp::Transport::new(
                gohttp::default_dial(Duration::from_secs(365 * 86_400), Duration::from_secs(15)),
                gohttp::ProxySource::None,
                gohttp::roots::system(),
                false,
            );
            t.idle_timeout = None;
            Arc::new(t)
        })
        .clone();
    gohttp::Client {
        transport,
        timeout: Some(timeout),
        check_redirect: None,
        wrapped_transport: false,
    }
}

/// GET {url}/metrics with the client of `timeout`: the parsed first 5 MB
/// of a 200 answer, or None (a URL that does not parse, a failed request,
/// another status, a body that fails). The request is cancelled, its
/// socket shut, when the caller stops waiting (the admin request's
/// context, the collector's stop).
///
/// Go's Do arms Client.Timeout in the caller's goroutine
/// (net/http/client.go:623) and the caller has its failure when it runs
/// out: the limit counts from here and ends the wait here, also while the
/// request is still queued for the blocking pool.
pub async fn scrape(url: &str, timeout: Duration) -> Option<Metrics> {
    let full = metrics_url(url);
    let parsed = crate::msgextras::gourl::parse(full.as_bytes())?;
    let http = client(timeout);
    let ctx = gohttp::Ctx::default();
    let _abort = gohttp::CancelOnDrop(ctx.cancel.clone());
    let start = Instant::now();
    let job = tokio::task::spawn_blocking(move || {
        let mut resp = http
            .do_at(gohttp::Request::get(parsed, &[]), &ctx, start)
            .ok()?;
        if resp.status != 200 {
            return None;
        }
        // io.ReadAll(io.LimitReader(resp.Body, 5 MiB)).
        let mut body = Vec::new();
        (&mut resp.body).take(5 << 20).read_to_end(&mut body).ok()?;
        Some(body)
    });
    let body = tokio::time::timeout_at((start + timeout).into(), job)
        .await
        .ok()?
        .ok()??;
    Some(Metrics::parse(&String::from_utf8_lossy(&body)))
}

/// The /metrics half of GetInstanceMetrics: a 5 s GET; any failure leaves
/// the zero metrics with available false.
pub async fn fetch(url: &str) -> InstanceMetrics {
    let mut out = InstanceMetrics::default();
    let Some(m) = scrape(url, Duration::from_secs(5)).await else {
        return out;
    };
    out.goroutines = m.int("go_goroutines");
    out.memory_used = m.uint64("process_resident_memory_bytes");
    out.room_count = m.int("livekit_room_total");
    out.participant_count = m.int("livekit_participant_total");
    out.track_publish_count = m.sum_int("livekit_track_published_total");
    out.track_subscribe_count = m.sum_int("livekit_track_subscribed_total");
    out.bytes_in = m.uint64_with_label("livekit_packet_bytes", "direction", "incoming");
    out.bytes_out = m.uint64_with_label("livekit_packet_bytes", "direction", "outgoing");
    out.packets_in = m.uint64_with_label("livekit_packet_total", "direction", "incoming");
    out.packets_out = m.uint64_with_label("livekit_packet_total", "direction", "outgoing");
    out.nack_total = m.sum_uint64("livekit_nack_total");
    out.available = true;
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The scrape's request as Go's client writes it (captured from the Go
    /// server against a listener: `GET /metrics HTTP/1.1`, Host,
    /// `User-Agent: Go-http-client/1.1`, `Accept-Encoding: gzip`), a gzip
    /// answer undone, and the connection kept for the next scrape.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_scrape_goes_out_as_go_sends_it() {
        use std::io::Write;
        let l = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = l.local_addr().expect("addr").port();
        let seen = Arc::new(std::sync::Mutex::new(Vec::<(usize, String)>::new()));
        let record = seen.clone();
        std::thread::spawn(move || {
            for (n, conn) in l.incoming().enumerate() {
                let Ok(mut conn) = conn else { return };
                let record = record.clone();
                std::thread::spawn(move || {
                    loop {
                        let mut head = Vec::new();
                        let mut byte = [0u8; 1];
                        while !head.ends_with(b"\r\n\r\n") {
                            match conn.read(&mut byte) {
                                Ok(1) => head.push(byte[0]),
                                _ => return,
                            }
                        }
                        record
                            .lock()
                            .unwrap()
                            .push((n, String::from_utf8_lossy(&head).into_owned()));
                        let mut gz = flate2::write::GzEncoder::new(
                            Vec::new(),
                            flate2::Compression::default(),
                        );
                        gz.write_all(b"go_goroutines 7\n").unwrap();
                        let body = gz.finish().unwrap();
                        let mut answer = format!(
                            "HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\n\r\n",
                            body.len()
                        )
                        .into_bytes();
                        answer.extend(body);
                        if conn.write_all(&answer).is_err() {
                            return;
                        }
                    }
                });
            }
        });
        let url = format!("ws://127.0.0.1:{port}");
        for _ in 0..2 {
            let m = scrape(&url, Duration::from_secs(5)).await.expect("scraped");
            assert_eq!(m.int("go_goroutines"), 7);
        }
        let seen = seen.lock().unwrap().clone();
        let head = format!(
            "GET /metrics HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nUser-Agent: Go-http-client/1.1\r\nAccept-Encoding: gzip\r\n\r\n"
        );
        assert_eq!(seen, [(0, head.clone()), (0, head)]);
    }

    /// The client's timeout counts from the call and ends it, as Go's does
    /// (net/http/client.go:623), when the blocking pool is full: no answer
    /// at the limit, not when the pool gets to the request, and nothing is
    /// sent afterwards.
    #[test]
    fn a_full_blocking_pool_does_not_stretch_the_timeout() {
        use std::io::Write;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let l = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = l.local_addr().expect("addr").port();
        let conns = Arc::new(AtomicUsize::new(0));
        let count = conns.clone();
        std::thread::spawn(move || {
            for mut c in l.incoming().flatten() {
                count.fetch_add(1, Ordering::SeqCst);
                let _ = c.read(&mut [0u8; 1024]);
                let _ =
                    c.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 16\r\n\r\ngo_goroutines 7\n");
            }
        });
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .max_blocking_threads(1)
            .build()
            .expect("runtime");
        rt.block_on(async move {
            let url = format!("ws://127.0.0.1:{port}");
            // The one blocking thread is taken for two seconds.
            let busy = tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_secs(2)));
            let start = Instant::now();
            let got = scrape(&url, Duration::from_millis(300)).await;
            let took = start.elapsed();
            assert!(got.is_none(), "answered after {took:?}");
            assert!(
                took >= Duration::from_millis(300) && took < Duration::from_millis(1500),
                "{took:?}"
            );
            // The pool runs in order: once this is done the abandoned
            // request has had its turn.
            busy.await.expect("busy");
            tokio::task::spawn_blocking(|| ()).await.expect("fence");
            assert_eq!(conns.load(Ordering::SeqCst), 0);
            // With the pool free the same scrape is answered.
            let m = scrape(&url, Duration::from_secs(5)).await.expect("scraped");
            assert_eq!(m.int("go_goroutines"), 7);
        });
    }

    #[test]
    fn parses_like_promparse() {
        let m = Metrics::parse(
            "# HELP x\ngo_goroutines 42.0\nlivekit_packet_bytes{direction=\"incoming\",x=\"y\"} 7 123\nlivekit_nack_total{a=\"1\"} 2\nlivekit_nack_total{a=\"2\"} -1\n",
        );
        assert_eq!(m.int("go_goroutines"), 42);
        assert_eq!(
            m.uint64_with_label("livekit_packet_bytes", "direction", "incoming"),
            7
        );
        assert_eq!(m.sum_uint64("livekit_nack_total"), 2);
        assert_eq!(metrics_url("wss://a.b/"), "https://a.b/metrics");
    }
}
