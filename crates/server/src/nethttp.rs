//! What Go's net/http server does around the handlers, where hyper differs:
//! the request lines it refuses before any handler runs, and the text of
//! the status line.

use axum::body::Body;
use axum::extract::Request;
use axum::http::{HeaderValue, Response, StatusCode, header};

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

/// readRequest fails on a request line whose path url.ParseRequestURI
/// refuses, and conn.serve answers `400 Bad Request` itself and closes the
/// connection: no middleware ran, so no security headers, no request id and
/// no access log. The query is not checked there (handlers parse it).
///
/// Go writes that answer raw, with no Content-Length and no Date; hyper
/// frames every response, so those two headers remain.
pub fn refuse(request: &Request) -> Option<Response<Body>> {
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
