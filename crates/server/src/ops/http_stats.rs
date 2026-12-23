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
use axum::body::Body;
use axum::http::Response;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// latencyBounds, in milliseconds; a twelfth bucket holds what is slower.
const BOUNDS: [i64; 11] = [25, 50, 100, 250, 500, 1000, 2000, 5000, 10000, 30000, 60000];
const MAX_ROUTES: usize = 512;
/// RequestLogger's status for a request that was given no answer because
/// its client left.
const CLIENT_GONE: u16 = 499;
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

/// What a request carries for its one observation (a field of
/// `logx::Request`, which the handler's own task shares).
#[derive(Default)]
pub struct Slot {
    /// The handler's answer, once it has one (0 before).
    status: AtomicU16,
    /// The bytes of that answer's body (statusRecorder.bytes).
    bytes: AtomicU64,
    /// When `next.ServeHTTP` returned, for an answer of known length.
    ended: OnceLock<Instant>,
    /// Nobody waits for the handler any more: the client went away.
    abandoned: AtomicBool,
    observed: AtomicBool,
}

/// What statusRecorder counts of a body: what the handler wrote, nothing
/// for a status that allows no body (ResponseWriter.Write fails there).
fn body_bytes(response: &Response<Body>) -> Option<u64> {
    let status = response.status().as_u16();
    if status < 200 || status == 204 || status == 304 {
        return Some(0);
    }
    axum::body::HttpBody::size_hint(response.body()).exact()
}

/// RequestLogger's end, once per request: the sink call (its matched route
/// pattern, "unmatched" without one; the status; the time from the start
/// to `end`) and the access line.
fn record(request: &crate::logx::Request, status: u16, bytes: u64, end: Instant) {
    if request.stats.observed.swap(true, Ordering::SeqCst) {
        return;
    }
    let elapsed = end.saturating_duration_since(request.started());
    with(|a| a.observe_request(request.route(), status, elapsed));
    // RequestLogger logs the request right after its sink call. What Go's
    // handler wrote beyond this answer's body (logx::handler_wrote) counts.
    crate::logx::access(request, status, bytes + request.extra_bytes(), elapsed);
}

/// The handler (with everything under RequestLogger) has its answer, of
/// known length: this is where `next.ServeHTTP` returns in Go. What the
/// server does after it (finishRequest's discard of an unread body, the
/// flush) is not part of the request's duration. Called before such a
/// discard (`web::finish_unread`) and by the handler's own task.
pub fn answered(response: &Response<Body>) {
    let Some(request) = crate::logx::current() else {
        return;
    };
    mark(&request, response);
}

fn mark(request: &crate::logx::Request, response: &Response<Body>) {
    let Some(bytes) = body_bytes(response) else {
        // A streamed body is still being written by its handler.
        return;
    };
    let _ = request.stats.ended.set(Instant::now());
    request.stats.bytes.store(bytes, Ordering::SeqCst);
    request
        .stats
        .status
        .store(response.status().as_u16(), Ordering::SeqCst);
}

/// The request in scope has its final answer (`web::entry`). One of known
/// length is observed now, ending where it was answered; a streamed one
/// when its body has been written to its end, or when it is dropped
/// unfinished (a client that went away makes the handler's writes fail,
/// and it returns).
pub fn observe(response: Response<Body>) -> Response<Body> {
    let Some(request) = crate::logx::current() else {
        return response;
    };
    let status = response.status().as_u16();
    if let Some(bytes) = body_bytes(&response) {
        let end = request
            .stats
            .ended
            .get()
            .copied()
            .unwrap_or_else(Instant::now);
        let bytes = if request.stats.ended.get().is_some() {
            request.stats.bytes.load(Ordering::SeqCst)
        } else {
            bytes
        };
        record(&request, status, bytes, end);
        return response;
    }
    let (parts, body) = response.into_parts();
    let body = Body::from_stream(Counted {
        stream: body.into_data_stream(),
        request,
        status,
        bytes: 0,
    });
    Response::from_parts(parts, body)
}

/// A streamed answer body that makes the observation at its end.
struct Counted {
    stream: axum::body::BodyDataStream,
    request: std::sync::Arc<crate::logx::Request>,
    status: u16,
    bytes: u64,
}

impl futures_util::Stream for Counted {
    type Item = Result<axum::body::Bytes, axum::Error>;

    fn poll_next(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        let this = self.get_mut();
        let next = std::task::ready!(std::pin::Pin::new(&mut this.stream).poll_next(cx));
        match &next {
            Some(Ok(chunk)) => this.bytes += chunk.len() as u64,
            _ => record(&this.request, this.status, this.bytes, Instant::now()),
        }
        std::task::Poll::Ready(next)
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        record(&self.request, self.status, self.bytes, Instant::now());
    }
}

/// Wraps a handler that runs in its own task (`web::detached`): its answer
/// marks the request's end, and when it ends after its request was
/// abandoned, the observation is made here, as Go's middleware makes it
/// when a handler returns to a client that is gone.
pub async fn handler<F>(work: F) -> Response<Body>
where
    F: std::future::Future<Output = Response<Body>>,
{
    let response = work.await;
    if let Some(request) = crate::logx::current() {
        let status = response.status().as_u16();
        mark(&request, &response);
        request.stats.status.store(status, Ordering::SeqCst);
        if request.stats.abandoned.load(Ordering::SeqCst) {
            finish_abandoned(&request);
        }
    }
    response
}

/// The observation of a request nobody waits for any more, once its
/// answer is known.
fn finish_abandoned(request: &crate::logx::Request) {
    let status = request.stats.status.load(Ordering::SeqCst);
    if status == 0 {
        return;
    }
    let end = request
        .stats
        .ended
        .get()
        .copied()
        .unwrap_or_else(Instant::now);
    let bytes = request.stats.bytes.load(Ordering::SeqCst);
    record(request, status, bytes, end);
}

/// Held by the request while it waits for its handler's task. Dropped
/// before `done`, the request was abandoned (hyper dropped it with the
/// connection) and the handler's end makes the observation.
pub struct Waiting(Option<std::sync::Arc<crate::logx::Request>>);

impl Waiting {
    pub fn new() -> Waiting {
        Waiting(crate::logx::current())
    }

    /// The handler's answer arrived; the request goes on to its response.
    pub fn done(mut self) {
        self.0 = None;
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        let Some(request) = self.0.take() else {
            return;
        };
        request.stats.abandoned.store(true, Ordering::SeqCst);
        // The handler ended in the same instant: its answer is known.
        finish_abandoned(&request);
    }
}

/// Held by `web::entry` for the whole request: dropped before the request
/// was observed (hyper dropped it with the connection while it was not
/// waiting for a handler's task), the answer it already had is observed (in
/// an unread body's discard), or, with none yet (a gate's query was still
/// running), a 499: Go's cancelled query makes pkg.ErrorCtxErr return
/// without writing, and RequestLogger's `rec.status == 0` with ctx.Err()
/// set becomes 499 (request_logger.go:193-196).
pub struct Pending(Option<std::sync::Arc<crate::logx::Request>>);

impl Pending {
    pub fn new(request: std::sync::Arc<crate::logx::Request>) -> Pending {
        Pending(Some(request))
    }

    /// The answer went through `observe`: a streamed one is observed by its
    /// body, at its end, and not here.
    pub fn done(mut self) {
        self.0 = None;
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        let Some(request) = self.0.take() else {
            return;
        };
        if request.stats.abandoned.load(Ordering::SeqCst) {
            return;
        }
        finish_abandoned(&request);
        // No-op once observed.
        record(&request, CLIENT_GONE, 0, Instant::now());
    }
}

/// The process-wide window, reset.
pub fn snapshot_window() -> Window {
    with(Aggregator::snapshot_window)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    /// (requests, 5xx) the process-wide window holds for one route.
    fn seen(route: &str) -> (i64, i64) {
        with(|a| {
            a.routes
                .get(route)
                .map_or((0, 0), |r| (r.requests, r.errors))
        })
    }

    fn request(pattern: &str) -> std::sync::Arc<crate::logx::Request> {
        crate::logx::Request::new("rid".into(), "TEST", pattern)
    }

    type Answer = axum::http::Response<axum::body::Body>;

    fn answer(status: u16) -> Answer {
        let mut response = Answer::new(axum::body::Body::empty());
        *response.status_mut() = axum::http::StatusCode::from_u16(status).unwrap();
        response
    }

    /// RequestLogger observes a request the client abandoned when its
    /// handler returns: once, with the handler's status.
    #[tokio::test]
    async fn an_abandoned_request_is_observed_when_its_handler_ends() {
        let pattern = "/stats-abandoned";
        let route = format!("TEST {pattern}");
        let req = request(pattern);
        let (release, gate) = tokio::sync::oneshot::channel::<()>();
        let waiting = crate::logx::scope(req.clone(), async {
            crate::logx::set_route("TEST", pattern);
            Waiting::new()
        })
        .await;
        // The handler's own task, sharing the request (web::detached).
        let task = tokio::spawn(crate::logx::scope(
            req.clone(),
            handler(async move {
                let _ = gate.await;
                answer(503)
            }),
        ));
        tokio::time::sleep(Duration::from_millis(30)).await;
        // hyper drops the request: the client is gone.
        drop(waiting);
        assert_eq!(seen(&route), (0, 0), "not before the handler returns");
        release.send(()).unwrap();
        assert_eq!(task.await.unwrap().status().as_u16(), 503);
        assert_eq!(seen(&route), (1, 1));
        // Nothing observes it a second time.
        record(&req, 200, 0, Instant::now());
        assert_eq!(seen(&route), (1, 1));
    }

    /// The handler ended just before the request was dropped (its answer
    /// was never taken): still one observation.
    #[tokio::test]
    async fn a_request_dropped_after_its_handler_ended_is_observed_once() {
        let pattern = "/stats-late-drop";
        let route = format!("TEST {pattern}");
        let req = request(pattern);
        let waiting = crate::logx::scope(req.clone(), async {
            crate::logx::set_route("TEST", pattern);
            Waiting::new()
        })
        .await;
        let done = crate::logx::scope(req.clone(), handler(async { answer(200) })).await;
        assert_eq!(done.status().as_u16(), 200);
        assert_eq!(seen(&route), (0, 0));
        drop(waiting);
        assert_eq!(seen(&route), (1, 0));
    }

    /// A request that is answered is observed once, when `entry` has the
    /// answer, timed to where its handler answered (RequestLogger's
    /// `time.Since(start)` after `next.ServeHTTP`): what the server does
    /// after that, such as discarding an unread request body, is not part
    /// of it.
    #[tokio::test]
    async fn an_answered_request_is_observed_once_where_it_was_answered() {
        let pattern = "/stats-answered";
        let route = format!("TEST {pattern}");
        let req = request(pattern);
        crate::logx::scope(req.clone(), async {
            crate::logx::set_route("TEST", pattern);
            let waiting = Waiting::new();
            let response = handler(async { answer(500) }).await;
            assert_eq!(seen(&route), (0, 0), "the handler's return is not the end");
            waiting.done();
            // An unread body is discarded for 300 ms.
            tokio::time::sleep(Duration::from_millis(300)).await;
            let _ = observe(response);
        })
        .await;
        assert_eq!(seen(&route), (1, 1));
        assert!(req.started().elapsed() >= Duration::from_millis(300));
        // In the first bucket (25 ms), not the 500 ms one.
        assert_eq!(
            with(|a| a.routes[&route].counts[0]),
            1,
            "the discard is not timed"
        );
    }

    /// A request dropped with no answer (its client left while a gate's
    /// query ran) is a 499 with no bytes, observed once; one that `observe`
    /// has seen is not observed by `Pending`, streamed answers included.
    #[tokio::test]
    async fn a_request_dropped_before_any_answer_is_a_499() {
        let pattern = "/stats-gate-gone";
        let route = format!("TEST {pattern}");
        let req = request(pattern);
        crate::logx::scope(req.clone(), async {
            crate::logx::set_route("TEST", pattern);
        })
        .await;
        drop(Pending::new(req.clone()));
        assert_eq!(seen(&route), (1, 0));
        record(&req, 200, 0, Instant::now());
        assert_eq!(seen(&route), (1, 0));

        let pattern = "/stats-stream-kept";
        let route = format!("TEST {pattern}");
        let req = request(pattern);
        let pending = Pending::new(req.clone());
        let response = crate::logx::scope(req.clone(), async {
            crate::logx::set_route("TEST", pattern);
            let chunks = futures_util::stream::iter([Ok::<_, std::io::Error>(
                axum::body::Bytes::from_static(b"abc"),
            )]);
            let work = async { Answer::new(Body::from_stream(chunks)) };
            let response = observe(handler(work).await);
            pending.done();
            response
        })
        .await;
        assert_eq!(seen(&route), (0, 0), "its body is not written yet");
        drop(response);
        assert_eq!(seen(&route), (1, 0));
    }

    /// A streamed answer is observed when its last byte was handed on,
    /// with the bytes it carried.
    #[tokio::test]
    async fn a_streamed_answer_is_observed_at_its_end() {
        use futures_util::StreamExt;
        let pattern = "/stats-streamed";
        let route = format!("TEST {pattern}");
        let req = request(pattern);
        let response = crate::logx::scope(req.clone(), async {
            crate::logx::set_route("TEST", pattern);
            let chunks = futures_util::stream::iter([
                Ok::<_, std::io::Error>(axum::body::Bytes::from_static(b"abc")),
                Ok(axum::body::Bytes::from_static(b"de")),
            ]);
            let mut response = Answer::new(Body::from_stream(chunks));
            *response.status_mut() = axum::http::StatusCode::OK;
            observe(response)
        })
        .await;
        assert_eq!(seen(&route), (0, 0));
        let mut body = response.into_body().into_data_stream();
        while body.next().await.is_some() {}
        assert_eq!(seen(&route), (1, 0));
    }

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
