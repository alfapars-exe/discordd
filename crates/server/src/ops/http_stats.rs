//! runtime_telemetry.go's httpStatsAggregator: every finished HTTP request
//! (RequestLogger's status and duration, WebSocket paths excluded) is added
//! to one bounded accumulator, which the runtime stats logger reads and
//! resets once per tick.
//!
//! Per window it keeps the request count, the 5xx count, the largest and
//! the summed duration, and for each matched route pattern (at most 512
//! keys, then "other") a count, a 5xx count and a latency histogram over
//! fixed upper bounds. The snapshot reports the 32 busiest routes and one
//! "other" entry for the rest.

use crate::goresp::json_string;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

/// latencyBounds, in milliseconds; a twelfth bucket holds what is slower.
const BOUNDS: [i64; 11] = [25, 50, 100, 250, 500, 1000, 2000, 5000, 10000, 30000, 60000];
const MAX_ROUTES: usize = 512;
const REPORTED_ROUTES: usize = 32;

#[derive(Default, Clone)]
struct RouteLatency {
    counts: [i64; 12],
    requests: i64,
    errors: i64,
}

impl RouteLatency {
    /// routeLatency.summary: the upper bound of the bucket holding each
    /// percentile, -1 past the last bound, 0 for an empty histogram.
    fn quantile(&self, percent: i64) -> i64 {
        let target = (self.requests * percent + 99) / 100;
        let mut count = 0;
        for (i, n) in self.counts.iter().enumerate() {
            count += n;
            if count >= target {
                return BOUNDS.get(i).copied().unwrap_or(-1);
            }
        }
        0
    }

    /// The summary as json.Marshal writes the map (sorted keys).
    fn summary_json(&self) -> String {
        format!(
            "{{\"http_5xx\":{},\"p50_ms_upper\":{},\"p95_ms_upper\":{},\"p99_ms_upper\":{},\"requests\":{}}}",
            self.errors,
            self.quantile(50),
            self.quantile(95),
            self.quantile(99),
            self.requests
        )
    }
}

#[derive(Default)]
pub struct Aggregator {
    requests: i64,
    server_errs: i64,
    max_latency: Duration,
    sum_latency: Duration,
    routes: HashMap<String, RouteLatency>,
}

/// One window, as snapshotWindow returns it.
#[derive(Debug, Clone, PartialEq)]
pub struct Window {
    pub requests: i64,
    pub server_errs: i64,
    pub max_latency_ms: i64,
    pub avg_latency_ms: f64,
    /// `http_routes` as a JSON object.
    pub routes: String,
}

impl Default for Window {
    fn default() -> Window {
        Window {
            requests: 0,
            server_errs: 0,
            max_latency_ms: 0,
            avg_latency_ms: 0.0,
            routes: "{}".into(),
        }
    }
}

impl Aggregator {
    /// ObserveRequest.
    pub fn observe_request(&mut self, route: &str, status: u16, d: Duration) {
        self.requests += 1;
        if status >= 500 {
            self.server_errs += 1;
        }
        self.max_latency = self.max_latency.max(d);
        self.sum_latency += d;

        let key = if self.routes.contains_key(route) || self.routes.len() < MAX_ROUTES {
            route
        } else {
            "other"
        };
        let r = self.routes.entry(key.to_string()).or_default();
        r.requests += 1;
        if status >= 500 {
            r.errors += 1;
        }
        let ms = d.as_millis() as i64;
        let bucket = BOUNDS.iter().position(|b| ms <= *b).unwrap_or(BOUNDS.len());
        r.counts[bucket] += 1;
    }

    /// snapshotWindow: the window's numbers, and the accumulator reset.
    pub fn snapshot_window(&mut self) -> Window {
        let taken = std::mem::take(self);
        let avg = if taken.requests > 0 {
            taken.sum_latency.as_millis() as f64 / taken.requests as f64
        } else {
            0.0
        };
        Window {
            requests: taken.requests,
            server_errs: taken.server_errs,
            max_latency_ms: taken.max_latency.as_millis() as i64,
            avg_latency_ms: avg,
            routes: summarize_routes(&taken.routes),
        }
    }
}

/// summarizeRoutes: the 32 busiest routes (most requests first, then by
/// name) and the exact combined histogram of every other one as "other".
fn summarize_routes(raw: &HashMap<String, RouteLatency>) -> String {
    let mut keys: Vec<&String> = raw.keys().collect();
    keys.sort_by(|a, b| raw[*b].requests.cmp(&raw[*a].requests).then(a.cmp(b)));
    let mut out: Vec<(&str, String)> = Vec::new();
    let mut other = RouteLatency::default();
    for (i, route) in keys.iter().enumerate() {
        let r = &raw[*route];
        if i < REPORTED_ROUTES && route.as_str() != "other" {
            out.push((route.as_str(), r.summary_json()));
        } else {
            other.requests += r.requests;
            other.errors += r.errors;
            for (j, n) in r.counts.iter().enumerate() {
                other.counts[j] += n;
            }
        }
    }
    if other.requests > 0 {
        out.push(("other", other.summary_json()));
    }
    // json.Marshal sorts a map's keys (byte order).
    out.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
    let body: Vec<String> = out
        .iter()
        .map(|(k, v)| format!("{}:{v}", json_string(k)))
        .collect();
    format!("{{{}}}", body.join(","))
}

static GLOBAL: Mutex<Option<Aggregator>> = Mutex::new(None);

fn with<R>(f: impl FnOnce(&mut Aggregator) -> R) -> R {
    let mut guard = GLOBAL.lock().unwrap_or_else(|p| p.into_inner());
    f(guard.get_or_insert_with(Aggregator::default))
}

/// RequestLogger's sink call for the request in scope: its matched route
/// pattern ("unmatched" without one), the answer's status and the time
/// since the request started.
pub fn observe(status: u16) {
    let Some(request) = crate::logx::current() else {
        return;
    };
    let elapsed = request.elapsed();
    with(|a| a.observe_request(request.route(), status, elapsed));
}

/// The process-wide window, reset.
pub fn snapshot_window() -> Window {
    with(Aggregator::snapshot_window)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    #[test]
    fn window_numbers_follow_go() {
        let mut a = Aggregator::default();
        assert_eq!(a.snapshot_window(), Window::default());
        a.observe_request("GET /a", 200, Duration::from_micros(1900));
        a.observe_request("GET /a", 500, Duration::from_micros(2900));
        a.observe_request("GET /b", 503, Duration::from_micros(700));
        a.observe_request("unmatched", 404, Duration::from_millis(61_000));
        let w = a.snapshot_window();
        assert_eq!((w.requests, w.server_errs), (4, 2));
        // The largest duration in whole milliseconds.
        assert_eq!(w.max_latency_ms, 61_000);
        // The durations are summed first and truncated once: 61005.5 ms.
        assert_eq!(w.avg_latency_ms, 61_005.0 / 4.0);
        assert_eq!(
            w.routes,
            "{\"GET /a\":{\"http_5xx\":1,\"p50_ms_upper\":25,\"p95_ms_upper\":25,\"p99_ms_upper\":25,\"requests\":2},\
             \"GET /b\":{\"http_5xx\":1,\"p50_ms_upper\":25,\"p95_ms_upper\":25,\"p99_ms_upper\":25,\"requests\":1},\
             \"unmatched\":{\"http_5xx\":0,\"p50_ms_upper\":-1,\"p95_ms_upper\":-1,\"p99_ms_upper\":-1,\"requests\":1}}"
        );
        // The window was reset.
        assert_eq!(a.snapshot_window(), Window::default());
    }

    #[test]
    fn buckets_use_the_upper_bounds() {
        let mut r = RouteLatency::default();
        let mut a = Aggregator::default();
        for (ms, n) in [(25, 50), (26, 45), (100, 4), (60_001, 1)] {
            for _ in 0..n {
                a.observe_request("r", 200, MS * ms);
            }
        }
        r.clone_from(&a.routes["r"]);
        assert_eq!(r.counts[0], 50);
        assert_eq!(r.counts[1], 45);
        assert_eq!(r.counts[2], 4);
        assert_eq!(r.counts[11], 1);
        // target = ceil(requests * percent / 100).
        assert_eq!(
            (r.quantile(50), r.quantile(95), r.quantile(99)),
            (25, 50, 100)
        );
        assert_eq!(r.quantile(100), -1);
        assert_eq!(RouteLatency::default().quantile(50), 25);
    }

    #[test]
    fn only_the_busiest_routes_are_named() {
        let mut a = Aggregator::default();
        for i in 0..40 {
            // Route r00 is the busiest, r39 the quietest.
            for _ in 0..(40 - i) {
                a.observe_request(&format!("r{i:02}"), if i == 39 { 500 } else { 200 }, MS);
            }
        }
        let w = a.snapshot_window();
        let doc: serde_json::Value = serde_json::from_str(&w.routes).expect("json");
        let map = doc.as_object().expect("object");
        assert_eq!(map.len(), 33);
        assert!(map.contains_key("r00") && map.contains_key("r31"));
        assert!(!map.contains_key("r32"));
        // r32..r39: 8 + 7 + … + 1 requests, one of them a 5xx.
        assert_eq!(map["other"]["requests"], 36);
        assert_eq!(map["other"]["http_5xx"], 1);
    }

    #[test]
    fn ties_are_ordered_by_name_and_other_is_never_a_named_route() {
        let mut a = Aggregator::default();
        for i in 0..33 {
            a.observe_request(&format!("t{i:02}"), 200, MS);
        }
        a.observe_request("other", 200, MS);
        a.observe_request("other", 200, MS);
        let w = a.snapshot_window();
        let doc: serde_json::Value = serde_json::from_str(&w.routes).expect("json");
        let map = doc.as_object().expect("object");
        // "other" (2 requests) sorts first but is folded: 31 named ties
        // (t00..t30) fill the remaining named places.
        assert!(map.contains_key("t30") && !map.contains_key("t31"));
        assert_eq!(map["other"]["requests"], 4);
    }

    #[test]
    fn past_512_keys_new_routes_count_as_other() {
        let mut a = Aggregator::default();
        for i in 0..MAX_ROUTES {
            a.observe_request(&format!("k{i}"), 200, MS);
        }
        a.observe_request("late", 200, MS);
        a.observe_request("k3", 200, MS);
        assert_eq!(a.routes.len(), MAX_ROUTES + 1);
        assert_eq!(a.routes["other"].requests, 1);
        assert_eq!(a.routes["k3"].requests, 2);
        assert!(!a.routes.contains_key("late"));
    }
}
