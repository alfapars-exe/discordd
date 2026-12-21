//! pkg/promparse and the LiveKit /metrics fetch of GetInstanceMetrics.

use std::collections::HashMap;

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

/// GET {url}/metrics with `timeout`: the parsed first 5 MB of a 200
/// answer, or None.
pub async fn scrape(url: &str, timeout: std::time::Duration) -> Option<Metrics> {
    let full = metrics_url(url);
    // The path is everything after the authority; http() splits it again.
    let t = super::livekit::target(&full, "").ok()?;
    let base = format!("{}://{}", if t.tls { "https" } else { "http" }, t.authority);
    let (status, _, body) = super::livekit::http("GET", &base, &t.path, &[], Vec::new(), timeout)
        .await
        .ok()?;
    if status != 200 {
        return None;
    }
    let body = &body[..body.len().min(5 << 20)];
    Some(Metrics::parse(&String::from_utf8_lossy(body)))
}

/// The /metrics half of GetInstanceMetrics: a 5 s GET; any failure leaves
/// the zero metrics with available false.
pub async fn fetch(url: &str) -> InstanceMetrics {
    let mut out = InstanceMetrics::default();
    let Some(m) = scrape(url, std::time::Duration::from_secs(5)).await else {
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
