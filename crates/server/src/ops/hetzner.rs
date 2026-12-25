//! The Hetzner Cloud API as HiChat's Go server uses it through hcloud-go
//! v2.53.0: `GET /v1/servers/{id}` for the vCPU count and
//! `GET /v1/servers/{id}/metrics` for the CPU and network series of the
//! last five minutes. Both the metrics collector and the admin live-metrics
//! route call it when HETZNER_API_TOKEN is set and the LiveKit instance has
//! a `hetzner_server_id`.
//!
//! The requests are the ones hcloud-go writes (same line, same headers in
//! the same order). The client's rules that reach HiChat are kept:
//!
//! - a 400..599 answer with a JSON error body is `"<message> (<code>)"`,
//!   with the `X-Correlation-Id` appended when the answer carries one; any
//!   other 400..599 answer is `hcloud: server responded with status code N`;
//! - `not_found` on the server lookup is "no such server", not an error;
//! - codes `conflict`, `rate_limit_exceeded`, `bad_gateway`, `timeout` and
//!   plain 502 / 504 answers are retried up to five times, waiting
//!   1 s, then 1 + rand·(2ⁿ − 1) s capped at 60 s;
//! - a network error that reports a timeout (the transport's dial and TLS
//!   handshake limits) is retried as well, while the context is live.
//!
//! hcloud-go's `&http.Client{}` is http.DefaultClient's setup: Go's
//! DefaultTransport (here `resend::default_transport()`, shared with the
//! e-mail client: ProxyFromEnvironment in all its forms, keep-alive, gzip),
//! no client timeout, and net/http's redirect rules. A body that fails
//! while it is read is returned bare (populateBody), without the
//! `Get "<url>":` of a failed exchange. Cancelling the call shuts its
//! socket at once.
//!
//! The endpoint is hcloud-go's constant; like Go there is no setting to
//! point it elsewhere.

use crate::email::resend;
use crate::gohttp;
use crate::gojson::{self, Scan, Value};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// hcloud.Endpoint.
const ENDPOINT: &str = "https://api.hetzner.cloud/v1";
/// hcloud.UserAgent ("hcloud-go/" + Version).
const USER_AGENT: &str = "hcloud-go/2.53.0";
/// The client's default retry budget.
const MAX_RETRIES: u32 = 5;

/// One failed call.
#[derive(Debug, Clone, PartialEq)]
enum Failure {
    /// hcloud.Error: the API's own error object.
    Api {
        code: String,
        message: String,
        correlation: String,
    },
    /// ErrStatusCode: a 400..599 answer without a usable error object.
    Status(u16),
    /// The request did not complete (url.Error around the cause), or its
    /// body failed (the bare read error); the flag is net.Error's
    /// Timeout().
    Net(String, bool),
    /// Anything else (request preparation, decoding).
    Other(String),
}

impl Failure {
    fn text(&self) -> String {
        match self {
            Failure::Api {
                code,
                message,
                correlation,
            } if correlation.is_empty() => format!("{message} ({code})"),
            Failure::Api {
                code,
                message,
                correlation,
            } => format!("{message} ({code}, {correlation})"),
            Failure::Status(status) => {
                format!("hcloud: server responded with status code {status}")
            }
            Failure::Net(text, _) | Failure::Other(text) => text.clone(),
        }
    }

    /// retryPolicy (client_handler_retry.go:58-88): the API's transient
    /// codes, a 502 or 504 without one, and a network error that reports a
    /// timeout (DefaultTransport's dial and TLS handshake limits; one at
    /// the caller's deadline is not retried, the context being done).
    fn retryable(&self) -> bool {
        match self {
            Failure::Api { code, .. } => matches!(
                code.as_str(),
                "conflict" | "rate_limit_exceeded" | "bad_gateway" | "timeout"
            ),
            Failure::Status(status) => matches!(status, 502 | 504),
            Failure::Net(_, timeout) => *timeout,
            Failure::Other(_) => false,
        }
    }
}

/// An answer below 400.
struct Answer {
    json: bool,
    body: Vec<u8>,
}

/// ExponentialBackoffWithOpts{Base: 1s, Multiplier: 2, Cap: 60s, Jitter}.
fn backoff(retries: u32, random: f64) -> Duration {
    let backoff = 2f64.powi(retries as i32).min(60.0);
    Duration::from_secs_f64((backoff - 1.0) * random + 1.0)
}

fn default_backoff(retries: u32) -> Duration {
    // 53 random bits, as rand.Float64 has.
    let bits = (uuid::Uuid::new_v4().as_u128() >> 75) as u64;
    backoff(retries, bits as f64 / (1u64 << 53) as f64)
}

/// httpguts.ValidHeaderFieldValue: no control character but a tab.
fn valid_header_value(v: &str) -> bool {
    v.bytes().all(|b| b == b'\t' || (b >= 0x20 && b != 0x7f))
}

#[derive(Clone)]
pub struct Client {
    token: String,
    endpoint: String,
    backoff: fn(u32) -> Duration,
    /// The caller's context: the collector's lifecycle, cancelled by its
    /// Stop. The admin route's requests are not cancelled.
    cancel: crate::shutdown::Cancel,
}

impl Client {
    /// hcloud.NewClient(hcloud.WithToken(token)).
    pub fn new(token: &str) -> Client {
        Client {
            token: token.to_string(),
            endpoint: ENDPOINT.to_string(),
            backoff: default_backoff,
            cancel: crate::shutdown::Cancel::never(),
        }
    }

    /// The same client under a context that `cancel` ends: a request in
    /// flight then fails at once with net/http's "context canceled".
    pub fn with_cancel(&self, cancel: crate::shutdown::Cancel) -> Client {
        Client {
            cancel,
            ..self.clone()
        }
    }

    /// One request, no retry, over `http` (hcloud's &http.Client{}; tests
    /// give it a proxy of their own) under `ctx`.
    fn once(
        &self,
        http: &gohttp::Client,
        path: &str,
        ctx: &gohttp::Ctx,
    ) -> Result<Answer, Failure> {
        let url = format!("{}{path}", self.endpoint);
        let Some(parsed) = crate::msgextras::gourl::parse(url.as_bytes()) else {
            return Err(Failure::Other(format!(
                "parse {}: invalid URL",
                go_quote(&url)
            )));
        };
        // Client.NewRequest's headers; Request.write trims the values
        // (textproto.TrimString), so blanks at the end of the token do not
        // reach the wire ("Bearer" alone for a token of blanks).
        let authorization = format!("Bearer {}", self.token);
        let req = gohttp::Request::get(
            parsed,
            &[
                ("User-Agent", USER_AGENT.as_bytes()),
                ("Accept", b"application/json"),
                ("Authorization", authorization.as_bytes()),
            ],
        );
        let mut resp = http
            .do_(req, ctx)
            .map_err(|e| Failure::Net(e.text(), e.cause.timeout))?;
        // populateBody: the whole body first, whatever the status; its
        // error is returned as it is.
        let mut body = Vec::new();
        if let Err(e) = std::io::Read::read_to_end(&mut resp.body, &mut body) {
            let timeout = e.kind() == std::io::ErrorKind::TimedOut;
            return Err(Failure::Net(e.to_string(), timeout));
        }
        let json = !body.is_empty() && resp.get("Content-Type").starts_with(b"application/json");
        if !(400..=599).contains(&resp.status) {
            return Ok(Answer { json, body });
        }
        // errorFromBody: only a JSON body that decodes and names a code or
        // a message is an API error.
        if json && let Some((code, message)) = api_error(&body) {
            return Err(Failure::Api {
                code,
                message,
                correlation: String::from_utf8_lossy(&resp.get("X-Correlation-Id")).into_owned(),
            });
        }
        Err(Failure::Status(resp.status))
    }

    /// The retry handler around one GET. Nothing is retried once the
    /// context (`deadline`, the cancel) is done, and a wait it ends returns
    /// the last error (client_handler_retry.go:21-52).
    async fn get(&self, path: String, deadline: Instant) -> Result<Answer, Failure> {
        // Client.NewRequest refuses a token that cannot be a header value.
        if !valid_header_value(&self.token) {
            return Err(Failure::Other(
                "authorization token contains invalid characters".into(),
            ));
        }
        self.get_over(&http_client(), path, deadline).await
    }

    async fn get_over(
        &self,
        http: &gohttp::Client,
        path: String,
        deadline: Instant,
    ) -> Result<Answer, Failure> {
        let mut retries = 0;
        let mut cancel = self.cancel.clone();
        // The request's context: the caller's deadline, and a cancel that
        // the caller's stop (or the caller giving up: the future dropped)
        // fires, which shuts the request's socket at once.
        let ctx = gohttp::Ctx {
            deadline: Some(deadline),
            cancel: gohttp::Cancel::new(),
        };
        let _abort = gohttp::CancelOnDrop(ctx.cancel.clone());
        loop {
            // A context already done: Do fails before it dials.
            if cancel.is_cancelled() {
                ctx.cancel.cancel();
            }
            let (client, http, path_now, job_ctx) =
                (self.clone(), http.clone(), path.clone(), ctx.clone());
            let mut job =
                tokio::task::spawn_blocking(move || client.once(&http, &path_now, &job_ctx));
            let joined = tokio::select! {
                biased;
                joined = &mut job => joined,
                _ = cancel.cancelled() => {
                    // The lifecycle context is cancelled under the request:
                    // the exchange fails at once with net/http's error.
                    ctx.cancel.cancel();
                    job.await
                }
            };
            let failure = match joined {
                Ok(Ok(answer)) => return Ok(answer),
                Ok(Err(failure)) => failure,
                Err(e) => return Err(Failure::Other(e.to_string())),
            };
            // ctx.Err() != nil: no retry.
            let now = Instant::now();
            if cancel.is_cancelled()
                || now >= deadline
                || retries >= MAX_RETRIES
                || !failure.retryable()
            {
                return Err(failure);
            }
            let wait = (self.backoff)(retries);
            let until = (now + wait).min(deadline);
            if cancel
                .alive(tokio::time::sleep_until(until.into()))
                .await
                .is_none()
                || until >= deadline
            {
                return Err(failure);
            }
            retries += 1;
        }
    }

    /// ServerClient.GetByID reduced to what HiChat reads: None when the
    /// server does not exist (`not_found`), else `server.server_type.cores`
    /// (0 when the answer does not carry it).
    pub async fn server_cores(&self, id: i64, deadline: Instant) -> Result<Option<i64>, String> {
        match self.get(format!("/servers/{id}"), deadline).await {
            Ok(answer) => decode_answer(&answer, decode_server).map(Some),
            Err(Failure::Api { code, .. }) if code == "not_found" => Ok(None),
            Err(failure) => Err(failure.text()),
        }
    }

    /// ServerClient.GetMetrics for the cpu and network series between two
    /// Unix times: every series with its values, in the answer's order.
    pub async fn server_metrics(
        &self,
        id: i64,
        start: i64,
        end: i64,
        deadline: Instant,
    ) -> Result<TimeSeries, String> {
        // url.Values.Encode: keys sorted, values escaped.
        let path = format!(
            "/servers/{id}/metrics?end={}&start={}&type=cpu&type=network",
            rfc3339(end).replace(':', "%3A"),
            rfc3339(start).replace(':', "%3A"),
        );
        match self.get(path, deadline).await {
            Ok(answer) => decode_answer(&answer, decode_metrics),
            Err(failure) => Err(failure.text()),
        }
    }
}

/// hcloud-go's `&http.Client{}`: DefaultTransport, no timeout, the
/// default redirect rules.
fn http_client() -> gohttp::Client {
    gohttp::Client {
        transport: resend::default_transport(),
        timeout: None,
        check_redirect: None,
        wrapped_transport: false,
    }
}

fn go_quote(s: &str) -> String {
    crate::social::go_quote(s)
}

/// t.Format(time.RFC3339) of a Unix time in UTC.
fn rfc3339(unix: i64) -> String {
    let (y, m, d) = crate::gotime::civil(unix.div_euclid(86_400));
    let sod = unix.rem_euclid(86_400);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        sod / 3600,
        sod / 60 % 60,
        sod % 60
    )
}

// ---- decoding --------------------------------------------------------

/// The JSON kind names encoding/json uses in a type error.
fn kind(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Str(_) => "string",
        Value::Num(_) => "number",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// scanner.go's quoteChar.
fn quote_char(c: u8) -> String {
    match c {
        b'\'' => "'\\''".into(),
        b'"' => "'\"'".into(),
        _ => {
            let quoted = go_quote(&char::from(c).to_string());
            format!("'{}'", &quoted[1..quoted.len() - 1])
        }
    }
}

/// json.Unmarshal's document check. The texts for an empty or cut-off
/// document, a first byte that starts no value and bytes after the value
/// are Go's; any other syntax error has a text of its own here.
fn parse(body: &[u8]) -> Result<Value, String> {
    let space = |b: &u8| matches!(b, b' ' | b'\t' | b'\r' | b'\n');
    match gojson::scan_first(body) {
        Scan::Empty | Scan::Incomplete => Err("unexpected end of JSON input".into()),
        Scan::Syntax => {
            let first = body.iter().copied().find(|b| !space(b)).unwrap_or(b' ');
            if matches!(
                first,
                b'{' | b'[' | b'"' | b'-' | b'0'..=b'9' | b't' | b'f' | b'n'
            ) {
                Err("invalid character in JSON input".into())
            } else {
                Err(format!(
                    "invalid character {} looking for beginning of value",
                    quote_char(first)
                ))
            }
        }
        Scan::Complete(end) => match body[end..].iter().find(|b| !space(b)) {
            Some(extra) => Err(format!(
                "invalid character {} after top-level value",
                quote_char(*extra)
            )),
            None => {
                gojson::parse_document(body).ok_or_else(|| "invalid character in JSON input".into())
            }
        },
    }
}

/// The members of an object a struct field named `name` takes, in order
/// (encoding/json matches the exact name, else case-insensitively).
fn members<'a>(object: &'a [(String, Value)], name: &'a str) -> impl Iterator<Item = &'a Value> {
    object
        .iter()
        .filter(move |(k, _)| gojson::field_index(&[name], k).is_some())
        .map(|(_, v)| v)
}

/// A value that must be a JSON object for the Go field `path` of `ty`.
/// `null` leaves the field alone, as encoding/json does.
fn object<'a>(
    v: &'a Value,
    path: &str,
    ty: &str,
    err: &mut Option<String>,
) -> Option<&'a [(String, Value)]> {
    match v {
        Value::Object(m) => Some(m),
        Value::Null => None,
        other => {
            err.get_or_insert_with(|| {
                format!(
                    "json: cannot unmarshal {} into Go struct field {path} of type {ty}",
                    kind(other)
                )
            });
            None
        }
    }
}

/// The top-level value of a response struct `ty`.
fn top<'a>(doc: &'a Value, ty: &str) -> Result<&'a [(String, Value)], String> {
    match doc {
        Value::Object(m) => Ok(m),
        Value::Null => Ok(&[]),
        other => Err(format!(
            "json: cannot unmarshal {} into Go value of type {ty}",
            kind(other)
        )),
    }
}

/// parseHandler: a JSON answer must decode as schema.MetaResponse first,
/// then the body decodes into the call's schema whatever its content type.
fn decode_answer<T>(answer: &Answer, decode: fn(&Value) -> Result<T, String>) -> Result<T, String> {
    let meta = |e: String| format!("hcloud: error reading response meta data: {e}");
    if answer.json {
        let doc = parse(&answer.body).map_err(meta)?;
        let mut err = None;
        for v in members(top(&doc, "schema.MetaResponse").map_err(meta)?, "meta") {
            if let Some(m) = object(v, "MetaResponse.meta", "schema.Meta", &mut err) {
                for p in members(m, "pagination") {
                    object(
                        p,
                        "MetaResponse.meta.pagination",
                        "schema.MetaPagination",
                        &mut err,
                    );
                }
            }
        }
        if let Some(e) = err {
            return Err(meta(e));
        }
    }
    decode(&parse(&answer.body)?)
}

/// errorFromBody's schema.ErrorResponse: (code, message) when the body
/// decodes without a type error and names at least one of them.
fn api_error(body: &[u8]) -> Option<(String, String)> {
    let doc = parse(body).ok()?;
    let (mut code, mut message) = (String::new(), String::new());
    for v in members(top(&doc, "schema.ErrorResponse").ok()?, "error") {
        let fields = match v {
            Value::Object(m) => m,
            Value::Null => continue,
            _ => return None,
        };
        for (name, slot) in [("code", &mut code), ("message", &mut message)] {
            for f in members(fields, name) {
                match f {
                    Value::Str(s) => *slot = s.clone(),
                    Value::Null => {}
                    _ => return None,
                }
            }
        }
    }
    (!code.is_empty() || !message.is_empty()).then_some((code, message))
}

/// schema.ServerGetResponse → server.server_type.cores. Only the fields on
/// that path are type-checked; Go also refuses a wrong type anywhere else in
/// the server object.
fn decode_server(doc: &Value) -> Result<i64, String> {
    const FIELD: &str = "ServerGetResponse.server.server_type.cores";
    let (mut cores, mut err) = (0, None);
    for server in members(top(doc, "schema.ServerGetResponse")?, "server") {
        let Some(server) = object(
            server,
            "ServerGetResponse.server",
            "schema.Server",
            &mut err,
        ) else {
            continue;
        };
        for ty in members(server, "server_type") {
            let Some(ty) = object(
                ty,
                "ServerGetResponse.server.server_type",
                "schema.ServerType",
                &mut err,
            ) else {
                continue;
            };
            for v in members(ty, "cores") {
                match v {
                    Value::Null => {}
                    Value::Num(literal) => match literal.parse::<i64>() {
                        Ok(n) => cores = n,
                        Err(_) => {
                            err.get_or_insert_with(|| {
                                format!(
                                    "json: cannot unmarshal number {literal} into Go struct field {FIELD} of type int"
                                )
                            });
                        }
                    },
                    other => {
                        err.get_or_insert_with(|| {
                            format!(
                                "json: cannot unmarshal {} into Go struct field {FIELD} of type int",
                                kind(other)
                            )
                        });
                    }
                }
            }
        }
    }
    err.map_or(Ok(cores), Err)
}

/// ServerMetrics.TimeSeries: each series' values (the string half of every
/// `[timestamp, "value"]` pair), a later series of the same name replacing
/// an earlier one.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct TimeSeries(Vec<(String, Vec<String>)>);

impl TimeSeries {
    /// The last value of a series, if it has one.
    fn last(&self, name: &str) -> Option<&str> {
        self.0
            .iter()
            .rev()
            .find(|(k, _)| k == name)
            .and_then(|(_, values)| values.last())
            .map(String::as_str)
    }
}

/// fmt's %v of a float64: strconv's 'g' with the shortest digits, which
/// switches to an exponent below 1e-4 and from 1e+06 up.
fn go_g(f: f64) -> String {
    if f.is_nan() {
        return "NaN".into();
    }
    if f.is_infinite() {
        return if f > 0.0 { "+Inf" } else { "-Inf" }.into();
    }
    if f == 0.0 {
        return if f.is_sign_negative() { "-0" } else { "0" }.into();
    }
    let sci = format!("{f:e}");
    let (mantissa, exp) = sci.split_once('e').unwrap_or((&sci, "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    if !(-4..6).contains(&exp) {
        let sign = if exp < 0 { '-' } else { '+' };
        return format!("{mantissa}e{sign}{:02}", exp.abs());
    }
    format!("{f}")
}

/// fmt's %v of a decoded JSON value (`any` holding nil, bool, float64,
/// string, []any or map[string]any).
fn go_v(v: &Value) -> String {
    use gojson::Step;
    let mut out = String::new();
    let mut after = false;
    // The last duplicate wins; fmt prints a map's keys sorted.
    for step in v.clone().into_any().steps() {
        if after && !matches!(step, Step::EndArray | Step::EndObject) {
            out.push(' ');
        }
        after = !matches!(step, Step::Array | Step::Object | Step::Key(_));
        match step {
            Step::Null => out.push_str("<nil>"),
            Step::Bool(b) => out.push_str(if b { "true" } else { "false" }),
            Step::Str(s) => out.push_str(s),
            Step::Num(n) => match n.parse::<f64>() {
                Ok(f) => out.push_str(&go_g(f)),
                Err(_) => out.push_str(n),
            },
            Step::Array => out.push('['),
            Step::EndArray | Step::EndObject => out.push(']'),
            Step::Object => out.push_str("map["),
            Step::Key(k) => {
                out.push_str(k);
                out.push(':');
            }
        }
    }
    out
}

/// serverMetricsTimeSeriesFromSchema.
fn tuples(values: &[Value]) -> Result<Vec<String>, String> {
    let mut out = Vec::with_capacity(values.len());
    for raw in values {
        let Value::Array(tuple) = raw else {
            return Err(format!("failed to convert value to tuple: {}", go_v(raw)));
        };
        if tuple.len() != 2 {
            return Err(format!(
                "invalid tuple size: {}: {}",
                tuple.len(),
                go_v(raw)
            ));
        }
        if !matches!(tuple[0], Value::Num(_)) {
            return Err(format!("convert to float64: {}", go_v(&tuple[0])));
        }
        let Value::Str(value) = &tuple[1] else {
            return Err(format!("not a string: {}", go_v(&tuple[1])));
        };
        out.push(value.clone());
    }
    Ok(out)
}

/// schema.ServerGetMetricsResponse, then ServerMetricsFromSchema. Go walks
/// the series in map order, so with several malformed series it reports
/// any one of them; this reports the first in the document.
fn decode_metrics(doc: &Value) -> Result<TimeSeries, String> {
    const METRICS: &str = "ServerGetMetricsResponse.metrics";
    const METRICS_TYPE: &str = "struct { Start time.Time \"json:\\\"start\\\"\"; End time.Time \"json:\\\"end\\\"\"; Step float64 \"json:\\\"step\\\"\"; TimeSeries map[string]schema.ServerTimeSeriesVals \"json:\\\"time_series\\\"\" }";
    let mut err: Option<String> = None;
    let mut raw: Vec<(String, &[Value])> = Vec::new();
    for metrics in members(top(doc, "schema.ServerGetMetricsResponse")?, "metrics") {
        let Some(metrics) = object(metrics, METRICS, METRICS_TYPE, &mut err) else {
            continue;
        };
        for (key, value) in metrics {
            let field = |name: &str| gojson::field_index(&[name], key).is_some();
            if field("start") || field("end") {
                // time.Time.UnmarshalJSON.
                match value {
                    Value::Null => {}
                    Value::Str(s) if crate::gotime::parse_rfc3339(s).is_some() => {}
                    Value::Str(s) => {
                        let q = go_quote(s);
                        err.get_or_insert_with(|| {
                            format!(
                                "parsing time {q} as \"2006-01-02T15:04:05Z07:00\": cannot parse {q} as \"2006\""
                            )
                        });
                    }
                    _ => {
                        err.get_or_insert_with(|| {
                            "Time.UnmarshalJSON: input is not a JSON string".into()
                        });
                    }
                }
            } else if field("step") {
                if !matches!(value, Value::Null | Value::Num(_)) {
                    err.get_or_insert_with(|| {
                        format!(
                            "json: cannot unmarshal {} into Go struct field {METRICS}.step of type float64",
                            kind(value)
                        )
                    });
                }
            } else if field("time_series") {
                let Some(series) = object(
                    value,
                    &format!("{METRICS}.time_series"),
                    "map[string]schema.ServerTimeSeriesVals",
                    &mut err,
                ) else {
                    continue;
                };
                for (name, vals) in series {
                    let mut values: &[Value] = &[];
                    if let Some(vals) = object(
                        vals,
                        &format!("{METRICS}.time_series"),
                        "schema.ServerTimeSeriesVals",
                        &mut err,
                    ) {
                        for v in members(vals, "values") {
                            match v {
                                Value::Array(items) => values = items,
                                Value::Null => values = &[],
                                other => {
                                    err.get_or_insert_with(|| {
                                        format!(
                                            "json: cannot unmarshal {} into Go struct field {METRICS}.time_series.values of type []interface {{}}",
                                            kind(other)
                                        )
                                    });
                                }
                            }
                        }
                    }
                    raw.push((name.clone(), values));
                }
            }
        }
    }
    if let Some(e) = err {
        return Err(e);
    }
    let mut out = Vec::with_capacity(raw.len());
    for (name, values) in raw {
        let values = tuples(values).map_err(|e| format!("convert response body: {e}"))?;
        out.push((name, values));
    }
    Ok(TimeSeries(out))
}

/// strconv.ParseFloat(s, 64) as far as a metric value goes: decimal and
/// exponent forms, "inf", "infinity" and "nan" in any case; a value out of
/// range is an error (Go returns ±Inf with ErrRange). Hexadecimal floats
/// and digit-separating underscores, which Go also reads, are refused.
fn parse_float(s: &str) -> Option<f64> {
    let f: f64 = s.parse().ok()?;
    let body = s.trim_start_matches(['+', '-']).to_ascii_lowercase();
    if f.is_infinite() && !matches!(body.as_str(), "inf" | "infinity") {
        return None;
    }
    Some(f)
}

/// The three numbers both callers read from the series: the last `cpu`
/// value divided by the vCPU count, and the last inbound and outbound
/// bandwidth values. A missing series or an unreadable value leaves 0.
fn reduce(series: &TimeSeries, vcpu_count: i64) -> (f64, f64, f64) {
    let last = |name: &str| series.last(name).and_then(parse_float);
    let cpu = match last("cpu") {
        Some(raw) if vcpu_count > 0 => raw / vcpu_count as f64,
        _ => 0.0,
    };
    (
        cpu,
        last("network.0.bandwidth.in").unwrap_or(0.0),
        last("network.0.bandwidth.out").unwrap_or(0.0),
    )
}

/// strconv.ParseInt(id, 10, 64) with its error text.
fn server_id(raw: &str) -> Result<i64, String> {
    crate::media::limits::parse_int64(raw)
}

// ---- the two callers ---------------------------------------------------

static CLIENT: OnceLock<Option<Client>> = OnceLock::new();

/// NewMetricsCollector / NewLiveKitAdminService: with a token both get a
/// client, and the collector says so once.
pub fn init(token: &str) {
    let client = (!token.is_empty()).then(|| Client::new(token));
    if client.is_some() {
        crate::logx::Rec::info("service.metrics", "Hetzner Cloud API enabled").log();
    }
    let _ = CLIENT.set(client);
}

/// The client, when HETZNER_API_TOKEN is set.
pub fn client() -> Option<&'static Client> {
    CLIENT.get().and_then(Option::as_ref)
}

/// metricsCollector.fetchHetznerMetrics: (cpu %, inbound bps, outbound bps)
/// for the window of `interval` seconds ending at `now`. `cache` is the
/// collector's vCPU cache; a server Hetzner does not know counts 0 vCPUs
/// and is asked again next time.
pub async fn collector_fetch(
    client: &Client,
    cache: &mut HashMap<i64, i64>,
    raw_id: &str,
    now: i64,
    interval: i64,
    deadline: Instant,
) -> Result<(f64, f64, f64), String> {
    let id = server_id(raw_id)?;
    let vcpu_count = match cache.get(&id) {
        Some(count) => *count,
        None => match client.server_cores(id, deadline).await? {
            None => 0,
            Some(cores) => {
                let cores = if cores > 0 { cores } else { 1 };
                cache.insert(id, cores);
                crate::logx::Rec::info("service.metrics", "cached vCPU count for Hetzner server")
                    .raw("server_id", id)
                    .raw("cores", cores)
                    .log();
                cores
            }
        },
    };
    let series = client
        .server_metrics(id, now - interval, now, deadline)
        .await?;
    Ok(reduce(&series, vcpu_count))
}

/// livekitAdminService.vcpuCache.
static REALTIME_CACHE: Mutex<Option<HashMap<i64, i64>>> = Mutex::new(None);

/// livekitAdminService.fetchHetznerMetricsRT: the last five minutes. Its
/// cache is its own; a server Hetzner does not know is cached as 1 vCPU.
pub async fn realtime_fetch(
    client: &Client,
    raw_id: &str,
    now: i64,
    deadline: Instant,
) -> Result<(f64, f64, f64), String> {
    let id = server_id(raw_id)?;
    let cached = REALTIME_CACHE
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .as_ref()
        .and_then(|m| m.get(&id).copied());
    let vcpu_count = match cached {
        Some(count) => count,
        None => {
            let count = match client.server_cores(id, deadline).await? {
                Some(cores) if cores > 0 => cores,
                _ => 1,
            };
            REALTIME_CACHE
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get_or_insert_with(HashMap::new)
                .insert(id, count);
            count
        }
    };
    let series = client.server_metrics(id, now - 300, now, deadline).await?;
    Ok(reduce(&series, vcpu_count))
}

#[cfg(test)]
pub(crate) mod tests;
