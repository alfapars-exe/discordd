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

/// Records the matched route pattern ("METHOD /pattern").
pub fn set_route(method: &str, pattern: &str) {
    if let Some(r) = current() {
        let _ = r.route.set(format!("{method} {pattern}"));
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
fn unescape_path(raw: &str) -> String {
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

// ---------------------------------------------------------------- access line

/// slog's levels, as numbers (Debug -4, Info 0, Warn 4, Error 8).
const DEBUG: i8 = -4;
const INFO: i8 = 0;

/// logx.Init's handler level: LOG_LEVEL (config.Load validated it).
fn min_level() -> i8 {
    static LEVEL: OnceLock<i8> = OnceLock::new();
    *LEVEL.get_or_init(|| {
        match std::env::var("LOG_LEVEL")
            .unwrap_or_default()
            .to_lowercase()
            .as_str()
        {
            "debug" => DEBUG,
            "warn" => 4,
            "error" => 8,
            _ => INFO,
        }
    })
}

/// LOG_FORMAT=text selects slog's TextHandler, json its JSONHandler;
/// unset, config.defaultLogFormat decides by ENVIRONMENT (text for
/// development, dev and local; production by default).
fn text_format() -> bool {
    static TEXT: OnceLock<bool> = OnceLock::new();
    *TEXT.get_or_init(|| match std::env::var("LOG_FORMAT") {
        Ok(f) => f.eq_ignore_ascii_case("text"),
        Err(_) => matches!(
            std::env::var("ENVIRONMENT").as_deref(),
            Ok("development" | "dev" | "local")
        ),
    })
}

/// middleware.accessLogLevel, then the raise to Info past two seconds.
fn access_level(path: &str, status: u16, duration: std::time::Duration) -> i8 {
    let quiet = status < 400
        && (matches!(
            path,
            "/api/client-log" | "/api/version" | "/api/health" | "/api/ready"
        ) || path.ends_with("/music/state"));
    if quiet && duration <= std::time::Duration::from_secs(2) {
        DEBUG
    } else {
        INFO
    }
}

/// The access line's attributes in RequestLogger's order (request_logger.go
/// `logger.LogAttrs(ctx, level, "http request", …)`); numbers unquoted.
fn access_attrs(
    req: &Request,
    status: u16,
    bytes: u64,
    duration: std::time::Duration,
) -> Vec<(&'static str, String, bool)> {
    let text = |v: &str| safe_log_string(v, 4096);
    vec![
        ("event_kind", "http_access".to_string(), false),
        ("route", text(req.route()), false),
        ("request_id", text(&req.request_id), false),
        ("method", text(&req.method), false),
        ("path", text(&req.path), false),
        ("status", status.to_string(), true),
        ("bytes", bytes.to_string(), true),
        ("duration_ms", duration.as_millis().to_string(), true),
        (
            "ip",
            text(req.ip.get().map(String::as_str).unwrap_or_default()),
            false,
        ),
    ]
}

/// slog JSONHandler's string (appendEscapedJSONString): no HTML escaping;
/// U+2028 and U+2029 escaped; control bytes as \n, \r, \t or \u00XX.
fn slog_json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// slog TextHandler's time: RFC 3339 with milliseconds, in time.Local.
/// (JSONHandler writes the time as time.RFC3339Nano.)
fn log_time() -> String {
    let nanos = crate::gotime::now_nanos();
    let sec = nanos.div_euclid(1_000_000_000) as i64;
    let millis = nanos.rem_euclid(1_000_000_000) / 1_000_000;
    let zone = crate::localtime::local();
    let (y, m, d, h, min, s) = zone.fields(sec);
    let offset = zone.offset(sec) / 60;
    let zone_text = if offset == 0 {
        "Z".to_string()
    } else {
        let sign = if offset < 0 { '-' } else { '+' };
        format!("{sign}{:02}:{:02}", offset.abs() / 60, offset.abs() % 60)
    };
    format!("{y:04}-{m:02}-{d:02}T{h:02}:{min:02}:{s:02}.{millis:03}{zone_text}")
}

/// slog TextHandler's quoting (text_handler.go needsQuoting): a value that
/// is empty or holds a space, a quote, an equals sign, U+FFFD or a
/// non-printing character is written with strconv.Quote.
fn text_value(v: &str) -> String {
    let quoted = crate::social::go_quote_bytes(v.as_bytes());
    // strconv.Quote leaves a printing character as it is, and escapes every
    // other one; a backslash alone does not make slog quote.
    let plain = !v.is_empty()
        && !v.contains([' ', '=', '"', '\u{fffd}'])
        && quoted[1..quoted.len() - 1] == v.replace('\\', "\\\\");
    if plain { v.to_string() } else { quoted }
}

/// The access line in slog's form.
fn access_line(level: i8, attrs: &[(&'static str, String, bool)]) -> String {
    let level = if level == DEBUG { "DEBUG" } else { "INFO" };
    if text_format() {
        let mut line = format!("time={} level={level} msg=\"http request\"", log_time());
        for (k, v, raw) in attrs {
            let v = if *raw { v.clone() } else { text_value(v) };
            line.push_str(&format!(" {k}={v}"));
        }
        return line;
    }
    let mut line = format!(
        "{{\"time\":\"{}\",\"level\":\"{level}\",\"msg\":\"http request\"",
        crate::localtime::rfc3339_nano(crate::gotime::now_nanos())
    );
    for (k, v, raw) in attrs {
        let v = if *raw { v.clone() } else { slog_json_string(v) };
        line.push_str(&format!(",{}:{v}", slog_json_string(k)));
    }
    line.push('}');
    line
}

/// RequestLogger's access line for a request it saw to its end. Records of
/// kind http_access are not copied to app_logs (pipelineHandler).
pub fn access(req: &Request, status: u16, bytes: u64, duration: std::time::Duration) {
    let level = access_level(&req.path, status, duration);
    if level < min_level() {
        return;
    }
    let line = access_line(level, &access_attrs(req, status, bytes, duration));
    use std::io::Write;
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

// ---------------------------------------------------------------- records

/// One attribute: its key, its value as text and whether Go encodes it as
/// a JSON number or boolean (it counts against the budget unquoted).
struct Attr {
    key: String,
    value: String,
    raw: bool,
}

/// A record under construction (slog.LogAttrs).
pub struct Rec {
    level: Level,
    component: Option<String>,
    message: String,
    attrs: Vec<Attr>,
    ctx: bool,
}

impl Rec {
    /// A component logger's record (`component` is its first attribute).
    pub fn new(level: Level, component: &str, message: &str) -> Rec {
        Rec {
            level,
            component: Some(component.to_string()),
            message: message.to_string(),
            attrs: Vec::new(),
            ctx: false,
        }
    }
    pub fn warn(component: &str, message: &str) -> Rec {
        Rec::new(Level::Warn, component, message)
    }
    pub fn error(component: &str, message: &str) -> Rec {
        Rec::new(Level::Error, component, message)
    }
    /// A record of the default logger (slog.Warn/Error, no component).
    pub fn bare(level: Level, message: &str) -> Rec {
        Rec {
            level,
            component: None,
            message: message.to_string(),
            attrs: Vec::new(),
            ctx: false,
        }
    }
    pub fn str(mut self, key: &str, value: &str) -> Rec {
        self.attrs.push(Attr {
            key: key.to_string(),
            value: value.to_string(),
            raw: false,
        });
        self
    }
    /// A number or boolean attribute (slog.Int, slog.Bool, …).
    pub fn raw(mut self, key: &str, value: impl ToString) -> Rec {
        self.attrs.push(Attr {
            key: key.to_string(),
            value: value.to_string(),
            raw: true,
        });
        self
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
    /// Forwards the record without printing it (the caller prints its own
    /// line).
    pub fn forward(self) {
        self.handle(false);
    }

    /// pipelineHandler.Handle for a warn or error record.
    fn handle(self, print: bool) {
        let level = self.level;
        let message = safe_log_string(&self.message, 1024);
        let mut budget = 6500usize.saturating_sub(json_string(&message).len());
        let mut kept: Vec<(String, String)> = Vec::with_capacity(self.attrs.len() + 2);
        let (mut kind, mut skip, mut comp, mut has_rid) =
            (String::new(), false, String::new(), false);
        let component = self.component.clone();
        let all = component
            .iter()
            .map(|c| Attr {
                key: "component".into(),
                value: c.clone(),
                raw: false,
            })
            .chain(self.attrs);
        for a in all {
            match a.key.as_str() {
                "component" => comp = a.value.clone(),
                "event_kind" => kind = a.value.clone(),
                "request_id" => has_rid = !a.value.is_empty() || has_rid,
                "skip_app_log" => skip = a.raw && a.value == "true",
                _ => {}
            }
            let (value, raw) = if is_secret_key(&a.key) {
                ("***".to_string(), false)
            } else if a.raw {
                (a.value, true)
            } else {
                (safe_log_string(&a.value, 4096), false)
            };
            // {"key":value}
            let encoded = json_string(&a.key).len()
                + if raw {
                    value.len()
                } else {
                    json_string(&value).len()
                }
                + 3;
            if encoded > budget {
                continue;
            }
            budget -= encoded;
            kept.push((a.key, value));
        }
        let request = if self.ctx { current() } else { None };
        let request_id = request
            .as_ref()
            .map(|r| r.request_id.clone())
            .unwrap_or_default();
        if !has_rid && !request_id.is_empty() {
            kept.push(("request_id".into(), request_id.clone()));
        }
        if print {
            let line: String = kept
                .iter()
                .filter(|(k, _)| k != "component")
                .map(|(k, v)| format!(" {k}={v:?}"))
                .collect();
            let tag = if level == Level::Error {
                "ERROR"
            } else {
                "WARN"
            };
            match &component {
                Some(c) => eprintln!("{tag} {c} {message}{line}"),
                None => eprintln!("{tag} {message}{line}"),
            }
        }
        if kind == "http_access"
            || skip
            || comp.starts_with("service.applog")
            || comp.starts_with("app_log.")
        {
            return;
        }
        if let Some(sink) = SINK.get()
            && !SINK_CLEARED.load(Ordering::SeqCst)
        {
            consume_record(sink, level, &message, kept, &request_id);
        }
    }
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

    #[test]
    fn the_access_line_is_request_loggers() {
        let req = Request::new("rid-1".into(), "GET", "/api/%68ealth");
        req.set_ip("127.0.0.1".into());
        let ms = std::time::Duration::from_millis;
        let attrs = access_attrs(&req, 200, 19, ms(7));
        let keys: Vec<&str> = attrs.iter().map(|a| a.0).collect();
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
        let line = access_line(INFO, &attrs);
        let tail = line.split_once(",\"level\"").unwrap().1;
        assert_eq!(
            tail,
            ":\"INFO\",\"msg\":\"http request\",\"event_kind\":\"http_access\",\"route\":\"unmatched\",\"request_id\":\"rid-1\",\"method\":\"GET\",\"path\":\"/api/health\",\"status\":200,\"bytes\":19,\"duration_ms\":7,\"ip\":\"127.0.0.1\"}"
        );
        // accessLogLevel: the quiet paths are Debug below 400, until 2 s.
        assert_eq!(access_level("/api/health", 200, ms(7)), DEBUG);
        assert_eq!(access_level("/api/health", 200, ms(2001)), INFO);
        assert_eq!(access_level("/api/health", 404, ms(7)), INFO);
        assert_eq!(
            access_level("/api/servers/x/music/state", 200, ms(7)),
            DEBUG
        );
        assert_eq!(access_level("/api/users/me", 200, ms(7)), INFO);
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
}
