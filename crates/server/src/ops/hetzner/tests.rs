//! The client against a fake on 127.0.0.1. Go cannot be pointed at a fake
//! (hcloud-go's endpoint is a constant), so the expected requests, results
//! and error texts below were recorded from hcloud-go v2.53.0 itself, run
//! against the same answers with `hcloud.WithEndpoint`; the redirect, the
//! early end of a body and the refused proxy tunnel come from
//! tools/hetzner-vectors.go.

use super::*;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;

/// Answers each connection with the next canned response (the last one
/// again once they run out) and records every request head.
pub(crate) struct Fake {
    pub(crate) port: u16,
    requests: Arc<Mutex<Vec<String>>>,
}

impl Fake {
    pub(crate) fn start(responses: Vec<Vec<u8>>) -> Fake {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = requests.clone();
        std::thread::spawn(move || {
            for (n, conn) in listener.incoming().enumerate() {
                let Ok(mut conn) = conn else { return };
                let mut head = Vec::new();
                let mut byte = [0u8; 1];
                while !head.ends_with(b"\r\n\r\n") {
                    match conn.read(&mut byte) {
                        Ok(1) => head.push(byte[0]),
                        _ => break,
                    }
                }
                seen.lock()
                    .expect("lock")
                    .push(String::from_utf8_lossy(&head).trim_end().to_string());
                let response = &responses[n.min(responses.len() - 1)];
                let _ = conn.write_all(response);
            }
        });
        Fake { port, requests }
    }

    pub(crate) fn client(&self) -> Client {
        client_at(self.port)
    }

    pub(crate) fn requests(&self) -> Vec<String> {
        self.requests.lock().expect("lock").clone()
    }
}

/// A client of the API on a local port.
pub(crate) fn client_at(port: u16) -> Client {
    Client {
        token: "tok-123".into(),
        endpoint: format!("http://127.0.0.1:{port}/v1"),
        backoff: |_| Duration::from_millis(2),
        cancel: crate::shutdown::Cancel::never(),
    }
}

pub(crate) fn response(status: u16, headers: &[(&str, &str)], body: &str) -> Vec<u8> {
    let mut out = format!(
        "HTTP/1.1 {status} Status\r\nContent-Length: {}\r\n",
        body.len()
    );
    for (k, v) in headers {
        out.push_str(&format!("{k}: {v}\r\n"));
    }
    out.push_str("\r\n");
    out.push_str(body);
    out.into_bytes()
}

pub(crate) fn json(status: u16, body: &str) -> Vec<u8> {
    response(status, &[("Content-Type", "application/json")], body)
}

fn soon() -> Instant {
    Instant::now() + Duration::from_secs(20)
}

async fn cores(responses: Vec<Vec<u8>>) -> Result<Option<i64>, String> {
    Fake::start(responses)
        .client()
        .server_cores(42, soon())
        .await
}

async fn metrics(body: &str) -> Result<TimeSeries, String> {
    Fake::start(vec![json(200, body)])
        .client()
        .server_metrics(42, 1_797_933_972, 1_797_934_272, soon())
        .await
}

pub(crate) const SERVER_OK: &str =
    r#"{"server":{"id":42,"name":"lk","server_type":{"id":1,"name":"cpx31","cores":4}}}"#;

#[tokio::test]
async fn the_requests_are_the_ones_hcloud_go_sends() {
    let fake = Fake::start(vec![
        json(200, SERVER_OK),
        json(200, r#"{"metrics":{"time_series":{}}}"#),
    ]);
    let client = fake.client();
    assert_eq!(client.server_cores(42, soon()).await, Ok(Some(4)));
    // 2026-12-22T10:06:12Z .. 10:11:12Z.
    client
        .server_metrics(42, 1_797_933_972, 1_797_934_272, soon())
        .await
        .expect("metrics");
    let host = format!("127.0.0.1:{}", fake.port);
    let headers = format!(
        "Host: {host}\r\nUser-Agent: hcloud-go/2.53.0\r\nAccept: application/json\r\nAuthorization: Bearer tok-123\r\nAccept-Encoding: gzip"
    );
    assert_eq!(
        fake.requests(),
        [
            format!("GET /v1/servers/42 HTTP/1.1\r\n{headers}"),
            format!(
                "GET /v1/servers/42/metrics?end=2026-12-22T10%3A11%3A12Z&start=2026-12-22T10%3A06%3A12Z&type=cpu&type=network HTTP/1.1\r\n{headers}"
            ),
        ]
    );
}

#[test]
fn the_endpoint_is_hcloud_gos() {
    let client = Client::new("t");
    assert_eq!(client.endpoint, "https://api.hetzner.cloud/v1");
}

#[tokio::test]
async fn server_lookups_decode_like_hcloud_go() {
    let ok = |body: &str| vec![json(200, body)];
    assert_eq!(cores(ok(SERVER_OK)).await, Ok(Some(4)));
    assert_eq!(
        cores(vec![response(
            200,
            &[("Content-Type", "application/json; charset=utf-8")],
            SERVER_OK
        )])
        .await,
        Ok(Some(4))
    );
    // The body is decoded whatever the content type says.
    assert_eq!(
        cores(vec![response(
            200,
            &[("Content-Type", "text/plain")],
            SERVER_OK
        )])
        .await,
        Ok(Some(4))
    );
    for body in [
        r#"{"server":{"id":42,"server_type":{"name":"x"}}}"#,
        r#"{"server":{"id":42,"server_type":{"cores":0}}}"#,
        r#"{"server":null}"#,
        "{}",
        // An error object in a 200 answer is not an error.
        r#"{"error":{"code":"not_found","message":"gone"}}"#,
    ] {
        assert_eq!(cores(ok(body)).await, Ok(Some(0)), "{body}");
    }
    assert_eq!(cores(vec![json(399, "{}")]).await, Ok(Some(0)));
    for (body, want) in [
        (
            r#"{"server":{"server_type":{"cores":"4"}}}"#,
            "json: cannot unmarshal string into Go struct field ServerGetResponse.server.server_type.cores of type int",
        ),
        (
            r#"{"server":{"server_type":{"cores":4.5}}}"#,
            "json: cannot unmarshal number 4.5 into Go struct field ServerGetResponse.server.server_type.cores of type int",
        ),
        (
            "[]",
            "hcloud: error reading response meta data: json: cannot unmarshal array into Go value of type schema.MetaResponse",
        ),
        (
            r#"{"meta":"x","server":{}}"#,
            "hcloud: error reading response meta data: json: cannot unmarshal string into Go struct field MetaResponse.meta of type schema.Meta",
        ),
        (
            r#"{"server":"#,
            "hcloud: error reading response meta data: unexpected end of JSON input",
        ),
    ] {
        assert_eq!(cores(ok(body)).await, Err(want.to_string()), "{body}");
    }
    assert_eq!(
        cores(vec![response(200, &[], "")]).await,
        Err("unexpected end of JSON input".into())
    );
    assert_eq!(
        cores(vec![response(
            200,
            &[("Content-Type", "text/html")],
            "<html>"
        )])
        .await,
        Err("invalid character '<' looking for beginning of value".into())
    );
    assert_eq!(
        cores(vec![response(
            200,
            &[("Content-Type", "text/plain")],
            "{} x"
        )])
        .await,
        Err("invalid character 'x' after top-level value".into())
    );
}

#[tokio::test]
async fn error_answers_read_like_hcloud_go() {
    let err = |code: &str, message: &str| {
        format!(r#"{{"error":{{"code":"{code}","message":"{message}","details":null}}}}"#)
    };
    // not_found on the lookup is "no such server".
    assert_eq!(
        cores(vec![json(404, &err("not_found", "gone"))]).await,
        Ok(None)
    );
    for (answer, want) in [
        (
            response(404, &[("Content-Type", "text/plain")], "nope"),
            "hcloud: server responded with status code 404",
        ),
        (
            json(401, &err("unauthorized", "unable to authenticate")),
            "unable to authenticate (unauthorized)",
        ),
        (
            response(
                401,
                &[
                    ("Content-Type", "application/json"),
                    ("X-Correlation-Id", "abc123"),
                ],
                &err("unauthorized", "unable to authenticate"),
            ),
            "unable to authenticate (unauthorized, abc123)",
        ),
        (
            json(403, r#"{"error":{"message":"only message"}}"#),
            "only message ()",
        ),
        (
            json(403, r#"{"error":{"code":"forbidden"}}"#),
            " (forbidden)",
        ),
        (
            json(500, r#"{"error":{}}"#),
            "hcloud: server responded with status code 500",
        ),
        (
            response(500, &[("Content-Type", "text/html")], "<html>"),
            "hcloud: server responded with status code 500",
        ),
        (
            json(500, r#"{"error":"#),
            "hcloud: server responded with status code 500",
        ),
        // A mistyped error object is not an API error.
        (
            json(500, r#"{"error":{"code":5,"message":"x"}}"#),
            "hcloud: server responded with status code 500",
        ),
        (
            json(503, &err("service_error", "down")),
            "down (service_error)",
        ),
    ] {
        assert_eq!(cores(vec![answer]).await, Err(want.to_string()));
    }
    // On the metrics call not_found is an error like any other.
    let fake = Fake::start(vec![json(404, &err("not_found", "gone"))]);
    assert_eq!(
        fake.client().server_metrics(42, 0, 300, soon()).await,
        Err("gone (not_found)".into())
    );
}

#[tokio::test]
async fn metrics_decode_like_hcloud_go() {
    let series = metrics(
        r#"{"metrics":{"start":"2026-12-22T10:06:12Z","end":"2026-12-22T10:11:12Z","step":60,
            "time_series":{"cpu":{"values":[[1797933972,"100"],[1797934032,"350"]]},
            "network.0.bandwidth.in":{"values":[[1797933972,"1000.5"]]},
            "network.0.bandwidth.out":{"values":[]}}}}"#,
    )
    .await
    .expect("series");
    assert_eq!(series.last("cpu"), Some("350"));
    assert_eq!(series.last("network.0.bandwidth.in"), Some("1000.5"));
    assert_eq!(series.last("network.0.bandwidth.out"), None);
    assert_eq!(reduce(&series, 4), (87.5, 1000.5, 0.0));
    // Without a vCPU count the CPU value is not used.
    assert_eq!(reduce(&series, 0), (0.0, 1000.5, 0.0));

    for body in [r#"{"metrics":{"time_series":{}}}"#, "{}"] {
        assert_eq!(metrics(body).await, Ok(TimeSeries::default()), "{body}");
    }
    let nulls = metrics(r#"{"metrics":{"time_series":{"cpu":{"values":null}}}}"#)
        .await
        .expect("series");
    assert_eq!(nulls, TimeSeries(vec![("cpu".into(), vec![])]));

    let values = |v: &str| format!(r#"{{"metrics":{{"time_series":{{"cpu":{{"values":{v}}}}}}}}}"#);
    for (body, want) in [
        (
            values("[5]"),
            "convert response body: failed to convert value to tuple: 5",
        ),
        (
            values("[[1,2,3]]"),
            "convert response body: invalid tuple size: 3: [1 2 3]",
        ),
        (
            values(r#"[["1","2"]]"#),
            "convert response body: convert to float64: 1",
        ),
        (
            values("[[1,2.5]]"),
            "convert response body: not a string: 2.5",
        ),
        (
            values("[[1,null]]"),
            "convert response body: not a string: <nil>",
        ),
        (
            r#"{"metrics":{"start":"nope"}}"#.to_string(),
            "parsing time \"nope\" as \"2006-01-02T15:04:05Z07:00\": cannot parse \"nope\" as \"2006\"",
        ),
        (
            r#"{"metrics":{"step":"60"}}"#.to_string(),
            "json: cannot unmarshal string into Go struct field ServerGetMetricsResponse.metrics.step of type float64",
        ),
    ] {
        assert_eq!(metrics(&body).await, Err(want.to_string()), "{body}");
    }
    // Values are kept as text; the reader decides what is a number.
    let odd = metrics(&values(r#"[[1,"abc"]]"#)).await.expect("series");
    assert_eq!(reduce(&odd, 2), (0.0, 0.0, 0.0));
}

#[test]
fn values_parse_like_strconv() {
    for (text, want) in [
        ("350", Some(350.0)),
        ("1000.5", Some(1000.5)),
        ("1e3", Some(1000.0)),
        ("+5", Some(5.0)),
        ("-0.5", Some(-0.5)),
        (".5", Some(0.5)),
        ("abc", None),
        (" 5", None),
        ("", None),
        ("1e999", None),
        ("0x10", None),
    ] {
        assert_eq!(parse_float(text), want, "{text:?}");
    }
    assert_eq!(parse_float("+Inf"), Some(f64::INFINITY));
    assert!(parse_float("NaN").is_some_and(f64::is_nan));
}

#[test]
fn deep_go_values_need_no_stack() {
    use crate::gojson::tests::{SHAPES, nested, on_small_stack};
    for shape in SHAPES {
        let deep = nested(shape, gojson::MAX_DEPTH);
        let text = on_small_stack(move || go_v(&gojson::parse_document(deep.as_bytes()).unwrap()));
        assert!(text.len() > gojson::MAX_DEPTH, "{shape}");
    }
}

#[test]
fn go_values_print_like_fmt() {
    let v = |text: &str| go_v(&gojson::parse_document(text.as_bytes()).expect("json"));
    assert_eq!(v("5"), "5");
    assert_eq!(v("2.5"), "2.5");
    assert_eq!(v("1797933972"), "1.797933972e+09");
    assert_eq!(v("1000000"), "1e+06");
    assert_eq!(v("999999"), "999999");
    assert_eq!(v("0.0001"), "0.0001");
    assert_eq!(v("0.00001"), "1e-05");
    assert_eq!(v("null"), "<nil>");
    assert_eq!(v("true"), "true");
    assert_eq!(v(r#"[1,"a",[2,null]]"#), "[1 a [2 <nil>]]");
    assert_eq!(v(r#"{"b":1,"a":"x"}"#), "map[a:x b:1]");
}

#[tokio::test]
async fn retries_follow_the_retry_policy() {
    let limited = || {
        json(
            429,
            r#"{"error":{"code":"rate_limit_exceeded","message":"limit"}}"#,
        )
    };
    let coded = |code: &str| {
        json(
            500,
            &format!(r#"{{"error":{{"code":"{code}","message":"m"}}}}"#),
        )
    };
    let plain = |status: u16| response(status, &[("Content-Type", "text/plain")], "x");

    let fake = Fake::start(vec![limited(), limited(), json(200, SERVER_OK)]);
    assert_eq!(fake.client().server_cores(42, soon()).await, Ok(Some(4)));
    assert_eq!(fake.requests().len(), 3);

    for first in [
        plain(502),
        plain(504),
        coded("conflict"),
        coded("timeout"),
        coded("bad_gateway"),
    ] {
        let fake = Fake::start(vec![first, json(200, SERVER_OK)]);
        assert_eq!(fake.client().server_cores(42, soon()).await, Ok(Some(4)));
        assert_eq!(fake.requests().len(), 2);
    }

    for (answer, want) in [
        (plain(500), "hcloud: server responded with status code 500"),
        (plain(503), "hcloud: server responded with status code 503"),
        (coded("service_error"), "m (service_error)"),
    ] {
        let fake = Fake::start(vec![answer, json(200, SERVER_OK)]);
        assert_eq!(
            fake.client().server_cores(42, soon()).await,
            Err(want.to_string())
        );
        assert_eq!(fake.requests().len(), 1);
    }

    // Five retries, then the last error.
    let fake = Fake::start(vec![limited()]);
    assert_eq!(
        fake.client().server_cores(42, soon()).await,
        Err("limit (rate_limit_exceeded)".into())
    );
    assert_eq!(fake.requests().len(), 6);
}

#[tokio::test]
async fn nothing_is_retried_past_the_deadline() {
    let fake = Fake::start(vec![response(502, &[], "x")]);
    let mut client = fake.client();
    client.backoff = |_| Duration::from_secs(30);
    let started = Instant::now();
    let got = client
        .server_cores(42, started + Duration::from_millis(300))
        .await;
    assert_eq!(
        got,
        Err("hcloud: server responded with status code 502".into())
    );
    assert_eq!(fake.requests().len(), 1);
    let took = started.elapsed();
    assert!(
        took >= Duration::from_millis(250) && took < Duration::from_secs(10),
        "{took:?}"
    );
}

#[test]
fn the_backoff_is_hcloud_gos() {
    // The first wait is exactly the base; later ones spread over
    // [1 s, 2ⁿ s], capped at a minute.
    assert_eq!(backoff(0, 0.0), Duration::from_secs(1));
    assert_eq!(backoff(0, 0.99), Duration::from_secs(1));
    assert_eq!(backoff(1, 0.0), Duration::from_secs(1));
    assert_eq!(backoff(1, 0.5), Duration::from_millis(1500));
    assert_eq!(backoff(2, 1.0), Duration::from_secs(4));
    assert_eq!(backoff(4, 1.0), Duration::from_secs(16));
    assert_eq!(backoff(9, 1.0), Duration::from_secs(60));
    for retries in 0..5 {
        let wait = default_backoff(retries);
        assert!(wait >= Duration::from_secs(1) && wait <= Duration::from_secs(1 << retries));
    }
}

#[tokio::test]
async fn a_token_that_cannot_be_a_header_is_refused_before_any_request() {
    let fake = Fake::start(vec![json(200, SERVER_OK)]);
    let mut client = fake.client();
    client.token = "bad\ntoken".into();
    assert_eq!(
        client.server_cores(42, soon()).await,
        Err("authorization token contains invalid characters".into())
    );
    assert!(fake.requests().is_empty());
}

/// hcloud's client over a transport whose HTTPS proxy is `proxy`, as
/// HTTPS_PROXY gives DefaultTransport.
fn through_proxy(proxy: u16) -> gohttp::Client {
    let env = gohttp::proxy::Env {
        http_proxy: String::new(),
        https_proxy: format!("http://127.0.0.1:{proxy}"),
        no_proxy: String::new(),
        cgi: false,
    };
    gohttp::Client {
        transport: Arc::new(gohttp::Transport::new(
            gohttp::default_dial(Duration::from_secs(30), Duration::from_secs(30)),
            gohttp::ProxySource::Fixed(Arc::new(gohttp::proxy::Config::new(&env))),
            gohttp::roots::system(),
            true,
        )),
        timeout: None,
        check_redirect: None,
        wrapped_transport: false,
    }
}

/// tools/hetzner-vectors.go "proxy refuses the tunnel".
#[tokio::test]
async fn the_proxy_tunnel_names_the_hetzner_api() {
    // A proxy that refuses the tunnel: nothing ever leaves this machine.
    let proxy = Fake::start(vec![b"HTTP/1.1 403 Forbidden\r\n\r\n".to_vec()]);
    let client = Client::new("tok-123");
    let got = client
        .get_over(&through_proxy(proxy.port), "/servers/42".into(), soon())
        .await;
    assert_eq!(
        got.err().map(|f| f.text()),
        Some("Get \"https://api.hetzner.cloud/v1/servers/42\": Forbidden".into())
    );
    assert_eq!(
        proxy.requests(),
        [
            "CONNECT api.hetzner.cloud:443 HTTP/1.1\r\nHost: api.hetzner.cloud:443\r\nUser-Agent: Go-http-client/1.1"
        ]
    );
}

fn head(path: &str, port: u16, referer: Option<&str>) -> String {
    let referer = referer.map_or(String::new(), |r| {
        format!("Referer: http://127.0.0.1:{port}{r}\r\n")
    });
    format!(
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nUser-Agent: hcloud-go/2.53.0\r\nAccept: application/json\r\nAuthorization: Bearer tok-123\r\n{referer}Accept-Encoding: gzip"
    )
}

/// tools/hetzner-vectors.go "a redirect is followed" and "too many
/// redirects": http.Client's rules, with the Referer it adds and the
/// Location as written in the error.
#[tokio::test]
async fn redirects_are_followed_as_net_http_follows_them() {
    let fake = Fake::start(vec![
        response(302, &[("Location", "/v1/servers/43")], ""),
        json(200, SERVER_OK),
    ]);
    assert_eq!(fake.client().server_cores(42, soon()).await, Ok(Some(4)));
    let p = fake.port;
    assert_eq!(
        fake.requests(),
        [
            head("/v1/servers/42", p, None),
            head("/v1/servers/43", p, Some("/v1/servers/42")),
        ]
    );
    let fake = Fake::start(vec![response(301, &[("Location", "/v1/again")], "")]);
    assert_eq!(
        fake.client().server_cores(42, soon()).await,
        Err("Get \"/v1/again\": stopped after 10 redirects".into())
    );
    let p = fake.port;
    let mut want = vec![
        head("/v1/servers/42", p, None),
        head("/v1/again", p, Some("/v1/servers/42")),
    ];
    want.extend((0..8).map(|_| head("/v1/again", p, Some("/v1/again"))));
    assert_eq!(fake.requests(), want);
}

/// tools/hetzner-vectors.go "the body ends early" and "an error body
/// ends early": populateBody's read error, bare, before any status rule.
#[tokio::test]
async fn a_body_that_ends_early_is_the_bare_read_error() {
    for status in ["200 OK", "503 Service Unavailable"] {
        let fake = Fake::start(vec![format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: 100\r\n\r\n{{\"server\""
        )
        .into_bytes()]);
        assert_eq!(
            fake.client().server_cores(42, soon()).await,
            Err("unexpected EOF".into()),
            "{status}"
        );
        assert_eq!(fake.requests().len(), 1);
    }
}

#[test]
fn server_ids_parse_like_strconv() {
    assert_eq!(server_id("42"), Ok(42));
    assert_eq!(server_id("+5"), Ok(5));
    assert_eq!(server_id("-5"), Ok(-5));
    for (raw, want) in [
        ("abc", "strconv.ParseInt: parsing \"abc\": invalid syntax"),
        (
            "99999999999999999999",
            "strconv.ParseInt: parsing \"99999999999999999999\": value out of range",
        ),
        (" 5", "strconv.ParseInt: parsing \" 5\": invalid syntax"),
        ("0x10", "strconv.ParseInt: parsing \"0x10\": invalid syntax"),
        ("1_0", "strconv.ParseInt: parsing \"1_0\": invalid syntax"),
    ] {
        assert_eq!(server_id(raw), Err(want.to_string()));
    }
}

pub(crate) const METRICS_OK: &str = r#"{"metrics":{"time_series":{"cpu":{"values":[[1,"350"]]},
    "network.0.bandwidth.in":{"values":[[1,"1000.5"]]},
    "network.0.bandwidth.out":{"values":[[1,"7"]]}}}}"#;

#[tokio::test]
async fn the_collector_caches_the_vcpu_count() {
    let fake = Fake::start(vec![
        json(200, SERVER_OK),
        json(200, METRICS_OK),
        json(200, METRICS_OK),
    ]);
    let client = fake.client();
    let mut cache = HashMap::new();
    let now = 1_797_934_272;
    for _ in 0..2 {
        let got = collector_fetch(&client, &mut cache, "42", now, 300, soon()).await;
        assert_eq!(got, Ok((87.5, 1000.5, 7.0)));
    }
    assert_eq!(cache.get(&42), Some(&4));
    let requests = fake.requests();
    // One lookup, two metric reads.
    assert_eq!(requests.len(), 3);
    assert!(requests[0].starts_with("GET /v1/servers/42 HTTP/1.1"));
    assert!(requests[1].starts_with(
        "GET /v1/servers/42/metrics?end=2026-12-22T10%3A11%3A12Z&start=2026-12-22T10%3A06%3A12Z&type=cpu&type=network "
    ));
    assert!(requests[2].starts_with("GET /v1/servers/42/metrics?"));

    // A bad id never reaches the API.
    let got = collector_fetch(&client, &mut cache, "abc", now, 300, soon()).await;
    assert_eq!(
        got,
        Err("strconv.ParseInt: parsing \"abc\": invalid syntax".into())
    );
    assert_eq!(fake.requests().len(), 3);
}

#[tokio::test]
async fn the_collector_counts_one_vcpu_when_the_type_has_none() {
    let fake = Fake::start(vec![json(200, "{}"), json(200, METRICS_OK)]);
    let mut cache = HashMap::new();
    let got = collector_fetch(&fake.client(), &mut cache, "9", 600, 300, soon()).await;
    assert_eq!(got, Ok((350.0, 1000.5, 7.0)));
    assert_eq!(cache.get(&9), Some(&1));
}

#[tokio::test]
async fn the_collector_asks_again_for_a_server_hetzner_does_not_know() {
    let gone = || json(404, r#"{"error":{"code":"not_found","message":"gone"}}"#);
    let fake = Fake::start(vec![gone(), json(200, METRICS_OK), gone(), gone()]);
    let client = fake.client();
    let mut cache = HashMap::new();
    // No vCPU count: the series are still read, the CPU value is dropped.
    let got = collector_fetch(&client, &mut cache, "7", 600, 300, soon()).await;
    assert_eq!(got, Ok((0.0, 1000.5, 7.0)));
    assert!(cache.is_empty());
    let got = collector_fetch(&client, &mut cache, "7", 600, 300, soon()).await;
    assert_eq!(got, Err("gone (not_found)".into()));
    assert_eq!(fake.requests().len(), 4);
}

#[tokio::test]
async fn the_admin_route_keeps_its_own_cache() {
    let gone = || json(404, r#"{"error":{"code":"not_found","message":"gone"}}"#);
    let fake = Fake::start(vec![gone(), json(200, METRICS_OK), json(200, METRICS_OK)]);
    let client = fake.client();
    // An id no other test uses: the cache is the process's.
    let id = "880042";
    for _ in 0..2 {
        // A server Hetzner does not know counts (and is cached as) 1 vCPU.
        let got = realtime_fetch(&client, id, 1_797_934_272, soon()).await;
        assert_eq!(got, Ok((350.0, 1000.5, 7.0)));
    }
    let requests = fake.requests();
    assert_eq!(requests.len(), 3);
    assert!(requests[0].starts_with("GET /v1/servers/880042 HTTP/1.1"));
    assert!(requests[1].starts_with(
        "GET /v1/servers/880042/metrics?end=2026-12-22T10%3A11%3A12Z&start=2026-12-22T10%3A06%3A12Z&type=cpu&type=network "
    ));

    // A failed lookup is not cached.
    let fake = Fake::start(vec![
        json(401, r#"{"error":{"code":"unauthorized","message":"no"}}"#),
        json(200, SERVER_OK),
        json(200, METRICS_OK),
    ]);
    let client = fake.client();
    assert_eq!(
        realtime_fetch(&client, "880043", 600, soon()).await,
        Err("no (unauthorized)".into())
    );
    assert_eq!(
        realtime_fetch(&client, "880043", 600, soon()).await,
        Ok((87.5, 1000.5, 7.0))
    );
}

/// Header.write trims every value (textproto.TrimString), so blanks around
/// the token do not reach the wire; a token with a control character is
/// still refused before any request.
#[tokio::test]
async fn the_token_goes_out_trimmed_as_go_writes_headers() {
    for (token, sent) in [
        ("tok-123 ", "Bearer tok-123"),
        ("tok-123\t ", "Bearer tok-123"),
        ("tok 123", "Bearer tok 123"),
        (" tok-123", "Bearer  tok-123"),
        ("  ", "Bearer"),
    ] {
        let fake = Fake::start(vec![json(200, SERVER_OK)]);
        let client = Client {
            token: token.into(),
            ..fake.client()
        };
        assert_eq!(
            client.server_cores(42, soon()).await,
            Ok(Some(4)),
            "{token:?}"
        );
        let head = fake.requests().remove(0);
        let line = head
            .split("\r\n")
            .find(|l| l.starts_with("Authorization:"))
            .expect("authorization")
            .to_string();
        assert_eq!(line, format!("Authorization: {sent}"), "{token:?}");
    }
    let fake = Fake::start(vec![json(200, SERVER_OK)]);
    let client = Client {
        token: "tok\n".into(),
        ..fake.client()
    };
    assert_eq!(
        client.server_cores(42, soon()).await,
        Err("authorization token contains invalid characters".into())
    );
    assert!(fake.requests().is_empty());
}

/// A server that takes connections and never answers.
pub(crate) fn silent() -> (u16, std::sync::mpsc::Receiver<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let (seen, accepted) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut held = Vec::new();
        for conn in listener.incoming() {
            let Ok(conn) = conn else { return };
            held.push(conn);
            let _ = seen.send(());
        }
    });
    (port, accepted)
}

fn cancellable(port: u16, stopped: tokio::sync::watch::Receiver<bool>) -> Client {
    client_at(port).with_cancel(crate::shutdown::Cancel::new(stopped))
}

/// A server that takes one connection, never answers, and reports when
/// the client closes it.
fn hung_up() -> (u16, std::sync::mpsc::Receiver<Instant>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let (closed, at) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let Ok((mut conn, _)) = listener.accept() else {
            return;
        };
        let mut buf = [0u8; 1024];
        while matches!(conn.read(&mut buf), Ok(n) if n > 0) {}
        let _ = closed.send(Instant::now());
    });
    (port, at)
}

/// A cancelled call (the collector's stop, or its caller dropping it)
/// releases its socket at once, as cancelling Go's request context does.
#[tokio::test]
async fn a_cancelled_call_releases_its_socket_at_once() {
    let (port, closed) = hung_up();
    let (stop, stopped) = tokio::sync::watch::channel(false);
    let client = cancellable(port, stopped);
    let call = tokio::spawn(async move { client.server_cores(42, soon()).await });
    tokio::time::sleep(Duration::from_millis(300)).await;
    let stop_at = Instant::now();
    stop.send_replace(true);
    let _ = call.await;
    let at = tokio::task::spawn_blocking(move || closed.recv_timeout(Duration::from_secs(10)))
        .await
        .expect("join")
        .expect("the socket stayed open");
    assert!(
        at.saturating_duration_since(stop_at) < Duration::from_secs(2),
        "{:?}",
        at.saturating_duration_since(stop_at)
    );
    // The same when the caller stops waiting: the future is dropped.
    let (port, closed) = hung_up();
    let client = client_at(port);
    assert!(
        tokio::time::timeout(Duration::from_millis(300), client.server_cores(42, soon()))
            .await
            .is_err()
    );
    let dropped_at = Instant::now();
    let at = tokio::task::spawn_blocking(move || closed.recv_timeout(Duration::from_secs(10)))
        .await
        .expect("join")
        .expect("the socket stayed open");
    assert!(
        at.saturating_duration_since(dropped_at) < Duration::from_secs(2),
        "{:?}",
        at.saturating_duration_since(dropped_at)
    );
}

/// metricsCollector.Stop cancels the lifecycle context under a request in
/// flight: the call fails at once with net/http's error for it.
#[tokio::test]
async fn a_request_in_flight_ends_when_its_context_is_cancelled() {
    let (port, accepted) = silent();
    let (stop, stopped) = tokio::sync::watch::channel(false);
    let client = cancellable(port, stopped);
    let call = tokio::spawn(async move { client.server_cores(42, soon()).await });
    // The request is on its way before the stop.
    tokio::task::spawn_blocking(move || accepted.recv_timeout(Duration::from_secs(10)))
        .await
        .expect("join")
        .expect("the request never reached the server");
    tokio::time::sleep(Duration::from_millis(100)).await;
    let stop_at = Instant::now();
    stop.send_replace(true);
    let got = call.await.expect("join");
    assert!(
        stop_at.elapsed() < Duration::from_secs(2),
        "{:?}",
        stop_at.elapsed()
    );
    let canceled = |port| {
        Err(format!(
            "Get \"http://127.0.0.1:{port}/v1/servers/42\": context canceled"
        ))
    };
    assert_eq!(got, canceled(port));
    // Cancelled before it starts: no request at all.
    let (port, accepted) = silent();
    let (stop, stopped) = tokio::sync::watch::channel(false);
    stop.send_replace(true);
    let client = cancellable(port, stopped);
    assert_eq!(client.server_cores(42, soon()).await, canceled(port));
    assert!(accepted.try_recv().is_err());
}
