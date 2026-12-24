//! Responses byte-compatible with the Go server (server/pkg/response.go and
//! net/http.Error).
//!
//! Go's json.Encoder escapes `<`, `>`, `&`, U+2028 and U+2029 inside strings
//! and ends with "\n"; map keys are sorted; struct fields keep declaration
//! order. Clients and caches see these bytes, so they are reproduced exactly.

use axum::body::Body;
use axum::http::{HeaderValue, Response, StatusCode, header};
use serde_json::Value;

/// json.Marshal string escaping on top of serde_json output.
pub fn go_escape(json: String) -> String {
    if !json.contains(['<', '>', '&', '\u{2028}', '\u{2029}']) {
        return json;
    }
    // These characters can only occur inside JSON strings, so a plain
    // replacement over the whole document is exact.
    json.replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('&', "\\u0026")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

/// json.NewEncoder(w).Encode(v) for a map/any value: sorted keys, "\n" at the end.
pub fn encode(value: &Value) -> String {
    let mut s = go_escape(serde_json::to_string(value).expect("serializable"));
    s.push('\n');
    s
}

pub fn json_string(s: &str) -> String {
    go_escape(serde_json::to_string(s).expect("string"))
}

pub fn json_response(status: StatusCode, body: String) -> Response<Body> {
    let mut res = Response::new(Body::from(body));
    *res.status_mut() = status;
    res.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    res
}

/// pkg.writeError: APIResponse{Success:false, Error, Code, CorrelationID} with
/// omitempty, in struct order.
pub fn write_error(
    status: StatusCode,
    message: &str,
    code: &str,
    correlation_id: &str,
) -> Response<Body> {
    let mut body = String::from("{\"success\":false");
    if !message.is_empty() {
        body.push_str(",\"error\":");
        body.push_str(&json_string(message));
    }
    if !code.is_empty() {
        body.push_str(",\"code\":");
        body.push_str(&json_string(code));
    }
    if !correlation_id.is_empty() {
        body.push_str(",\"correlation_id\":");
        body.push_str(&json_string(correlation_id));
    }
    body.push_str("}\n");
    json_response(status, body)
}

/// pkg.ErrorWithMessage.
pub fn error_message(status: StatusCode, message: &str) -> Response<Body> {
    write_error(status, message, "", "")
}

/// pkg.ErrorWithCode: a message and a code, no correlation id.
pub fn error_code(status: StatusCode, message: &str, code: &str) -> Response<Body> {
    write_error(status, message, code, "")
}

/// pkg.JSON: `{"success":true,"data":...}` around already encoded data.
pub fn success(status: StatusCode, data: &str) -> Response<Body> {
    json_response(status, format!("{{\"success\":true,\"data\":{data}}}\n"))
}

/// A JSON object written field by field, in Go struct declaration order.
pub struct Obj(String);

impl Obj {
    pub fn new() -> Self {
        Obj(String::from("{"))
    }
    pub fn raw(mut self, key: &str, json: &str) -> Self {
        if self.0.len() > 1 {
            self.0.push(',');
        }
        self.0.push_str(&json_string(key));
        self.0.push(':');
        self.0.push_str(json);
        self
    }
    pub fn str(self, key: &str, value: &str) -> Self {
        self.raw(key, &json_string(value))
    }
    pub fn opt_str(self, key: &str, value: Option<&str>) -> Self {
        match value {
            Some(v) => self.str(key, v),
            None => self.raw(key, "null"),
        }
    }
    pub fn bool(self, key: &str, value: bool) -> Self {
        self.raw(key, if value { "true" } else { "false" })
    }
    pub fn finish(mut self) -> String {
        self.0.push('}');
        self.0
    }
}

/// The sentinel errors of server/pkg/errors.go with their status and code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sentinel {
    NotFound,
    Unauthorized,
    Forbidden,
    AlreadyExists,
    Conflict,
    BadRequest,
    Internal,
}

impl Sentinel {
    fn text(self) -> &'static str {
        match self {
            Sentinel::NotFound => "not found",
            Sentinel::Unauthorized => "unauthorized",
            Sentinel::Forbidden => "forbidden",
            Sentinel::AlreadyExists => "already exists",
            Sentinel::Conflict => "conflict",
            Sentinel::BadRequest => "bad request",
            Sentinel::Internal => "internal error",
        }
    }
    fn status(self) -> StatusCode {
        match self {
            Sentinel::NotFound => StatusCode::NOT_FOUND,
            Sentinel::Unauthorized => StatusCode::UNAUTHORIZED,
            Sentinel::Forbidden => StatusCode::FORBIDDEN,
            Sentinel::AlreadyExists | Sentinel::Conflict => StatusCode::CONFLICT,
            Sentinel::BadRequest => StatusCode::BAD_REQUEST,
            Sentinel::Internal => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
    fn code(self) -> &'static str {
        match self {
            Sentinel::NotFound => "NOT_FOUND",
            Sentinel::Unauthorized => "UNAUTHORIZED",
            Sentinel::Forbidden => "FORBIDDEN",
            Sentinel::AlreadyExists => "ALREADY_EXISTS",
            Sentinel::Conflict => "CONFLICT",
            Sentinel::BadRequest => "BAD_REQUEST",
            Sentinel::Internal => "INTERNAL",
        }
    }
}

/// An error as Go builds it: `fmt.Errorf("%w: detail", pkg.ErrX)`, or the bare sentinel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoError {
    pub sentinel: Sentinel,
    pub detail: Option<String>,
    /// The whole err.Error() text, for a chain that does not start with the
    /// sentinel ("update preferences: …: bad request").
    pub text: Option<String>,
}

impl GoError {
    pub fn new(sentinel: Sentinel, detail: impl Into<String>) -> Self {
        GoError {
            sentinel,
            detail: Some(detail.into()),
            text: None,
        }
    }
    pub fn bare(sentinel: Sentinel) -> Self {
        GoError {
            sentinel,
            detail: None,
            text: None,
        }
    }
    /// An error whose message is `text` as a whole and whose chain holds
    /// `sentinel` somewhere.
    pub fn chain(sentinel: Sentinel, text: impl Into<String>) -> Self {
        GoError {
            sentinel,
            detail: None,
            text: Some(text.into()),
        }
    }
    pub fn message(&self) -> String {
        if let Some(t) = &self.text {
            return t.clone();
        }
        match &self.detail {
            Some(d) => format!("{}: {d}", self.sentinel.text()),
            None => self.sentinel.text().to_string(),
        }
    }
}

/// `fmt.Errorf("<context>: %w", err)` around an error without a sentinel: a
/// 500 whose text only its log record has.
pub fn internal<E: std::fmt::Display + 'static>(context: &str, e: E) -> GoError {
    let text = crate::logx::err_text(&e);
    if context.is_empty() {
        return GoError::chain(Sentinel::Internal, text);
    }
    GoError::chain(Sentinel::Internal, format!("{context}: {text}"))
}

/// `fmt.Errorf("<context>: %w", err)` on a result.
pub trait Wrap<T> {
    fn wrap(self, context: &str) -> Result<T, GoError>;
}

impl<T> Wrap<T> for Result<T, sqlx::Error> {
    fn wrap(self, context: &str) -> Result<T, GoError> {
        self.map_err(|e| internal(context, e))
    }
}

impl<T> Wrap<T> for Result<T, GoError> {
    /// The sentinel stays, and with it the status.
    fn wrap(self, context: &str) -> Result<T, GoError> {
        self.map_err(|e| GoError::chain(e.sentinel, format!("{context}: {}", e.message())))
    }
}

/// pkg.Error / pkg.ErrorCtxErr inside the request logger: message, code and the
/// request id as correlation_id; 5xx messages are replaced.
pub fn error(err: &GoError, request_id: &str) -> Response<Body> {
    let status = err.sentinel.status();
    let message = if status.is_server_error() {
        crate::logx::pkg_error(status.as_u16(), &err.message());
        "internal server error".to_string()
    } else {
        err.message()
    };
    write_error(status, &message, err.sentinel.code(), request_id)
}

/// net/http.Error: text/plain, nosniff, message + "\n".
pub fn http_error(status: StatusCode, message: &str) -> Response<Body> {
    let mut res = Response::new(Body::from(format!("{message}\n")));
    *res.status_mut() = status;
    let h = res.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    res
}

/// net/http.Redirect with 307 for a URL that already starts with "/". The
/// query in it may hold any byte Go takes in a request line: the page has it
/// as it is, the Location with non-ASCII escaped (hexEscapeNonASCII, in
/// lower-case hex).
pub fn redirect_307(method: &str, location: &[u8]) -> Response<Body> {
    let body = if method == "GET" {
        let mut page = b"<a href=\"".to_vec();
        for chunk in location.utf8_chunks() {
            page.extend_from_slice(html_escape(chunk.valid()).as_bytes());
            page.extend_from_slice(chunk.invalid());
        }
        page.extend_from_slice(b"\">Temporary Redirect</a>.\n\n");
        page
    } else {
        Vec::new()
    };
    // A HEAD is answered by WriteHeader alone: no Content-Length.
    let mut res = Response::new(if method == "HEAD" {
        crate::servecontent::no_body(method)
    } else {
        Body::from(body)
    });
    *res.status_mut() = StatusCode::TEMPORARY_REDIRECT;
    let h = res.headers_mut();
    let location: String = location
        .iter()
        .map(|c| match c {
            0x80.. => format!("%{c:x}"),
            c => char::from(*c).to_string(),
        })
        .collect();
    if let Ok(v) = HeaderValue::from_str(&location) {
        h.insert(header::LOCATION, v);
    }
    if method == "GET" || method == "HEAD" {
        h.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/html; charset=utf-8"),
        );
    }
    res
}

/// html.EscapeString.
fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('\'', "&#39;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&#34;")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The same form as Go's answer to `GET /api//health` with a raw query
    /// (http-wire.mjs, `targets`).
    #[tokio::test]
    async fn a_redirect_repeats_the_query_as_sent() {
        let res = redirect_307("GET", b"/api/x?a=<\xc3\xbc\xff>&b");
        assert_eq!(res.headers()["location"], "/api/x?a=<%c3%bc%ff>&b");
        let body = axum::body::to_bytes(res.into_body(), 1000).await.unwrap();
        assert_eq!(
            &body[..],
            b"<a href=\"/api/x?a=&lt;\xc3\xbc\xff&gt;&amp;b\">Temporary Redirect</a>.\n\n"
        );
    }

    #[test]
    fn encodes_like_go_json_encoder() {
        assert_eq!(
            encode(&json!({"b": 1, "a": "<x&y>"})),
            "{\"a\":\"\\u003cx\\u0026y\\u003e\",\"b\":1}\n"
        );
    }

    #[test]
    fn error_shapes_match_go() {
        let plain = error_message(StatusCode::UNAUTHORIZED, "authorization header required");
        assert_eq!(plain.status(), 401);
        let err = GoError::new(Sentinel::Unauthorized, "invalid token");
        assert_eq!(err.message(), "unauthorized: invalid token");
        let internal = GoError::bare(Sentinel::Internal);
        assert_eq!(error(&internal, "id").status(), 500);
    }
}
