//! What Go's net/http server does around the handlers, where hyper differs:
//! the requests it answers itself before any handler runs (`OPTIONS *`, a
//! request line it cannot parse), the end of a connection that carried a
//! CONNECT, and the text of the status line.

use axum::body::Body;
use axum::extract::Request;
use axum::http::{HeaderValue, Method, Response, StatusCode, header};

/// net/url's unescape in path mode: every `%` needs two hex digits after it.
fn valid_path_escapes(path: &str) -> bool {
    let b = path.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            if i + 2 >= b.len() || !b[i + 1].is_ascii_hexdigit() || !b[i + 2].is_ascii_hexdigit() {
                return false;
            }
            i += 3;
        } else {
            i += 1;
        }
    }
    true
}

/// globalOptionsHandler's limit on an `OPTIONS *` body (4 KiB).
const OPTIONS_BODY_LIMIT: u64 = 4 << 10;

/// serverHandler.ServeHTTP (net/http server.go) gives a request whose
/// method is OPTIONS and whose target is exactly `*` to globalOptionsHandler
/// and never to the server's own handler: `200 OK` with `Content-Length: 0`
/// and nothing else. No middleware ran, so there are no security headers,
/// no request id, no CORS headers and no access log, with or without a web
/// client.
///
/// That handler reads up to 4 KiB of a request body and gives up on a
/// longer one (MaxBytesReader), which closes the connection and says so. A
/// body within the limit is read and discarded by `linger::Turn::respond`
/// like any unread body. For a body with a declared length above the limit
/// the answer carries `Connection: close` here. A chunked body above 4 KiB
/// cannot be told apart at this point (its length is not known before it is
/// read): it is discarded up to 256 KiB and the connection stays open,
/// where Go closes it.
fn global_options(request: &Request) -> Option<Response<Body>> {
    let uri = request.uri();
    if request.method() != Method::OPTIONS || uri.path() != "*" || uri.query().is_some() {
        return None;
    }
    let mut res = Response::new(Body::empty());
    let declared = request
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    if declared.is_some_and(|n| n > OPTIONS_BODY_LIMIT) {
        res.headers_mut()
            .insert(header::CONNECTION, HeaderValue::from_static("close"));
    }
    Some(res)
}

/// What net/http answers by itself, before the server's handler and its
/// middleware see the request: `OPTIONS *` (see `global_options`), and the
/// request line it cannot parse.
///
/// readRequest fails on a request line whose path url.ParseRequestURI
/// refuses, and conn.serve answers `400 Bad Request` itself and closes the
/// connection: no middleware ran, so no security headers, no request id and
/// no access log. The query is not checked there (handlers parse it).
///
/// Go writes that answer raw, with no Content-Length and no Date; hyper
/// frames every response, so those two headers remain.
pub fn refuse(request: &Request) -> Option<Response<Body>> {
    if let Some(answer) = global_options(request) {
        return Some(answer);
    }
    if valid_path_escapes(request.uri().path()) {
        return None;
    }
    let mut res = Response::new(Body::from("400 Bad Request"));
    *res.status_mut() = StatusCode::BAD_REQUEST;
    let headers = res.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    headers.insert(header::CONNECTION, HeaderValue::from_static("close"));
    Some(res)
}

/// chunkWriter.writeHeader for a CONNECT that was not accepted (any status
/// but 2xx): "Don't reuse a connection after a CONNECT, even if we reject
/// it". The answer says `Connection: close` and the connection ends.
pub fn connect_refused(response: &mut Response<Body>) {
    response
        .headers_mut()
        .insert(header::CONNECTION, HeaderValue::from_static("close"));
}

/// http.StatusText where it is not the text hyper writes.
fn go_status_text(status: StatusCode) -> Option<&'static [u8]> {
    match status.as_u16() {
        413 => Some(b"Request Entity Too Large"),
        414 => Some(b"Request URI Too Long"),
        416 => Some(b"Requested Range Not Satisfiable"),
        _ => None,
    }
}

/// Makes the status line read as Go's does.
pub fn status_text(response: &mut Response<Body>) {
    if let Some(text) = go_status_text(response.status())
        && response.status().canonical_reason().map(str::as_bytes) != Some(text)
    {
        response
            .extensions_mut()
            .insert(hyper::ext::ReasonPhrase::from_static(text));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the "For web.rs" list of parity-notes/w8-frontend.md rests on.
    /// An absolute-form target without a path (`GET http://host HTTP/1.1`)
    /// has r.URL.Path "" in Go, and the mux sends it to "/" with a 307. The
    /// http crate stores such a target as "/", so it cannot be told from
    /// `GET http://host/`; only with a query is the missing path still
    /// visible.
    #[test]
    fn an_absolute_target_without_a_path_reads_as_a_slash() {
        let parse = |target: &str| target.parse::<axum::http::Uri>().unwrap();
        assert_eq!(parse("http://h").path(), "/");
        assert_eq!(
            parse("http://h").path_and_query(),
            parse("http://h/").path_and_query()
        );
        for (target, path, pathless) in [
            ("http://127.0.0.1:1?x=1", "/", true),
            ("http://127.0.0.1:1/?x=1", "/", false),
            ("http://127.0.0.1:1/a?x=1", "/a", false),
            ("/?x=1", "/", false),
            ("/a", "/a", false),
        ] {
            let uri = parse(target);
            assert_eq!(uri.path(), path, "{target}");
            let got = uri
                .path_and_query()
                .is_some_and(|pq| !pq.as_str().starts_with('/'));
            assert_eq!(got, pathless, "{target}");
        }
    }

    #[test]
    fn path_escapes() {
        for ok in [
            "/",
            "/a%20b",
            "/%2F%2f",
            "/a%C3%BCb",
            "/%00",
            "/100%25",
            "/a/b.c",
        ] {
            assert!(valid_path_escapes(ok), "{ok}");
        }
        for bad in [
            "/%", "/%a", "/%zz", "/ok%2", "/a%2", "/%g0", "/%0g", "/x%%20", "/a%",
        ] {
            assert!(!valid_path_escapes(bad), "{bad}");
        }
    }

    #[test]
    fn refused_request_line() {
        let req = |uri: &str| Request::builder().uri(uri).body(Body::empty()).unwrap();
        assert!(refuse(&req("/api/health?x=%zz")).is_none());
        assert!(refuse(&req("/a%20b")).is_none());
        let res = refuse(&req("/api/%zz")).unwrap();
        assert_eq!(res.status(), StatusCode::BAD_REQUEST);
        assert_eq!(res.headers()["connection"], "close");
        assert_eq!(res.headers()["content-type"], "text/plain; charset=utf-8");
        assert_eq!(res.headers().len(), 2);
    }

    #[test]
    fn options_star_is_answered_before_any_handler() {
        let req = |method: &str, uri: &str, length: Option<&str>| {
            let mut b = Request::builder().method(method).uri(uri);
            if let Some(n) = length {
                b = b.header("content-length", n);
            }
            b.body(Body::empty()).unwrap()
        };
        let res = refuse(&req("OPTIONS", "*", None)).unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        // Nothing but what hyper frames it with (Content-Length: 0, Date).
        assert!(res.headers().is_empty());
        assert_eq!(axum::body::HttpBody::size_hint(res.body()).exact(), Some(0));
        // A body within globalOptionsHandler's 4 KiB is read and the
        // connection kept; a longer one closes it.
        for kept in ["0", "5", "4096"] {
            let res = refuse(&req("OPTIONS", "*", Some(kept))).unwrap();
            assert!(res.headers().is_empty(), "{kept}");
        }
        for closed in ["4097", "300000"] {
            let res = refuse(&req("OPTIONS", "*", Some(closed))).unwrap();
            assert_eq!(res.headers()["connection"], "close", "{closed}");
            assert_eq!(res.headers().len(), 1);
        }
        // Only that method on exactly that target.
        for (method, uri) in [
            ("GET", "*"),
            ("HEAD", "*"),
            ("POST", "*"),
            ("OPTIONS", "/"),
            ("OPTIONS", "/*"),
            ("OPTIONS", "/api/health"),
            ("options", "*"),
        ] {
            assert!(refuse(&req(method, uri, None)).is_none(), "{method} {uri}");
        }
    }

    #[test]
    fn status_line_text() {
        let line = |code: u16| {
            let mut res = Response::new(Body::empty());
            *res.status_mut() = StatusCode::from_u16(code).unwrap();
            status_text(&mut res);
            res.extensions()
                .get::<hyper::ext::ReasonPhrase>()
                .map(|r| String::from_utf8_lossy(r.as_bytes()).into_owned())
                .or_else(|| res.status().canonical_reason().map(str::to_string))
        };
        assert_eq!(
            line(416).as_deref(),
            Some("Requested Range Not Satisfiable")
        );
        assert_eq!(line(413).as_deref(), Some("Request Entity Too Large"));
        assert_eq!(line(414).as_deref(), Some("Request URI Too Long"));
        assert_eq!(line(404).as_deref(), Some("Not Found"));
        assert_eq!(line(200).as_deref(), Some("OK"));
    }
}
