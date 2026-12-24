//! Optional error reporting to Sentry (pkg/logx/sentry.go): off without
//! SENTRY_DSN. `logx` hands over every record at Error that is not an
//! access line, as the pipeline left it: redacted, bounded and within its
//! budget. Nothing else about the process, the host or the request is
//! added; what Go's SDK sends beyond that is listed in
//! parity-notes/logging.md.
//!
//! One thread of its own takes the events from a bounded queue and POSTs
//! them one by one, so a caller never waits, and `flush` works from any
//! thread, also from `logx::fatal` inside a task. This module writes no log
//! records: a failed delivery is dropped silently, as the SDK does without
//! its Debug option.

use crate::gohttp::{self, Ctx};
use crate::logx::Val;
use crate::msgextras::gourl::{self, Url};
use serde_json::{Map, Value, json};
use std::collections::VecDeque;
use std::io::Read;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

/// The SDK's DefaultQueueSize; an event that finds the queue full is
/// dropped.
const QUEUE: usize = 1000;
/// The SDK transport's request timeout, answer included.
const SEND_TIMEOUT: Duration = Duration::from_secs(30);
/// How much of an answer is read so that its connection can be kept.
const DRAIN: u64 = 16 << 10;
/// Without a usable Retry-After a 429 stops the sending for this long.
const DEFAULT_RETRY_AFTER: u64 = 60;
/// Longest pause an answer can ask for (keeps the clock arithmetic sound).
const MAX_PAUSE: u64 = 366 * 86_400;

const SDK_NAME: &str = "hichat.rust";
const SDK_VERSION: &str = env!("CARGO_PKG_VERSION");

static REPORTER: OnceLock<Reporter> = OnceLock::new();

/// initSentry: false without a DSN. The error never repeats the DSN.
pub fn init(dsn: &str, environment: &str, release: &str) -> Result<bool, String> {
    if dsn.is_empty() {
        return Ok(false);
    }
    let target = Target::parse(dsn).map_err(|e| format!("[Sentry] DsnParseError: {e}"))?;
    let vars = std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .collect::<Vec<_>>();
    let scope = Scope::new(environment, release, &vars);
    let mut transport = gohttp::Transport::new(
        gohttp::default_dial(Duration::from_secs(30), Duration::from_secs(30)),
        gohttp::ProxySource::Environment,
        gohttp::roots::system(),
        true,
    );
    transport.tls_handshake_timeout = Some(Duration::from_secs(10));
    let reporter = Reporter::start(target, scope, transport, QUEUE)
        .map_err(|e| format!("sentry worker: {e}"))?;
    let _ = REPORTER.set(reporter);
    Ok(true)
}

/// sentryHandler.Handle for a record at Error that is not an access line.
pub fn capture(time: i128, message: &str, attrs: &[(String, Val)]) {
    if let Some(r) = REPORTER.get() {
        r.submit(Event {
            time,
            message: message.to_string(),
            attrs: attrs.to_vec(),
        });
    }
}

/// logx.Flush: waits up to `timeout` until every queued event is delivered
/// or dropped. Blocks the thread.
pub fn flush(timeout: Duration) {
    if let Some(r) = REPORTER.get() {
        r.flush(timeout);
    }
}

// -------------------------------------------------------------------- DSN

/// Where the events go and with which key.
struct Target {
    url: Url,
    auth: String,
}

impl Target {
    /// NewDsn and GetAPIURL. `Err` is DsnParseError's message, without the
    /// url.Parse error text, which quotes the DSN.
    fn parse(dsn: &str) -> Result<Target, &'static str> {
        let u = gourl::parse(dsn.as_bytes()).ok_or("invalid url")?;
        let default_port = match u.scheme.as_slice() {
            b"http" => 80,
            b"https" => 443,
            _ => return Err("invalid scheme"),
        };
        let user = u.user.clone().unwrap_or_default();
        if user.username.is_empty() {
            return Err("empty username");
        }
        let host = u.hostname();
        if host.is_empty() {
            return Err("empty host");
        }
        let port = match u.port().as_slice() {
            b"" => default_port,
            p => std::str::from_utf8(p)
                .ok()
                .and_then(|p| p.parse::<i64>().ok())
                .ok_or("invalid port")?,
        };
        let path = u.path.strip_prefix(b"/").unwrap_or_default();
        let cut = path.iter().rposition(|&c| c == b'/');
        let (prefix, project) = match cut {
            Some(i) => (&path[..i], &path[i + 1..]),
            None => (&path[..0], path),
        };
        if project.is_empty() {
            return Err("empty project id");
        }
        // The key goes into a header. Go accepts such a DSN and then fails
        // every request on the invalid header value.
        let secret = user.password.unwrap_or_default();
        let printable = |v: &[u8]| v.iter().all(|&c| (b' '..0x7f).contains(&c));
        if !printable(&user.username) || !printable(&secret) {
            return Err("invalid key");
        }
        let mut auth = format!(
            "Sentry sentry_version=7, sentry_client={SDK_NAME}/{SDK_VERSION}, sentry_key={}",
            String::from_utf8_lossy(&user.username)
        );
        if !secret.is_empty() {
            auth.push_str(", sentry_secret=");
            auth.push_str(&String::from_utf8_lossy(&secret));
        }
        let mut api_host = if host.contains(&b':') {
            [b"[", host.as_slice(), b"]"].concat()
        } else {
            host
        };
        if port != default_port {
            api_host.extend(format!(":{port}").bytes());
        }
        let mut api_path = Vec::new();
        if cut.is_some() {
            api_path.push(b'/');
            api_path.extend(prefix);
        }
        api_path.extend(b"/api/");
        api_path.extend(project);
        api_path.extend(b"/envelope/");
        Ok(Target {
            url: Url {
                scheme: u.scheme,
                host: api_host,
                path: api_path,
                ..Url::default()
            },
            auth,
        })
    }
}

// ------------------------------------------------------------------ event

/// What every event carries besides its record.
struct Scope {
    environment: String,
    release: String,
    /// SENTRY_TAGS_<name>, the SDK's global tags.
    tags: Vec<(String, String)>,
}

impl Scope {
    /// The SDK's fallbacks for an empty environment and release. It goes on
    /// to the binary's VCS revision and to `git describe`; those are left
    /// out: this binary has no revision in it.
    fn new(environment: &str, release: &str, vars: &[(String, String)]) -> Scope {
        const RELEASE: [&str; 13] = [
            "SENTRY_RELEASE",
            "HEROKU_BUILD_COMMIT",
            "HEROKU_SLUG_COMMIT",
            "SOURCE_VERSION",
            "CODEBUILD_RESOLVED_SOURCE_VERSION",
            "CIRCLE_SHA1",
            "GAE_DEPLOYMENT_ID",
            "GITHUB_SHA",
            "COMMIT_REF",
            "VERCEL_GIT_COMMIT_SHA",
            "ZEIT_GITHUB_COMMIT_SHA",
            "ZEIT_GITLAB_COMMIT_SHA",
            "ZEIT_BITBUCKET_COMMIT_SHA",
        ];
        let or = |value: &str, names: &[&str]| {
            if !value.is_empty() {
                return value.to_string();
            }
            names
                .iter()
                .filter_map(|n| vars.iter().find(|(k, _)| k == n))
                .map(|(_, v)| v.clone())
                .find(|v| !v.is_empty())
                .unwrap_or_default()
        };
        Scope {
            environment: or(environment, &["SENTRY_ENVIRONMENT"]),
            release: or(release, &RELEASE),
            // loadEnvTags splits "name=value" at every "=" and takes the
            // second part.
            tags: vars
                .iter()
                .filter_map(|(k, v)| {
                    let name = k.strip_prefix("SENTRY_TAGS_")?;
                    let value = v.split('=').next().unwrap_or_default();
                    Some((name.to_string(), value.to_string()))
                })
                .collect(),
        }
    }
}

/// One record as the pipeline left it.
struct Event {
    time: i128,
    message: String,
    attrs: Vec<(String, Val)>,
}

/// logValue, then encoding/json.
fn value(v: &Val) -> Value {
    match v {
        Val::Str(s) => json!(s),
        // Rec::raw takes anything that prints; only a number or a boolean
        // is passed on as it is.
        Val::Raw(s) => match serde_json::from_str::<Value>(s) {
            Ok(v @ (Value::Number(_) | Value::Bool(_))) => v,
            _ => json!(crate::admin::applog::safe_log_string(s, 4096)),
        },
        Val::Dur(n) => json!(n),
        Val::Time(t) => json!(crate::localtime::rfc3339_nano(*t)),
        Val::Strs(v) => json!(v),
        Val::Map(v) => Value::Object(v.iter().map(|(k, v)| (k.clone(), value(v))).collect()),
    }
}

impl Event {
    /// The event as sentryHandler builds it, in the SDK's JSON form.
    fn json(&self, scope: &Scope, id: &str) -> Value {
        // A Go map: the last of several attributes with one key stays.
        let attrs: Map<String, Value> = self
            .attrs
            .iter()
            .map(|(k, v)| (k.clone(), value(v)))
            .collect();
        let mut tags = Map::new();
        for key in ["component", "event_code", "error_kind", "category"] {
            if let Some(Value::String(v)) = attrs.get(key)
                && !v.is_empty()
            {
                tags.insert(key.into(), json!(v));
            }
        }
        let mut event = json!({
            "event_id": id,
            "timestamp": crate::gotime::rfc3339_nanos(self.time),
            "platform": "native",
            "level": "error",
            "message": self.message,
            "sdk": { "name": SDK_NAME, "version": SDK_VERSION },
        });
        let part = |key: &str| tags.get(key).cloned().unwrap_or_else(|| json!(""));
        if tags.contains_key("event_code") {
            event["fingerprint"] =
                json!([part("component"), part("event_code"), part("error_kind")]);
        }
        for (name, v) in &scope.tags {
            tags.entry(name.clone()).or_insert_with(|| json!(v));
        }
        if !tags.is_empty() {
            event["tags"] = Value::Object(tags);
        }
        if !attrs.is_empty() {
            event["contexts"] = json!({ "attributes": attrs });
        }
        for (key, v) in [
            ("environment", &scope.environment),
            ("release", &scope.release),
        ] {
            if !v.is_empty() {
                event[key] = json!(v);
            }
        }
        event
    }

    /// The envelope: its header, the item's header and the event, one per
    /// line.
    fn envelope(&self, scope: &Scope) -> Vec<u8> {
        let id = uuid::Uuid::new_v4().simple().to_string();
        let payload = self.json(scope, &id).to_string();
        let header = json!({
            "event_id": id,
            "sent_at": crate::gotime::rfc3339_nanos(crate::gotime::now_nanos()),
            "sdk": { "name": SDK_NAME, "version": SDK_VERSION },
        });
        let item = json!({ "type": "event", "length": payload.len() });
        format!("{header}\n{item}\n{payload}\n").into_bytes()
    }
}

// ------------------------------------------------------------ rate limits

/// internal/ratelimit: until when errors are not to be sent. Limits of
/// other categories do not concern this client.
#[derive(Default)]
struct Limit(Option<Instant>);

impl Limit {
    fn active(&self, now: Instant) -> bool {
        self.0.is_some_and(|until| until > now)
    }
    /// Map.Merge: the later deadline stays.
    fn pause(&mut self, now: Instant, secs: u64) {
        let until = now + Duration::from_secs(secs.min(MAX_PAUSE));
        self.0 = Some(self.0.map_or(until, |u| u.max(until)));
    }
    /// ratelimit.FromResponse. `unix` is `now` on the wall clock.
    fn update(&mut self, status: u16, limits: &str, retry_after: &str, now: Instant, unix: i64) {
        if !limits.is_empty() {
            if let Some(secs) = error_limit(limits) {
                self.pause(now, secs);
            }
        } else if status == 429 {
            self.pause(now, retry_after_secs(retry_after, unix));
        }
    }
}

/// parseXSentryRateLimits, `60:transaction, 2700:default;error`: the
/// longest limit on errors or on everything (no category).
fn error_limit(header: &str) -> Option<u64> {
    header
        .split(',')
        .filter_map(|limit| {
            let mut parts = limit.trim().split(':');
            let secs: f64 = parts.next()?.trim().parse().ok()?;
            let applies = parts.next().unwrap_or("").split(';').any(|c| {
                let c = c.trim();
                c.is_empty() || c.eq_ignore_ascii_case("error")
            });
            // Infinity and NaN overflow to zero in Go; `as` saturates.
            let secs = if secs.is_finite() { secs.ceil() } else { 0.0 };
            applies.then_some(secs.max(0.0) as u64)
        })
        .max()
}

/// parseRetryAfter: seconds or a date, a minute for anything else.
fn retry_after_secs(header: &str, unix: i64) -> u64 {
    if let Ok(n) = header.parse::<i64>() {
        return u64::try_from(n).unwrap_or(DEFAULT_RETRY_AFTER);
    }
    match crate::servecontent::parse_http_time(header) {
        Some(date) => u64::try_from(date.saturating_sub(unix)).unwrap_or(0),
        None => DEFAULT_RETRY_AFTER,
    }
}

// --------------------------------------------------------------- delivery

#[derive(Default)]
struct State {
    queue: VecDeque<Event>,
    /// An event has left the queue and is being sent.
    sending: bool,
}

struct Shared {
    state: Mutex<State>,
    capacity: usize,
    /// An event was queued.
    work: Condvar,
    /// The queue is empty and nothing is being sent.
    idle: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

struct Reporter(Arc<Shared>);

impl Reporter {
    fn start(
        target: Target,
        scope: Scope,
        transport: gohttp::Transport,
        capacity: usize,
    ) -> std::io::Result<Reporter> {
        let shared = Arc::new(Shared {
            state: Mutex::default(),
            capacity,
            work: Condvar::new(),
            idle: Condvar::new(),
        });
        let mut sender = Sender {
            client: gohttp::Client {
                transport: Arc::new(transport),
                timeout: Some(SEND_TIMEOUT),
                // The events go to the DSN's host and nowhere else.
                check_redirect: Some(gohttp::use_last_response()),
                wrapped_transport: false,
            },
            target,
            scope,
            limit: Limit::default(),
        };
        let worker = shared.clone();
        std::thread::Builder::new()
            .name("sentry".into())
            .spawn(move || {
                loop {
                    let event = {
                        let mut state = worker.lock();
                        state.sending = false;
                        loop {
                            if let Some(event) = state.queue.pop_front() {
                                state.sending = true;
                                break event;
                            }
                            worker.idle.notify_all();
                            state = worker.work.wait(state).unwrap_or_else(|e| e.into_inner());
                        }
                    };
                    // A panic costs its event, not the worker.
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        sender.send(&event)
                    }));
                }
            })?;
        Ok(Reporter(shared))
    }

    fn submit(&self, event: Event) {
        let mut state = self.0.lock();
        if state.queue.len() < self.0.capacity {
            state.queue.push_back(event);
            self.0.work.notify_one();
        }
    }

    /// False when the time ran out.
    fn flush(&self, timeout: Duration) -> bool {
        let (_state, waited) = self
            .0
            .idle
            .wait_timeout_while(self.0.lock(), timeout, |s| s.sending || !s.queue.is_empty())
            .unwrap_or_else(|e| e.into_inner());
        !waited.timed_out()
    }
}

struct Sender {
    client: gohttp::Client,
    target: Target,
    scope: Scope,
    limit: Limit,
}

impl Sender {
    /// One attempt; an event under a rate limit is dropped.
    fn send(&mut self, event: &Event) {
        if self.limit.active(Instant::now()) {
            return;
        }
        let header = vec![
            (
                "User-Agent".to_string(),
                format!("{SDK_NAME}/{SDK_VERSION}").into_bytes(),
            ),
            (
                "Content-Type".to_string(),
                b"application/x-sentry-envelope".to_vec(),
            ),
            (
                "X-Sentry-Auth".to_string(),
                self.target.auth.clone().into_bytes(),
            ),
        ];
        let req = gohttp::Request::with_body(
            "POST",
            self.target.url.clone(),
            header,
            event.envelope(&self.scope),
        );
        let Ok(mut resp) = self.client.do_(req, &Ctx::default()) else {
            return;
        };
        let text = |name: &str| String::from_utf8_lossy(&resp.get(name)).into_owned();
        self.limit.update(
            resp.status,
            &text("X-Sentry-Rate-Limits"),
            &text("Retry-After"),
            Instant::now(),
            (crate::gotime::now_nanos() / 1_000_000_000) as i64,
        );
        let _ = std::io::copy(&mut (&mut resp.body).take(DRAIN), &mut std::io::sink());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;

    fn target(dsn: &str) -> Result<(String, String), &'static str> {
        Target::parse(dsn).map(|t| (String::from_utf8(t.url.string()).unwrap(), t.auth))
    }

    #[test]
    fn dsn_like_the_sdk() {
        let url = |dsn: &str| target(dsn).unwrap().0;
        assert_eq!(
            url("https://k@o1.ingest.example/42"),
            "https://o1.ingest.example/api/42/envelope/"
        );
        assert_eq!(
            url("https://k@h.example:443/a/b/42"),
            "https://h.example/a/b/api/42/envelope/"
        );
        assert_eq!(
            url("http://k@[::1]:9000/1"),
            "http://[::1]:9000/api/1/envelope/"
        );
        assert_eq!(
            url("http://k@h.example/a%20b/1?x=1#f"),
            "http://h.example/a%20b/api/1/envelope/"
        );
        let (_, auth) = target("https://key:sec@h.example/1").unwrap();
        assert_eq!(
            auth,
            format!(
                "Sentry sentry_version=7, sentry_client=hichat.rust/{SDK_VERSION}, sentry_key=key, sentry_secret=sec"
            )
        );
        for (dsn, want) in [
            ("https://k@h.example:x/1", "invalid url"),
            ("ftp://k@h.example/1", "invalid scheme"),
            ("not a dsn", "invalid scheme"),
            ("https://h.example/1", "empty username"),
            ("https://k@/1", "empty host"),
            ("https://k@h.example:99999999999999999999/1", "invalid port"),
            ("https://k@h.example", "empty project id"),
            ("https://k@h.example/", "empty project id"),
            ("https://k@h.example/1/", "empty project id"),
            ("https://k%0d%0aX:%20y@h.example/1", "invalid key"),
        ] {
            assert_eq!(target(dsn).err(), Some(want), "{dsn}");
        }
        assert_eq!(init("", "e", "r"), Ok(false));
        let err = init("ftp://topsecret@h.example/1", "e", "r").unwrap_err();
        assert_eq!(err, "[Sentry] DsnParseError: invalid scheme");
    }

    fn scope() -> Scope {
        Scope::new("prod", "v1", &[])
    }

    fn event(attrs: Vec<(&str, Val)>) -> Event {
        Event {
            time: 1_700_000_000_500_000_000,
            message: "boom".into(),
            attrs: attrs.into_iter().map(|(k, v)| (k.to_string(), v)).collect(),
        }
    }

    fn s(v: &str) -> Val {
        Val::Str(v.into())
    }

    #[test]
    fn an_event_like_gos() {
        let e = event(vec![
            ("component", s("http")),
            ("event_code", s("HTTP_INTERNAL")),
            ("error_kind", s("internal")),
            ("category", s("")),
            ("status", Val::Raw("500".into())),
            ("ok", Val::Raw("true".into())),
            ("odd", Val::Raw("Bearer abcdefghijklmnopqrstuvwxyz".into())),
            ("took", Val::Dur(1500)),
            ("duration_ms", Val::Raw("1".into())),
            ("duration_ms", Val::Raw("2".into())),
            ("ids", Val::Strs(vec!["a".into()])),
            ("m", Val::Map(vec![("k".into(), s("v"))])),
        ]);
        let got = e.json(&scope(), "id");
        let odd = got["contexts"]["attributes"]["odd"].as_str().unwrap();
        assert!(!odd.contains("abcdefghijklmnopqrstuvwxyz"), "{odd}");
        assert_eq!(
            got,
            json!({
                "event_id": "id", "timestamp": "2023-11-14T22:13:20.5Z", "platform": "native",
                "level": "error", "message": "boom", "environment": "prod", "release": "v1",
                "sdk": { "name": "hichat.rust", "version": SDK_VERSION },
                "tags": { "component": "http", "event_code": "HTTP_INTERNAL", "error_kind": "internal" },
                "fingerprint": ["http", "HTTP_INTERNAL", "internal"],
                "contexts": { "attributes": {
                    "component": "http", "event_code": "HTTP_INTERNAL", "error_kind": "internal",
                    "category": "", "status": 500, "ok": true, "odd": odd, "took": 1500,
                    "duration_ms": 2, "ids": ["a"], "m": { "k": "v" }
                } }
            })
        );
    }

    #[test]
    fn tags_and_fingerprint_only_when_there_is_something() {
        let got = event(vec![("event_code", s("X"))]).json(&scope(), "id");
        assert_eq!(got["fingerprint"], json!(["", "X", ""]));
        // A number is no tag, and without an event code Sentry groups.
        let got = event(vec![
            ("component", s("ws")),
            ("event_code", Val::Raw("7".into())),
        ])
        .json(&scope(), "id");
        assert_eq!(got["tags"], json!({ "component": "ws" }));
        assert!(got.get("fingerprint").is_none());
        let got = event(vec![]).json(&Scope::new("", "", &[]), "id");
        for key in ["tags", "fingerprint", "contexts", "environment", "release"] {
            assert!(got.get(key).is_none(), "{key}");
        }
    }

    #[test]
    fn environment_variables_of_the_sdk() {
        let vars: Vec<(String, String)> = [
            ("GITHUB_SHA", "sha"),
            ("SOURCE_VERSION", ""),
            ("SENTRY_ENVIRONMENT", "stage"),
            ("SENTRY_TAGS_region", "eu=1"),
            ("SENTRY_TAGS_component", "never"),
        ]
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .to_vec();
        let scope = Scope::new("", "", &vars);
        let got = event(vec![("component", s("ws"))]).json(&scope, "id");
        assert_eq!(got["release"], "sha");
        assert_eq!(got["environment"], "stage");
        assert_eq!(got["tags"], json!({ "component": "ws", "region": "eu" }));
        assert_eq!(Scope::new("e", "r", &vars).release, "r");
    }

    #[test]
    fn rate_limit_headers() {
        for (header, want) in [
            ("60:transaction, 2700:default;error;security", Some(2700)),
            ("60", Some(60)),
            ("60::organization", Some(60)),
            ("1.2: ERROR ", Some(2)),
            ("-5:error", Some(0)),
            ("x:error, 7:error, 3:", Some(7)),
            ("60:transaction", None),
            ("inf:error", Some(0)),
            ("NaN", Some(0)),
            (",", None),
        ] {
            assert_eq!(error_limit(header), want, "{header}");
        }
        let unix = 1_445_412_480 - 90; // 2015-10-21 07:28:00 less 90 s
        for (header, want) in [
            ("5", 5),
            ("0", 0),
            ("-1", 60),
            ("", 60),
            ("soon", 60),
            ("Wed, 21 Oct 2015 07:28:00 GMT", 90),
            ("Wed, 21 Oct 2015 07:00:00 GMT", 0),
        ] {
            assert_eq!(retry_after_secs(header, unix), want, "{header}");
        }
        let now = Instant::now();
        let at = |secs| now + Duration::from_secs(secs);
        let mut l = Limit::default();
        l.update(500, "", "30", now, 0);
        assert!(!l.active(now));
        l.update(429, "9:transaction", "30", now, 0);
        assert!(!l.active(now), "the Sentry header wins");
        l.update(429, "", "30", now, 0);
        l.update(200, "10:error", "", now, 0);
        assert!(l.active(at(29)) && !l.active(at(30)));
        l.update(200, "1e300", "", now, 0);
        assert!(l.active(at(MAX_PAUSE - 1)) && !l.active(at(MAX_PAUSE)));
    }

    /// A Sentry on 127.0.0.1: hands each request (head, body) over and
    /// answers with what `answer` returns for its number.
    fn server(
        answer: impl Fn(usize) -> String + Send + 'static,
    ) -> (String, mpsc::Receiver<(String, String)>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let dsn = format!("http://key@{}/7", listener.local_addr().unwrap());
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for (n, conn) in listener.incoming().enumerate() {
                let mut conn = BufReader::new(conn.unwrap());
                let mut head = String::new();
                while !head.ends_with("\r\n\r\n") {
                    if conn.read_line(&mut head).unwrap() == 0 {
                        break;
                    }
                }
                let len = head
                    .lines()
                    .find_map(|l| {
                        l.to_ascii_lowercase()
                            .strip_prefix("content-length: ")
                            .map(|v| v.parse::<usize>().unwrap())
                    })
                    .unwrap_or(0);
                let mut body = vec![0; len];
                conn.read_exact(&mut body).unwrap();
                let reply = answer(n);
                let _ = tx.send((head, String::from_utf8(body).unwrap()));
                let _ = conn.get_mut().write_all(reply.as_bytes());
            }
        });
        (dsn, rx)
    }

    fn reply(status: &str, extra: &str) -> String {
        format!("HTTP/1.1 {status}\r\n{extra}Content-Length: 0\r\nConnection: close\r\n\r\n")
    }

    fn reporter(dsn: &str, capacity: usize) -> Reporter {
        let transport = gohttp::Transport::new(
            gohttp::default_dial(Duration::from_secs(5), Duration::from_secs(5)),
            gohttp::ProxySource::None,
            Arc::new(rustls::RootCertStore::empty()),
            true,
        );
        Reporter::start(Target::parse(dsn).unwrap(), scope(), transport, capacity).unwrap()
    }

    const LONG: Duration = Duration::from_secs(20);

    #[test]
    fn delivers_an_envelope_and_flushes() {
        let (dsn, rx) = server(|_| reply("200 OK", ""));
        let r = reporter(&dsn, 10);
        assert!(r.flush(Duration::ZERO), "nothing to wait for");
        r.submit(event(vec![("component", s("ws"))]));
        assert!(r.flush(LONG));
        let (head, body) = rx.try_recv().expect("flush waited for the delivery");
        assert!(head.starts_with("POST /api/7/envelope/ HTTP/1.1\r\n"));
        assert!(head.contains("X-Sentry-Auth: Sentry sentry_version=7, "));
        assert!(head.contains("Content-Type: application/x-sentry-envelope\r\n"));
        let lines: Vec<&str> = body.split('\n').collect();
        assert_eq!(lines.len(), 4);
        let part = |i: usize| serde_json::from_str::<Value>(lines[i]).unwrap();
        assert_eq!(part(0)["event_id"], part(2)["event_id"]);
        assert!(part(0).get("dsn").is_none());
        assert_eq!(
            part(1),
            json!({ "type": "event", "length": lines[2].len() })
        );
        assert_eq!(part(2)["message"], "boom");
    }

    #[test]
    fn a_429_and_a_redirect_stop_there() {
        let (dsn, rx) = server(|n| match n {
            0 => reply("307 Temporary Redirect", "Location: /elsewhere\r\n"),
            _ => reply("429 Too Many Requests", "Retry-After: 60\r\n"),
        });
        let r = reporter(&dsn, 10);
        for _ in 0..4 {
            r.submit(event(vec![]));
        }
        assert!(r.flush(LONG));
        let paths: Vec<String> = rx.try_iter().map(|(h, _)| h).collect();
        assert_eq!(paths.len(), 2, "one redirected, one refused, two dropped");
        assert!(
            paths
                .iter()
                .all(|h| h.starts_with("POST /api/7/envelope/ "))
        );
    }

    #[test]
    fn a_full_queue_drops_and_flush_gives_up() {
        let (go, wait) = mpsc::channel::<()>();
        let wait = Mutex::new(wait);
        let (dsn, rx) = server(move |_| {
            let _ = wait.lock().unwrap().recv();
            reply("200 OK", "")
        });
        let r = reporter(&dsn, 3);
        r.submit(event(vec![]));
        // Until the worker has taken the first event.
        while !r.0.lock().queue.is_empty() {
            std::thread::sleep(Duration::from_millis(1));
        }
        let started = Instant::now();
        for _ in 0..50 {
            r.submit(event(vec![]));
        }
        assert_eq!(r.0.lock().queue.len(), 3);
        assert!(!r.flush(Duration::from_millis(50)));
        assert!(started.elapsed() < Duration::from_secs(5));
        drop(go);
        assert!(r.flush(LONG));
        assert_eq!(rx.try_iter().count(), 4);
    }

    #[test]
    fn an_unreachable_server_costs_the_event_only() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let dsn = format!("http://key@{}/7", listener.local_addr().unwrap());
        drop(listener);
        let r = reporter(&dsn, 10);
        r.submit(event(vec![]));
        assert!(r.flush(LONG));
    }
}
