//! pkg/logx's record pipeline for warn and error records: each record is
//! printed and, once the application sink is bound (main.go:
//! `logx.SetAppSink(svcs.AppLog.ConsumeRecord)`), copied into `app_logs`
//! the way AppLogService.ConsumeRecord does it.
//!
//! A record is a component (logx.Component's `component` attribute), a
//! message and attributes. The pipeline bounds the message (1024 bytes) and
//! each string attribute (4096), masks secret keys and keeps the attributes
//! within a 6500-byte JSON budget; records of kind `http_access`, those
//! marked `skip_app_log` and the app log's own are not forwarded. A record
//! logged with the request's context (`*Context`, `LogAttrs(ctx, …)`) gets
//! the request id the pipeline appends from it; the request is the task
//! local `Request` that `web::entry` installs (RequestLogger's context).
//!
//! `Rec::log` prints the record and forwards it; `Rec::forward` only
//! forwards it, for callers that keep their own stderr line.

use crate::admin::applog::{AppLog, Level, is_secret_key, safe_log_string};
use crate::goresp::json_string;
use std::collections::BTreeMap;
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

static SINK: OnceLock<AppLog> = OnceLock::new();
/// logx.SetAppSink(nil) was called: records are printed, not copied.
static SINK_CLEARED: AtomicBool = AtomicBool::new(false);

/// logx.SetAppSink.
pub fn set_app_sink(log: AppLog) {
    let _ = SINK.set(log);
}

/// logx.SetAppSink(nil), at shutdown before the app log writer stops.
pub fn clear_app_sink() {
    SINK_CLEARED.store(true, Ordering::SeqCst);
}

// ---------------------------------------------------------------- request

/// What middleware.RequestLogger puts in the request context: the request
/// id, method and diagnostic path (pkg.WithRequestID / WithRequestInfo),
/// the start time and the "error reported" flag (pkg.WithRequestLogState),
/// plus the matched route (request.Pattern).
pub struct Request {
    pub request_id: String,
    pub method: String,
    pub path: String,
    started: Instant,
    reported: AtomicBool,
    route: OnceLock<String>,
    /// ratelimit.ExtractIP(r), for the access line.
    ip: OnceLock<String>,
    /// The request's one HTTP-window observation and access line
    /// (ops/http_stats.rs).
    pub stats: crate::ops::http_stats::Slot,
    /// r.URL.Path, for the access line's level.
    url_path: String,
    /// Body bytes Go's handler writes that the answer here does not carry
    /// (`handler_wrote`); statusRecorder.bytes counts them too.
    bytes: std::sync::atomic::AtomicU64,
}

impl Request {
    pub fn new(request_id: String, method: &str, raw_path: &str) -> Arc<Request> {
        Arc::new(Request {
            request_id,
            method: method.to_string(),
            path: diagnostic_path(&unescape_path(raw_path)),
            started: Instant::now(),
            reported: AtomicBool::new(false),
            route: OnceLock::new(),
            ip: OnceLock::new(),
            stats: Default::default(),
            url_path: unescape_path(raw_path),
            bytes: Default::default(),
        })
    }
    /// The client address the access line names.
    pub fn set_ip(&self, ip: String) {
        let _ = self.ip.set(ip);
    }
    /// When the request started (RequestLogger's `start`).
    pub fn started(&self) -> Instant {
        self.started
    }
    /// What `handler_wrote` added.
    pub fn extra_bytes(&self) -> u64 {
        self.bytes.load(Ordering::SeqCst)
    }
    /// pkg.RequestElapsedMillis.
    pub fn elapsed_ms(&self) -> u128 {
        self.started.elapsed().as_millis()
    }
    /// request.Pattern once the mux matched ("unmatched" otherwise).
    pub fn route(&self) -> &str {
        self.route.get().map(String::as_str).unwrap_or("unmatched")
    }
    /// pkg.RequestErrorReported.
    pub fn error_reported(&self) -> bool {
        self.reported.load(Ordering::SeqCst)
    }
}

tokio::task_local! {
    static REQUEST: Arc<Request>;
}

/// Runs `f` with `req` as the request context.
pub async fn scope<F: Future>(req: Arc<Request>, f: F) -> F::Output {
    REQUEST.scope(req, f).await
}

/// The request context of the current task, if any.
pub fn current() -> Option<Arc<Request>> {
    REQUEST.try_with(Arc::clone).ok()
}

/// middleware.accessLogLevel, then the raise to Info past two seconds:
/// Debug for a routine endpoint answered below 400, Info otherwise.
fn access_level(url_path: &str, status: u16, duration: std::time::Duration) -> Sev {
    let routine = matches!(
        url_path,
        "/api/client-log" | "/api/version" | "/api/health" | "/api/ready"
    ) || url_path.ends_with("/music/state");
    if status < 400 && routine && duration <= std::time::Duration::from_secs(2) {
        Sev::Debug
    } else {
        Sev::Info
    }
}

/// RequestLogger's access record (request_logger.go:212-226) in its
/// attribute order, logged through slog.Default() (no component).
fn access_rec(req: &Request, status: u16, bytes: u64, duration: std::time::Duration) -> Rec {
    Rec::bare(
        access_level(&req.url_path, status, duration),
        "http request",
    )
    .str("event_kind", "http_access")
    .str("route", req.route())
    .str("request_id", &req.request_id)
    .str("method", &req.method)
    .str("path", &req.path)
    .raw("status", status)
    .raw("bytes", bytes)
    .raw("duration_ms", duration.as_millis())
    .str("ip", req.ip.get().map(String::as_str).unwrap_or(""))
}

/// RequestLogger's access line for a request it saw to its end
/// (ops/http_stats.rs `record`): `bytes` of the answer's body and
/// `duration` up to where next.ServeHTTP returned. Records of kind
/// http_access are not copied to app_logs (pipelineHandler).
pub fn access(req: &Request, status: u16, bytes: u64, duration: std::time::Duration) {
    access_rec(req, status, bytes, duration).log();
}

/// Records the matched route pattern ("METHOD /pattern").
pub fn set_route(method: &str, pattern: &str) {
    if let Some(r) = current() {
        let _ = r.route.set(format!("{method} {pattern}"));
    }
}

/// Body bytes Go's handler writes that are not in this server's answer: a
/// HEAD's, which net/http takes and drops (chunkWriter.Write), and those
/// that follow the answer to a CONNECT on the bare connection.
pub fn handler_wrote(n: usize) {
    if let Some(r) = current() {
        r.bytes.fetch_add(n as u64, Ordering::SeqCst);
    }
}

/// pkg.ClaimRequestError: true for the first claim of a request (and
/// always outside one).
pub fn claim_request_error() -> bool {
    match current() {
        Some(r) => !r.reported.swap(true, Ordering::SeqCst),
        None => true,
    }
}

/// r.URL.Path: the request path with its %XX escapes decoded; invalid
/// UTF-8 becomes U+FFFD as pkg.SafeLogString makes it.
pub(crate) fn unescape_path(raw: &str) -> String {
    let b = raw.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |c: u8| (c as char).to_digit(16);
        if b[i] == b'%'
            && i + 2 < b.len()
            && let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2]))
        {
            out.push((h * 16 + l) as u8);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    // strings.ToValidUTF8(s, "\uFFFD"): one replacement per invalid run.
    let mut text = String::with_capacity(out.len());
    let mut in_run = false;
    for chunk in out.utf8_chunks() {
        if !chunk.valid().is_empty() {
            text.push_str(chunk.valid());
            in_run = false;
        }
        if !chunk.invalid().is_empty() && !in_run {
            text.push('\u{fffd}');
            in_run = true;
        }
    }
    text
}

/// middleware.diagnosticPath: invite codes are credentials.
pub fn diagnostic_path(path: &str) -> String {
    let mut path = path.to_string();
    for marker in ["/invites/", "/invite/"] {
        if let Some(i) = path.find(marker) {
            path = format!("{}{marker}{{code}}", &path[..i]);
        }
    }
    path
}

// ---------------------------------------------------------------- records

/// A record's level (slog.Level): Debug -4, Info 0, Warn 4, Error 8.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Sev {
    Debug,
    Info,
    Warn,
    Error,
}

impl Sev {
    /// The level a "LEVEL …" line names (anything unknown is Info).
    pub fn named(level: &str) -> Sev {
        match level {
            "DEBUG" => Sev::Debug,
            "WARN" => Sev::Warn,
            "ERROR" => Sev::Error,
            _ => Sev::Info,
        }
    }
    /// slog.Level.String.
    pub fn name(self) -> &'static str {
        match self {
            Sev::Debug => "DEBUG",
            Sev::Info => "INFO",
            Sev::Warn => "WARN",
            Sev::Error => "ERROR",
        }
    }
}

impl From<Level> for Sev {
    fn from(l: Level) -> Sev {
        match l {
            Level::Error => Sev::Error,
            Level::Warn => Sev::Warn,
            Level::Info => Sev::Info,
        }
    }
}

/// An attribute's value, by the slog kind Go logs it with.
#[derive(Clone, Debug, PartialEq)]
pub enum Val {
    /// slog.String (KindString).
    Str(String),
    /// A number or boolean (KindInt64, KindUint64, KindBool), already in
    /// strconv's decimal form.
    Raw(String),
    /// slog.Duration: Duration.String in text, the nanoseconds in JSON.
    Dur(i64),
    /// slog.Time, in nanoseconds since the epoch: RFC 3339 in local time,
    /// milliseconds in text, trimmed nanoseconds in JSON.
    Time(i128),
    /// A []string (KindAny): `fmt.Sprintf("%+v")` in text, a JSON array.
    Strs(Vec<String>),
    /// A map[string]any (KindAny), its keys in byte order: `%+v` in text, a
    /// JSON object.
    Map(Vec<(String, Val)>),
}

/// safeAttr and safeAny for one value.
fn safe_value(key: &str, value: Val) -> Val {
    if is_secret_key(key) {
        return Val::Str("***".into());
    }
    match value {
        Val::Str(v) => Val::Str(safe_log_string(&v, 4096)),
        // At most 64 elements, each bounded.
        Val::Strs(v) => Val::Strs(
            v.iter()
                .take(64)
                .map(|e| safe_log_string(e, 4096))
                .collect(),
        ),
        Val::Map(v) => Val::Map(
            v.into_iter()
                .take(64)
                .map(|(k, v)| {
                    let k = safe_log_string(&k, 128);
                    let v = safe_value(&k, v);
                    (k, v)
                })
                .collect(),
        ),
        other => other,
    }
}

/// One attribute: its key and value.
struct Attr {
    key: String,
    value: Val,
}

/// A record under construction (slog.LogAttrs).
pub struct Rec {
    level: Sev,
    component: Option<String>,
    message: String,
    attrs: Vec<Attr>,
    ctx: bool,
    /// The call site the standard log's Lshortfile prints for a record
    /// logged before logx.Init ("main.go:42").
    src: &'static str,
}

impl Rec {
    /// A component logger's record (`component` is its first attribute).
    pub fn new(level: impl Into<Sev>, component: &str, message: &str) -> Rec {
        Rec {
            level: level.into(),
            component: Some(component.to_string()),
            message: message.to_string(),
            attrs: Vec::new(),
            ctx: false,
            src: "",
        }
    }
    pub fn warn(component: &str, message: &str) -> Rec {
        Rec::new(Level::Warn, component, message)
    }
    pub fn error(component: &str, message: &str) -> Rec {
        Rec::new(Level::Error, component, message)
    }
    pub fn info(component: &str, message: &str) -> Rec {
        Rec::new(Sev::Info, component, message)
    }
    /// A record of the default logger (slog.Warn/Error, no component).
    pub fn bare(level: impl Into<Sev>, message: &str) -> Rec {
        Rec {
            level: level.into(),
            component: None,
            message: message.to_string(),
            attrs: Vec::new(),
            ctx: false,
            src: "",
        }
    }
    /// The Go call site, for a record that can be logged before logx.Init.
    pub fn at(mut self, src: &'static str) -> Rec {
        self.src = src;
        self
    }
    fn push(mut self, key: &str, value: Val) -> Rec {
        self.attrs.push(Attr {
            key: key.to_string(),
            value,
        });
        self
    }
    pub fn str(self, key: &str, value: &str) -> Rec {
        self.push(key, Val::Str(value.to_string()))
    }
    /// A number or boolean attribute (slog.Int, slog.Bool, …).
    pub fn raw(self, key: &str, value: impl ToString) -> Rec {
        self.push(key, Val::Raw(value.to_string()))
    }
    /// slog.Duration.
    pub fn dur(self, key: &str, value: std::time::Duration) -> Rec {
        self.push(
            key,
            Val::Dur(i64::try_from(value.as_nanos()).unwrap_or(i64::MAX)),
        )
    }
    /// slog.Time.
    pub fn time(self, key: &str, nanos: i128) -> Rec {
        self.push(key, Val::Time(nanos))
    }
    /// A []string attribute (slog.Any).
    pub fn list(self, key: &str, values: &[String]) -> Rec {
        self.push(key, Val::Strs(values.to_vec()))
    }
    /// A map[string]any attribute; `entries` in key order.
    pub fn map(self, key: &str, entries: Vec<(String, Val)>) -> Rec {
        self.push(key, Val::Map(entries))
    }
    /// An error attribute: pkg.ErrText (redacted text).
    pub fn err(self, key: &str, text: &str) -> Rec {
        let text = crate::redact::redact_secrets(text);
        self.str(key, &text)
    }
    pub fn strs(mut self, attrs: &[(&str, &str)]) -> Rec {
        for (k, v) in attrs {
            self = self.str(k, v);
        }
        self
    }
    /// Logged with the request's context (`LogAttrs(ctx, …)`, `*Context`).
    pub fn ctx(mut self) -> Rec {
        self.ctx = true;
        self
    }
    /// Prints the record and forwards it.
    pub fn log(self) {
        self.handle(true);
    }
    /// The message and its attributes as text, for tests of a record.
    #[cfg(test)]
    pub fn shown(&self) -> String {
        self.attrs.iter().fold(self.message.clone(), |s, a| {
            format!("{s} {}={}", a.key, a.value.plain())
        })
    }

    /// Forwards the record without printing it: only for `music/`, which
    /// still prints a line of its own next to it.
    pub fn forward(self) {
        self.handle(false);
    }

    /// pipelineHandler.Enabled, then Handle: the message and string attributes bounded,
    /// secret keys masked, a Warn or Error record's attributes kept within
    /// the JSON budget, the request id appended; then the app sink (Warn and
    /// above) and the output handler.
    fn handle(self, print: bool) {
        let sev = self.level;
        // slog.Logger asks Enabled first: a record below the configured
        // level reaches neither the output nor the app sink.
        if sev < min_level() {
            return;
        }
        let now = crate::gotime::now_nanos();
        let message = safe_log_string(&self.message, 1024);
        let mut budget = 6500usize.saturating_sub(json_string(&message).len());
        let mut kept: Vec<(String, Val)> = Vec::with_capacity(self.attrs.len() + 2);
        let (mut kind, mut skip, mut comp, mut has_rid) =
            (String::new(), false, String::new(), false);
        let component = self.component.clone();
        let all = component
            .iter()
            .map(|c| Attr {
                key: "component".into(),
                value: Val::Str(c.clone()),
            })
            .chain(self.attrs);
        for a in all {
            let text = a.value.plain();
            match a.key.as_str() {
                "component" => comp = text.clone(),
                "event_kind" => kind = text.clone(),
                "request_id" => has_rid = !text.is_empty() || has_rid,
                "skip_app_log" => skip = matches!(a.value, Val::Raw(_)) && text == "true",
                _ => {}
            }
            let value = safe_value(&a.key, a.value);
            if sev >= Sev::Warn {
                // json.Marshal(map[string]any{key: value}): {"key":value}
                let encoded = json_string(&a.key).len() + value.marshal_len() + 3;
                if encoded > budget {
                    continue;
                }
                budget -= encoded;
            }
            kept.push((a.key, value));
        }
        let request = if self.ctx { current() } else { None };
        let request_id = request
            .as_ref()
            .map(|r| r.request_id.clone())
            .unwrap_or_default();
        if !has_rid && !request_id.is_empty() {
            kept.push(("request_id".into(), Val::Str(request_id.clone())));
        }
        if sev >= Sev::Warn
            && kind != "http_access"
            && !skip
            && !comp.starts_with("service.applog")
            && !comp.starts_with("app_log.")
            && let Some(sink) = SINK.get()
            && !SINK_CLEARED.load(Ordering::SeqCst)
        {
            let level = if sev == Sev::Error {
                Level::Error
            } else {
                Level::Warn
            };
            let meta = kept.iter().map(|(k, v)| (k.clone(), v.plain())).collect();
            consume_record(sink, level, &message, meta, &request_id);
        }
        report(now, sev, &message, &kept);
        if print {
            write_record(now, sev, self.src, &message, &kept);
        }
    }
}

/// sentryHandler, between the app sink and the output: a record at Error
/// that is not an access line goes to Sentry when that is configured. What
/// keeps a record out of app_logs (`skip_app_log`, the app log's own, a
/// cleared sink) does not keep it from here, as in Go.
fn report(now: i128, sev: Sev, message: &str, kept: &[(String, Val)]) {
    if reportable(sev, kept) {
        #[cfg(test)]
        REPORTED.with_borrow_mut(|r| r.push((message.to_string(), kept.to_vec())));
        crate::sentry::capture(now, message, kept);
    }
}

#[cfg(test)]
type Reported = (String, Vec<(String, Val)>);

#[cfg(test)]
thread_local! {
    /// What this test thread handed to Sentry.
    static REPORTED: std::cell::RefCell<Vec<Reported>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

fn reportable(sev: Sev, kept: &[(String, Val)]) -> bool {
    sev >= Sev::Error
        && !kept
            .iter()
            .any(|(k, v)| k == "event_kind" && v.plain() == "http_access")
}

// ---------------------------------------------------------------- output

/// The process's log output: slog's default handler on stderr (the
/// standard log package with Ldate|Ltime|Lshortfile, main.go:41) until
/// logx.Init, then slog's TextHandler or JSONHandler on stdout at the
/// configured level (pkg/logx/logx.go Init).
struct Output {
    init: bool,
    json: bool,
    min: Sev,
}

static OUTPUT: std::sync::Mutex<Output> = std::sync::Mutex::new(Output {
    init: false,
    json: false,
    min: Sev::Info,
});

/// logx.Init: `level` and `format` as config.Load validated them
/// (parseLevel; strings.EqualFold(format, "text") picks text, anything else
/// JSON).
pub fn init(level: &str, format: &str) {
    let min = match level.to_lowercase().as_str() {
        "debug" => Sev::Debug,
        "warn" => Sev::Warn,
        "error" => Sev::Error,
        _ => Sev::Info,
    };
    let mut out = OUTPUT.lock().unwrap_or_else(|p| p.into_inner());
    out.init = true;
    out.json = !format.eq_ignore_ascii_case("text");
    out.min = min;
}

/// The level the output handler is enabled at: LOG_LEVEL's, Info before
/// logx.Init (slog's defaultHandler).
fn min_level() -> Sev {
    OUTPUT.lock().unwrap_or_else(|p| p.into_inner()).min
}

/// One record, in one write, under the handler's lock.
fn write_record(now: i128, sev: Sev, src: &str, message: &str, attrs: &[(String, Val)]) {
    use std::io::Write;
    let out = OUTPUT.lock().unwrap_or_else(|p| p.into_inner());
    if sev < out.min {
        return;
    }
    if !out.init {
        let line = std_line(Some(now), src, sev, message, attrs);
        let _ = std::io::stderr().lock().write_all(line.as_bytes());
        return;
    }
    let line = if out.json {
        json_line(Some(now), sev, message, attrs)
    } else {
        text_line(Some(now), sev, message, attrs)
    };
    let mut stdout = std::io::stdout().lock();
    let _ = stdout.write_all(line.as_bytes());
    let _ = stdout.flush();
}

/// The offset of time.Local at an instant.
fn local_offset(nanos: i128) -> i64 {
    crate::localtime::local().offset(nanos.div_euclid(1_000_000_000) as i64)
}

fn civil_text(local: i64, date_sep: char, mid: char) -> String {
    let (y, m, d) = crate::gotime::civil(local.div_euclid(86_400));
    let sod = local.rem_euclid(86_400);
    format!(
        "{y:04}{date_sep}{m:02}{date_sep}{d:02}{mid}{:02}:{:02}:{:02}",
        sod / 3600,
        sod / 60 % 60,
        sod % 60
    )
}

/// "Z" at offset zero, else ±hh:mm (the seconds dropped, as Go does).
fn zone_text(offset: i64) -> String {
    if offset == 0 {
        return "Z".into();
    }
    let minutes = (offset / 60).abs();
    let sign = if offset < 0 { '-' } else { '+' };
    format!("{sign}{:02}:{:02}", minutes / 60, minutes % 60)
}

/// appendRFC3339Millis at an offset: RFC 3339 with exactly three fraction
/// digits (truncated).
fn rfc3339_millis_at(nanos: i128, offset: i64) -> String {
    let sec = nanos.div_euclid(1_000_000_000) as i64;
    let frac = nanos.rem_euclid(1_000_000_000) as i64;
    format!(
        "{}.{:03}{}",
        civil_text(sec + offset, '-', 'T'),
        frac / 1_000_000,
        zone_text(offset)
    )
}

/// The standard log's Ldate|Ltime prefix: "2006/01/02 15:04:05".
fn std_stamp(nanos: i128) -> String {
    let sec = nanos.div_euclid(1_000_000_000) as i64;
    civil_text(sec + local_offset(nanos), '/', ' ')
}

/// slog's TextHandler: `time=… level=… msg=… key=value…`.
pub fn text_line(time: Option<i128>, sev: Sev, message: &str, attrs: &[(String, Val)]) -> String {
    let mut line = String::new();
    if let Some(t) = time {
        line.push_str("time=");
        line.push_str(&rfc3339_millis_at(t, local_offset(t)));
        line.push(' ');
    }
    line.push_str("level=");
    line.push_str(sev.name());
    line.push_str(" msg=");
    text_string(&mut line, message);
    for (k, v) in attrs {
        line.push(' ');
        text_string(&mut line, k);
        line.push('=');
        v.text(&mut line);
    }
    line.push('\n');
    line
}

/// slog's JSONHandler: `{"time":…,"level":…,"msg":…,…}`.
pub fn json_line(time: Option<i128>, sev: Sev, message: &str, attrs: &[(String, Val)]) -> String {
    let mut line = String::from("{");
    if let Some(t) = time {
        line.push_str("\"time\":\"");
        line.push_str(&crate::localtime::rfc3339_nano(t));
        line.push_str("\",");
    }
    line.push_str("\"level\":\"");
    line.push_str(sev.name());
    line.push_str("\",\"msg\":");
    slog_json_string(&mut line, message);
    for (k, v) in attrs {
        line.push(',');
        slog_json_string(&mut line, k);
        line.push(':');
        v.json(&mut line);
    }
    line.push_str("}\n");
    line
}

/// slog's defaultHandler through the standard log package: `<date> <time>
/// <file:line>: LEVEL message key=value…`, the message as it is.
pub fn std_line(
    time: Option<i128>,
    src: &str,
    sev: Sev,
    message: &str,
    attrs: &[(String, Val)],
) -> String {
    let mut line = String::new();
    if let Some(t) = time {
        line.push_str(&std_stamp(t));
        line.push(' ');
    }
    if !src.is_empty() {
        line.push_str(src);
        line.push_str(": ");
    }
    line.push_str(sev.name());
    line.push(' ');
    line.push_str(message);
    for (k, v) in attrs {
        line.push(' ');
        text_string(&mut line, k);
        line.push('=');
        v.text(&mut line);
    }
    line.push('\n');
    line
}

impl Val {
    /// The value as one string (app_logs metadata, the pipeline's checks).
    fn plain(&self) -> String {
        match self {
            Val::Str(s) | Val::Raw(s) => s.clone(),
            Val::Dur(n) => crate::duration::format_go_nanos(*n),
            Val::Time(t) => crate::localtime::rfc3339_nano(*t),
            Val::Strs(v) => format!("[{}]", v.join(" ")),
            Val::Map(v) => {
                let entries: Vec<String> = v
                    .iter()
                    .map(|(k, v)| format!("{k}:{}", v.plain()))
                    .collect();
                format!("map[{}]", entries.join(" "))
            }
        }
    }
    /// Its length in json.Marshal's form (HTML escaped), for the budget.
    fn marshal_len(&self) -> usize {
        match self {
            Val::Str(s) => json_string(s).len(),
            Val::Raw(s) => s.len(),
            Val::Dur(n) => n.to_string().len(),
            Val::Time(t) => crate::localtime::rfc3339_nano(*t).len() + 2,
            Val::Strs(v) => {
                2 + v.iter().map(|e| json_string(e).len()).sum::<usize>()
                    + v.len().saturating_sub(1)
            }
            Val::Map(v) => {
                2 + v
                    .iter()
                    .map(|(k, v)| json_string(k).len() + 1 + v.marshal_len())
                    .sum::<usize>()
                    + v.len().saturating_sub(1)
            }
        }
    }
    /// appendTextValue.
    fn text(&self, out: &mut String) {
        match self {
            Val::Str(s) => text_string(out, s),
            Val::Raw(s) => out.push_str(s),
            Val::Dur(n) => out.push_str(&crate::duration::format_go_nanos(*n)),
            Val::Time(t) => out.push_str(&rfc3339_millis_at(*t, local_offset(*t))),
            // fmt.Sprintf("%+v", v), then appendString.
            Val::Strs(_) | Val::Map(_) => text_string(out, &self.plain()),
        }
    }
    /// appendJSONValue.
    fn json(&self, out: &mut String) {
        match self {
            Val::Str(s) => slog_json_string(out, s),
            Val::Raw(s) => out.push_str(s),
            Val::Dur(n) => out.push_str(&n.to_string()),
            Val::Time(t) => {
                out.push('"');
                out.push_str(&crate::localtime::rfc3339_nano(*t));
                out.push('"');
            }
            // json.Encoder with SetEscapeHTML(false).
            Val::Strs(v) => {
                out.push('[');
                for (i, e) in v.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    encoding_json_string(out, e);
                }
                out.push(']');
            }
            Val::Map(v) => {
                out.push('{');
                for (i, (k, v)) in v.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    encoding_json_string(out, k);
                    out.push(':');
                    match v {
                        Val::Str(s) => encoding_json_string(out, s),
                        other => other.json(out),
                    }
                }
                out.push('}');
            }
        }
    }
}

/// handleState.appendString for the text handler: as it is, or
/// strconv.Quote'd when needsQuoting says so.
fn text_string(out: &mut String, s: &str) {
    if needs_quoting(s) {
        out.push_str(&crate::social::go_quote(s));
    } else {
        out.push_str(s);
    }
}

/// text_handler.go needsQuoting: empty, a space, `=`, or an ASCII byte a
/// JSON string would escape (but not a lone backslash); beyond ASCII,
/// utf8.RuneError (U+FFFD too), a space or a character that is not
/// printable.
pub fn needs_quoting(s: &str) -> bool {
    if s.is_empty() {
        return true;
    }
    s.chars().any(|c| {
        if c.is_ascii() {
            let b = c as u8;
            b != b'\\' && (b == b' ' || b == b'=' || !json_safe(b))
        } else {
            c == '\u{fffd}' || is_go_space(c) || !is_go_print(c)
        }
    })
}

/// encoding/json's safeSet: printable ASCII and DEL, not `"` or `\`.
fn json_safe(b: u8) -> bool {
    b >= 0x20 && b != b'"' && b != b'\\'
}

/// unicode.IsSpace beyond ASCII.
fn is_go_space(c: char) -> bool {
    matches!(
        c,
        '\u{85}' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}'
    )
}

/// unicode.IsPrint (strconv's tables).
pub(crate) fn is_go_print(c: char) -> bool {
    let u = c as u32;
    crate::strconv_print::PRINT
        .binary_search_by(|&(lo, hi)| {
            if hi < u {
                std::cmp::Ordering::Less
            } else if lo > u {
                std::cmp::Ordering::Greater
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_ok()
}

const HEX: &[u8; 16] = b"0123456789abcdef";

/// slog's appendEscapedJSONString, quoted: `"` and `\` escaped, \n \r \t,
/// other controls as \u00XX, U+2028 and U+2029 escaped, the rest (DEL and
/// `<>&` included) as it is.
fn slog_json_string(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        slog_json_char(out, c);
    }
    out.push('"');
}

fn slog_json_char(out: &mut String, c: char) {
    match c {
        '"' => out.push_str("\\\""),
        '\\' => out.push_str("\\\\"),
        '\n' => out.push_str("\\n"),
        '\r' => out.push_str("\\r"),
        '\t' => out.push_str("\\t"),
        c if (c as u32) < 0x20 => {
            out.push_str("\\u00");
            out.push(HEX[(c as usize) >> 4] as char);
            out.push(HEX[(c as usize) & 0xf] as char);
        }
        '\u{2028}' => out.push_str("\\u2028"),
        '\u{2029}' => out.push_str("\\u2029"),
        c => out.push(c),
    }
}

/// encoding/json's string form without HTML escaping: slog's, except that
/// \b and \f have short forms.
fn encoding_json_string(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c => slog_json_char(out, c),
        }
    }
    out.push('"');
}

/// A line of the standard logger behind the bridge logx.Init installs
/// (slogWriter): an Info record without a component, marked `via_stdlog`.
/// Such a line is Info unless it begins with a level's name, which none of
/// net/http's does.
pub fn stdlog(line: &str) {
    Rec::bare(Sev::Info, &crate::redact::redact_secrets(line))
        .raw("via_stdlog", true)
        .log();
}

/// A record some module still formats as one line, "message key=value…"
/// (values plain or quoted with Rust's `{:?}`): the trailing key=value
/// tokens become attributes (numbers and booleans unquoted), the rest is
/// the message. Printed only: Go logs these before logx.SetAppSink or at
/// Info, so nothing is copied into app_logs. An Error would go to Sentry.
pub fn line(sev: impl Into<Sev>, component: &str, text: &str) {
    let (message, attrs) = split_line(text);
    let mut kept = vec![("component".to_string(), Val::Str(component.to_string()))];
    for (key, value) in attrs {
        // pkg.ErrText for the error, safeAttr for all.
        let value = match value {
            Val::Str(v) if key == "err" => Val::Str(crate::redact::redact_secrets(&v)),
            other => other,
        };
        let value = safe_value(&key, value);
        kept.push((key, value));
    }
    let now = crate::gotime::now_nanos();
    let sev = sev.into();
    let message = safe_log_string(&message, 1024);
    if sev >= Sev::Error {
        report(now, sev, &message, &within_budget(&message, &kept));
    }
    write_record(now, sev, "", &message, &kept);
}

/// The attributes that fit the pipeline's JSON budget, as `handle` keeps
/// them.
fn within_budget(message: &str, attrs: &[(String, Val)]) -> Vec<(String, Val)> {
    let mut budget = 6500usize.saturating_sub(json_string(message).len());
    attrs
        .iter()
        .filter(|(key, value)| {
            let encoded = json_string(key).len() + value.marshal_len() + 3;
            let fits = encoded <= budget;
            if fits {
                budget -= encoded;
            }
            fits
        })
        .cloned()
        .collect()
}

/// "message k=v k2=\"x y\"" → ("message", [(k, v), (k2, "x y")]): the
/// earliest split after which the rest is nothing but ` key=value` tokens.
fn split_line(text: &str) -> (String, Vec<(String, Val)>) {
    for (i, _) in text.match_indices(' ') {
        if let Some(attrs) = parse_attrs(&text[i..]) {
            return (text[..i].to_string(), attrs);
        }
    }
    (text.to_string(), Vec::new())
}

fn parse_attrs(mut rest: &str) -> Option<Vec<(String, Val)>> {
    let mut out = Vec::new();
    while !rest.is_empty() {
        rest = rest.strip_prefix(' ')?;
        let eq = rest.find('=')?;
        let key = &rest[..eq];
        let mut chars = key.chars();
        if !chars
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            || !chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
        {
            return None;
        }
        rest = &rest[eq + 1..];
        let value = if rest.starts_with('"') {
            // A Rust `{:?}` string: up to the first unescaped quote.
            let mut end = None;
            let mut escaped = false;
            for (j, c) in rest.char_indices().skip(1) {
                match c {
                    _ if escaped => escaped = false,
                    '\\' => escaped = true,
                    '"' => {
                        end = Some(j);
                        break;
                    }
                    _ => {}
                }
            }
            let end = end?;
            let quoted = &rest[..=end];
            rest = &rest[end + 1..];
            Val::Str(unquote_debug(quoted)?)
        } else if key == "err" {
            // An unquoted error text (`err={e}`, always last) runs to the
            // end of the line: a database error has spaces and quotes.
            let v = std::mem::take(&mut rest);
            Val::Str(v.to_string())
        } else {
            let end = rest.find(' ').unwrap_or(rest.len());
            let v = &rest[..end];
            rest = &rest[end..];
            if v == "true" || v == "false" || v.parse::<i64>().is_ok() {
                Val::Raw(v.to_string())
            } else {
                Val::Str(v.to_string())
            }
        };
        out.push((key.to_string(), value));
    }
    Some(out)
}

/// The string a Rust `{:?}` of a str printed.
fn unquote_debug(q: &str) -> Option<String> {
    let inner = q.strip_prefix('"')?.strip_suffix('"')?;
    let mut out = String::new();
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next()? {
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            '0' => out.push('\0'),
            'u' => {
                let hex: String = chars.by_ref().skip(1).take_while(|c| *c != '}').collect();
                out.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
            }
            other => out.push(other),
        }
    }
    Some(out)
}

/// logx.Fatal(component, message, err): the record at Error, up to two
/// seconds for Sentry to take it, then exit 1.
pub fn fatal(component: &str, message: &str, err: Option<&str>) -> ! {
    let message = crate::redact::redact_secrets(message);
    let mut rec = Rec::error(component, &message).at("fatal.go:21");
    if let Some(e) = err {
        rec = rec.err("err", e);
    }
    rec.log();
    crate::sentry::flush(std::time::Duration::from_secs(2));
    std::process::exit(1);
}

/// A component logger's Warn, outside a request.
pub fn warn(component: &str, message: &str, attrs: &[(&str, &str)]) {
    Rec::warn(component, message).strs(attrs).log();
}

/// A component logger's Error, outside a request.
pub fn error(component: &str, message: &str, attrs: &[(&str, &str)]) {
    Rec::error(component, message).strs(attrs).log();
}

/// logx.EmitAppEvent through a component logger, outside a request (the hub
/// logs with context.Background()).
pub fn app_event(
    component: &str,
    level: Level,
    category: &str,
    user_id: Option<&str>,
    message: &str,
    metadata: &[(&str, &str)],
) {
    app_event_rec(
        component, level, category, user_id, None, message, metadata, false,
    )
    .log();
}

/// logx.EmitAppEvent with the request's context: `operation`, `path` and
/// `duration_ms` follow the event code.
pub fn app_event_ctx(
    component: &str,
    level: Level,
    category: &str,
    user_id: Option<&str>,
    message: &str,
    metadata: &[(&str, &str)],
) -> Rec {
    app_event_rec(
        component, level, category, user_id, None, message, metadata, true,
    )
}

#[allow(clippy::too_many_arguments)]
fn app_event_rec(
    component: &str,
    level: Level,
    category: &str,
    user_id: Option<&str>,
    server_id: Option<&str>,
    message: &str,
    metadata: &[(&str, &str)],
    ctx: bool,
) -> Rec {
    let get = |key: &str| {
        metadata
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| *v)
            .unwrap_or("")
    };
    let mut code = get("event_code").to_string();
    if code.is_empty() {
        code = get("event").to_string();
    }
    if code.is_empty() {
        code = format!("APP_{}", level.as_str().to_uppercase());
    }
    let mut rec = Rec::new(level, component, message)
        .str("category", category)
        .str("event_code", &code);
    if ctx {
        rec = rec.ctx();
        if let Some(r) = current() {
            rec = rec
                .str("operation", &r.method)
                .str("path", &r.path)
                .raw("duration_ms", r.elapsed_ms());
        }
    }
    if let Some(u) = user_id {
        rec = rec.str("user_id", u);
    }
    if let Some(s) = server_id {
        rec = rec.str("server_id", s);
    }
    for (k, v) in metadata {
        if !matches!(*k, "category" | "user_id" | "server_id" | "event_code") {
            rec = rec.str(k, v);
        }
    }
    rec
}

/// pkg.Error for a 5xx: inside the request logger it is ErrorCtxErr's
/// diagnostic (HTTP_INTERNAL); without a request context (the WebSocket
/// and music-worker paths) it logs the bare record with `status` and `err`.
pub fn pkg_error(status: u16, err: &str) {
    if current().is_some() {
        diagnostic_error(status, "HTTP_INTERNAL", "internal", err);
    } else {
        Rec::bare(Level::Error, "server error")
            .raw("status", status)
            .err("err", err)
            .log();
    }
}

/// pkg.DiagnosticError: the request's single "server error" record.
pub fn diagnostic_error(status: u16, code: &str, kind: &str, err: &str) {
    diagnostic(status, code, kind, err, false);
}

/// pkg.DiagnosticError with extra attributes (ErrorCtxCode's `extra`):
/// the record to append them to, or None when the request's error was
/// already reported. Finish it with `.log()`.
pub fn diagnostic_rec(status: u16, code: &str, kind: &str, err: &str) -> Option<Rec> {
    claim_request_error().then(|| diagnostic_base(status, code, kind, err))
}

fn diagnostic(status: u16, code: &str, kind: &str, err: &str, unreported: bool) {
    if !claim_request_error() {
        return;
    }
    let mut rec = diagnostic_base(status, code, kind, err);
    if unreported && let Some(r) = current() {
        rec = rec
            .str("route", r.route())
            .raw("duration_ms", r.elapsed_ms());
    }
    rec.log();
}

fn diagnostic_base(status: u16, code: &str, kind: &str, err: &str) -> Rec {
    let level = if kind == "upstream" || kind == "timeout" {
        Level::Warn
    } else {
        Level::Error
    };
    let r = current();
    let (rid, method, path, elapsed) = match &r {
        Some(r) => (
            r.request_id.as_str(),
            r.method.as_str(),
            r.path.as_str(),
            r.elapsed_ms(),
        ),
        None => ("", "", "", 0),
    };
    Rec::new(level, "http", "server error")
        .str("event_code", code)
        .str("error_kind", kind)
        .raw("status", status)
        .str("request_id", rid)
        .str("method", method)
        .str("path", path)
        .err("err", err)
        .str("operation", method)
        .raw("duration_ms", elapsed)
        .ctx()
}

/// RequestLogger's fallback for a 5xx no handler reported (HTTP_UNREPORTED).
pub fn unreported(status: u16) {
    if current().is_some_and(|r| !r.error_reported()) {
        diagnostic(status, "HTTP_UNREPORTED", "internal", "", true);
    }
}

/// middleware.Recover's record for a handler panic.
pub fn panic_recovered(panic_type: &str) {
    if !claim_request_error() {
        return;
    }
    let Some(r) = current() else { return };
    Rec::error("http", "panic recovered in HTTP handler")
        .str("event_code", "HTTP_PANIC")
        .str("error_kind", "panic")
        .raw("duration_ms", r.elapsed_ms())
        .str("panic_type", panic_type)
        .str("method", &r.method)
        .str("path", &r.path)
        .str("request_id", &r.request_id)
        .str("stack", "")
        .ctx()
        .log();
}

/// The text Go's driver gives a database error (pgconn.PgError.Error(),
/// database/sql's ErrNoRows); other errors keep their own text.
pub fn db_err_text(e: &sqlx::Error) -> String {
    use sqlx::postgres::{PgDatabaseError, PgSeverity};
    match e {
        sqlx::Error::RowNotFound => "sql: no rows in result set".into(),
        // The pool's own limit, and what `db::within` gives for a deadline:
        // in Go the context ends both.
        sqlx::Error::PoolTimedOut => "context deadline exceeded".into(),
        sqlx::Error::Database(d) => match d.try_downcast_ref::<PgDatabaseError>() {
            Some(pg) => {
                let severity = match pg.severity() {
                    PgSeverity::Panic => "PANIC",
                    PgSeverity::Fatal => "FATAL",
                    PgSeverity::Error => "ERROR",
                    PgSeverity::Warning => "WARNING",
                    PgSeverity::Notice => "NOTICE",
                    PgSeverity::Debug => "DEBUG",
                    PgSeverity::Info => "INFO",
                    PgSeverity::Log => "LOG",
                };
                format!("{severity}: {} (SQLSTATE {})", pg.message(), pg.code())
            }
            None => d.to_string(),
        },
        // `db::Wrapped`.
        sqlx::Error::AnyDriverError(e) => e.to_string(),
        other => other.to_string(),
    }
}

/// `db_err_text` for any error value: a sqlx error gets the driver text,
/// anything else its Display.
pub fn err_text<E: std::fmt::Display + 'static>(e: &E) -> String {
    match (e as &dyn std::any::Any).downcast_ref::<sqlx::Error>() {
        Some(db) => db_err_text(db),
        None => e.to_string(),
    }
}

/// AppLogService.ConsumeRecord.
fn consume_record(
    sink: &AppLog,
    level: Level,
    message: &str,
    attrs: Vec<(String, String)>,
    request_id: &str,
) {
    let meta: BTreeMap<String, String> = attrs.into_iter().collect();
    let get = |k: &str| meta.get(k).map(String::as_str).unwrap_or("");
    let component = get("component");
    let mut category = if component.contains("voice") || component.contains("p2p") {
        "voice"
    } else if component.contains("auth") {
        "auth"
    } else if component.starts_with("ws") {
        "ws"
    } else if component.contains("livekit") {
        "livekit"
    } else {
        "general"
    };
    if !get("category").is_empty() {
        category = get("category");
    }
    let user = Some(get("user_id")).filter(|v| !v.is_empty());
    let server = Some(get("server_id")).filter(|v| !v.is_empty());
    sink.log(level, category, user, server, message, &meta, request_id);
}

#[cfg(test)]
mod tests {
    use super::*;

    // A time as Go's handlers print it (the text handler cuts to
    // milliseconds, JSON keeps the microseconds PostgreSQL stores).
    #[test]
    fn times_print_like_go() {
        let t = crate::gotime::parse_rfc3339("2026-12-19T12:34:56.789123Z").unwrap();
        let attrs = [("created_at".to_string(), Val::Time(t))];
        let offset = local_offset(t);
        let text = text_line(None, Sev::Warn, "m", &attrs);
        assert_eq!(
            text,
            format!(
                "level=WARN msg=m created_at={}\n",
                rfc3339_millis_at(t, offset)
            )
        );
        assert_eq!(rfc3339_millis_at(t, 0), "2026-12-19T12:34:56.789Z");
        assert_eq!(rfc3339_millis_at(t, 10800), "2026-12-19T15:34:56.789+03:00");
        let json = json_line(None, Sev::Warn, "m", &attrs);
        assert!(json.contains(":56.789123"), "{json}");
    }

    #[test]
    fn errors_reach_sentry_as_the_pipeline_left_them() {
        let taken = |rec: Rec| {
            REPORTED.with_borrow_mut(Vec::clear);
            rec.log();
            REPORTED.with_borrow_mut(std::mem::take)
        };
        assert!(taken(Rec::warn("ws", "w")).is_empty());
        assert!(taken(Rec::error("http", "m").str("event_kind", "http_access")).is_empty());
        // Kept out of app_logs, not out of Sentry.
        assert_eq!(
            taken(Rec::error("service.applog", "m").raw("skip_app_log", true)).len(),
            1
        );
        let got = taken(
            Rec::error(
                "x",
                "Authorization: Bearer abcdefghijklmnopqrstuvwxyz0123456789",
            )
            .str("password", "hunter2hunter2")
            .str("note", "postgres://user:s3cretpw@db/x")
            .str("big", &"a".repeat(4000))
            .str("dropped", &"b".repeat(4000)),
        );
        let text = format!("{got:?}");
        for secret in ["abcdefghijklmnop", "hunter2", "s3cretpw", "dropped"] {
            assert!(!text.contains(secret), "{secret} in {text}");
        }
        assert!(text.contains("\"password\", Str(\"***\")"), "{text}");
        // Lines some module formats itself take the same way.
        REPORTED.with_borrow_mut(Vec::clear);
        line(Sev::Info, "c", "fine a=1");
        line(
            Sev::Error,
            "c",
            &format!(
                "broke token=abc a=1 b={} c={}",
                "x".repeat(4000),
                "y".repeat(4000)
            ),
        );
        let got = REPORTED.with_borrow_mut(std::mem::take);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].0, "broke");
        let keys: Vec<&str> = got[0].1.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, ["component", "token", "a", "b"]);
        assert_eq!(got[0].1[1].1, Val::Str("***".into()));
    }

    #[test]
    fn the_access_line_is_request_loggers() {
        let req = Request::new("rid-1".into(), "GET", "/api/%68ealth");
        req.set_ip("127.0.0.1".into());
        let ms = std::time::Duration::from_millis;
        let attrs: Vec<(String, Val)> = access_rec(&req, 200, 19, ms(7))
            .attrs
            .into_iter()
            .map(|a| (a.key.clone(), safe_value(&a.key, a.value)))
            .collect();
        let keys: Vec<&str> = attrs.iter().map(|a| a.0.as_str()).collect();
        assert_eq!(
            keys,
            [
                "event_kind",
                "route",
                "request_id",
                "method",
                "path",
                "status",
                "bytes",
                "duration_ms",
                "ip"
            ]
        );
        let line = json_line(None, Sev::Info, "http request", &attrs);
        let tail = line.trim_end().split_once("\"level\"").unwrap().1;
        assert_eq!(
            tail,
            ":\"INFO\",\"msg\":\"http request\",\"event_kind\":\"http_access\",\"route\":\"unmatched\",\"request_id\":\"rid-1\",\"method\":\"GET\",\"path\":\"/api/health\",\"status\":200,\"bytes\":19,\"duration_ms\":7,\"ip\":\"127.0.0.1\"}"
        );
        // accessLogLevel: the quiet paths are Debug below 400, until 2 s.
        assert_eq!(access_level("/api/health", 200, ms(7)), Sev::Debug);
        assert_eq!(access_level("/api/health", 200, ms(2001)), Sev::Info);
        assert_eq!(access_level("/api/health", 404, ms(7)), Sev::Info);
        assert_eq!(
            access_level("/api/servers/x/music/state", 200, ms(7)),
            Sev::Debug
        );
        assert_eq!(access_level("/api/users/me", 200, ms(7)), Sev::Info);
        let text_value = |v: &str| {
            let mut out = String::new();
            text_string(&mut out, v);
            out
        };
        let slog_json_string = |v: &str| {
            let mut out = String::new();
            super::slog_json_string(&mut out, v);
            out
        };
        assert_eq!(text_value("GET /api/health"), "\"GET /api/health\"");
        assert_eq!(text_value("/api/health"), "/api/health");
        // needsQuoting and strconv.Quote, as the Go binary's log has them.
        assert_eq!(text_value(""), "\"\"");
        assert_eq!(text_value("/a\\b"), "/a\\b");
        assert_eq!(text_value("/a\\ b"), "\"/a\\\\ b\"");
        assert_eq!(text_value("/\u{fc}"), "/\u{fc}");
        assert_eq!(text_value("/\u{8}'"), "\"/\\b'\"");
        assert_eq!(text_value("/\u{1}"), "\"/\\x01\"");
        assert_eq!(text_value("/\u{200b}"), "\"/\\u200b\"");
        assert_eq!(text_value("/\u{a0}"), "\"/\\u00a0\"");
        // As Go's JSONHandler wrote them (path "/api/a<b>").
        assert_eq!(slog_json_string("/api/a<b>&"), "\"/api/a<b>&\"");
        assert_eq!(slog_json_string("a\u{8}b\u{2028}"), "\"a\\u0008b\\u2028\"");
        assert_eq!(slog_json_string("\\b\"\n"), "\"\\\\b\\\"\\n\"");
    }

    #[test]
    fn invite_paths_are_masked() {
        assert_eq!(
            diagnostic_path("/api/invites/abc123/join"),
            "/api/invites/{code}"
        );
        assert_eq!(diagnostic_path("/invite/xyz"), "/invite/{code}");
        assert_eq!(diagnostic_path("/api/servers/1"), "/api/servers/1");
        assert_eq!(unescape_path("/a/%FF/b%20c"), "/a/\u{fffd}/b c");
        assert_eq!(unescape_path("/a%2"), "/a%2");
        assert_eq!(unescape_path("/%FF%FE/x"), "/\u{fffd}/x");
    }

    /// Records written by Go 1.27.5's slog (generator: parity-notes/
    /// w13-startup.md): TextHandler, JSONHandler and the standard log's
    /// default handler, each without the time, plus both time formats.
    #[test]
    fn records_match_go_slog_output() {
        let vectors = include_str!("../tests/logx_slog_go_vectors.jsonl");
        let mut checked = 0;
        for line in vectors.lines() {
            let v: serde_json::Value = serde_json::from_str(line).unwrap();
            let handler = v["h"].as_str().unwrap();
            if handler == "time" {
                let nanos = i128::from(v["unix_nanos"].as_i64().unwrap());
                let offset = v["offset"].as_i64().unwrap();
                let text = v["text"].as_str().unwrap();
                let want = text
                    .strip_prefix("time=")
                    .and_then(|t| t.split(' ').next())
                    .unwrap();
                assert_eq!(rfc3339_millis_at(nanos, offset), want);
                // A zone with this fixed offset (a Windows zone without DST).
                let zone = crate::localtime::Zone::from_windows(
                    &crate::localtime::WindowsZone {
                        bias: -(offset / 60) as i32,
                        ..Default::default()
                    },
                    2026,
                );
                let json = v["json"].as_str().unwrap();
                let want = &json["{\"time\":\"".len()..json.find("\",").unwrap()];
                assert_eq!(crate::localtime::rfc3339_nano_in(&zone, nanos), want);
                checked += 1;
                continue;
            }
            let sev = match v["level"].as_str().unwrap() {
                "DEBUG" => Sev::Debug,
                "INFO" => Sev::Info,
                "WARN" => Sev::Warn,
                _ => Sev::Error,
            };
            let msg = v["msg"].as_str().unwrap();
            let attrs: Vec<(String, Val)> = v["attrs"]
                .as_array()
                .map(|a| a.as_slice())
                .unwrap_or_default()
                .iter()
                .map(|a| {
                    let key = a["k"].as_str().unwrap().to_string();
                    let value = match a["t"].as_str().unwrap() {
                        "str" => Val::Str(a["v"].as_str().unwrap().into()),
                        "int" | "bool" => Val::Raw(a["v"].to_string()),
                        "dur" => Val::Dur(a["v"].as_i64().unwrap()),
                        "strs" => Val::Strs(
                            a["v"]
                                .as_array()
                                .unwrap()
                                .iter()
                                .map(|e| e.as_str().unwrap().to_string())
                                .collect(),
                        ),
                        other => panic!("kind {other}"),
                    };
                    (key, value)
                })
                .collect();
            let got = match handler {
                "text" => text_line(None, sev, msg, &attrs),
                "json" => json_line(None, sev, msg, &attrs),
                // The default handler drops Debug (slog's default level).
                _ if sev < Sev::Info => String::new(),
                _ => std_line(None, "", sev, msg, &attrs),
            };
            assert_eq!(got, v["out"].as_str().unwrap(), "{line}");
            checked += 1;
        }
        assert_eq!(checked, 236);
    }

    // slog.Any of a map[string]any of map[string]any, as the runtime stats
    // record's http_routes; both lines printed by Go 1.27.5 through
    // logx.Init's handlers (process-log.mjs `minute` compares the record).
    #[test]
    fn maps_print_like_go() {
        let route = |n: u32| Val::Map(vec![("requests".into(), Val::Raw(n.to_string()))]);
        let attrs = vec![(
            "http_routes".to_string(),
            safe_value(
                "http_routes",
                Val::Map(vec![
                    ("GET /a<b>".into(), route(4)),
                    ("POST /api/auth/reset-password".into(), route(1)),
                ]),
            ),
        )];
        let [text, json] = include_str!("../tests/logx_map_go_vectors.txt")
            .lines()
            .collect::<Vec<_>>()[..]
        else {
            panic!("two lines")
        };
        assert_eq!(text_line(None, Sev::Info, "m", &attrs).trim_end(), text);
        assert_eq!(json_line(None, Sev::Info, "m", &attrs).trim_end(), json);
    }

    #[test]
    fn legacy_lines_split_into_message_and_attributes() {
        let (m, a) = split_line(r#"cycle start db_only=false n=3 path="a b" x=y"#);
        assert_eq!(m, "cycle start");
        assert_eq!(
            a,
            vec![
                ("db_only".to_string(), Val::Raw("false".into())),
                ("n".to_string(), Val::Raw("3".into())),
                ("path".to_string(), Val::Str("a b".into())),
                ("x".to_string(), Val::Str("y".into())),
            ]
        );
        assert_eq!(split_line("disabled (HF_TOKEN not set)").1, vec![]);
        let (m, a) = split_line(r#"failed err="x \"q\" \u{1b}" a=b=c"#);
        assert_eq!(m, "failed");
        assert_eq!(a[0].1, Val::Str("x \"q\" \u{1b}".into()));
        assert_eq!(a[1].1, Val::Str("b=c".into()));
        // A space-separated tail that is not all key=value stays in the message.
        assert_eq!(split_line("a b=c d").0, "a b=c d");
        // startup.rs's `err={e}` with a database error: Go's record has the
        // message alone and the whole text under err.
        let (m, a) = split_line(
            r#"failed to update server livekit refs table=servers err=error returned from database: update or delete on table "livekit_instances" violates foreign key constraint"#,
        );
        assert_eq!(m, "failed to update server livekit refs");
        assert_eq!(a[0].1, Val::Str("servers".into()));
        assert_eq!(
            a[1],
            (
                "err".to_string(),
                Val::Str(r#"error returned from database: update or delete on table "livekit_instances" violates foreign key constraint"#.into())
            )
        );
    }

    #[test]
    fn quoting_follows_needs_quoting() {
        for (s, quoted) in [
            ("", true),
            ("a\\b", false),
            ("\\", false),
            ("a b", true),
            ("\u{7f}", false),
            ("\u{a0}", true),
            ("\u{fffd}", true),
            ("\u{ad}", true),
            ("é", false),
            ("127.0.0.1:9090", false),
        ] {
            assert_eq!(needs_quoting(s), quoted, "{s:?}");
        }
    }
}
