# w9-outbound: outbound HTTP clients (link preview, Resend e-mail, diagnostics e-mail)

Branch `server/w9-outbound`, from 7da25cb7. Go reference: go1.27.5 (`net/http`, `crypto/tls`,
`crypto/x509`, `encoding/json`, `golang.org/x/net/http/httpproxy`, `golang.org/x/net/idna` as
vendored), resend-go v3.

## What changed

### `src/gohttp/` (new): a port of the parts of `net/http`'s client the server uses

- `mod.rs`: `Client.do` (redirect loop: 301/302/303 become GET, 307/308 are the answer for a
  body that cannot be replayed, `Referer`, `Authorization` kept on the same host and dropped on
  another, "stopped after 10 redirects", `CheckRedirect`), Basic credentials from the URL,
  `Client.Timeout` with both of `setRequestCancel`'s rules (see "Diagnostics timeout"), the
  `Get "url": cause` / `Post "url": cause` error wrapping with the password stripped.
- `transport.rs`: HTTP/1.1 over TCP or TLS with Go's request bytes (header order, `Host`,
  `User-Agent: Go-http-client/1.1` unless set, `Accept-Encoding: gzip` and transparent decoding
  with `Content-Encoding`/`Content-Length` removed, chunked request bodies in one chunk through
  a 4 KiB buffer as `bufio.Writer` writes them), keep-alive with an idle pool, the drain of an
  unread body tail (256 KiB, 50 ms) so that the connection is kept, the retry of a GET on a dead
  kept connection, `DisableKeepAlives`, the proxy paths (absolute-form requests through an HTTP
  proxy with `Proxy-Authorization`, `CONNECT` with `Host`, `User-Agent` and
  `Proxy-Authorization`, `https://` proxies with a TLS hello without ALPN, `socks5://`), and
  Go's error texts (`EOF`, `net/http: HTTP/1.x transport connection broken: malformed HTTP
  response "..."`, `proxyconnect tcp: ...`, `Forbidden` for a refused CONNECT, `tls: failed to
  verify certificate: x509: certificate signed by unknown authority`, ...).
- `proxy.rs`: `httpproxy.FromEnvironment` (upper and lower case names, `REQUEST_METHOD`, the
  loopback bypass, `NO_PROXY` with `*`, domains, ports, IPs and CIDR blocks).
- `idna.rs`: the two IDNA forms `net/http` uses (the `Host` header and the dialled name).
- `roots.rs`: `x509.SystemCertPool` (see "Root store").
- gzip: `flate2`, already a direct dependency. `idna` 1.1.0 and `socket2` 0.6.7 were already in
  `Cargo.lock` (through `url` and `tokio`) and are now named in `Cargo.toml`; the lock file gained
  two dependency-edge lines and no package.

### Link preview (`src/msgextras/fetch.rs`, `preview.rs`, `handlers.rs`)

- The fetch goes through `gohttp` with Go's settings: `Accept-Encoding: gzip` and decoding,
  punycode host names, `DisableKeepAlives`, TLS 1.2 minimum, 8 s client timeout, 512 KiB body
  limit, redirect check.
- `PREVIEW_STOPPING` is reachable as in Go. In Go, `main` calls `svcs.LinkPreview.Stop()` first
  when the process gets `os.Interrupt` or `SIGTERM` (`server/main.go:471-482`), while HTTP is
  still served (`srv.Shutdown` comes at `main.go:525`); a waiting request then gets
  `context.Canceled` and the handler answers 503 `preview service stopping` /
  `PREVIEW_STOPPING` (`server/handlers/link_preview.go:44-47`). Rust: `src/shutdown.rs` waits
  for the same signals (SIGINT and SIGTERM; on Windows Ctrl-C, Ctrl-Break, close, logoff and
  shutdown, which Go's `os/signal` maps to those two), and the graceful-shutdown future in
  `main.rs` calls `previews.stop()` before axum stops accepting. `LinkPreviews::stop` cancels
  every flight and makes later requests answer the same 503.
- A panic in the worker answers what Go answers: 500 `PREVIEW_INTERNAL` (kind `internal`,
  cause `preview worker panic`) and the log record `service.link_preview` / `preview worker
  panic` with `event_code=PREVIEW_PANIC` and `panic=<text>` (`link_preview_service.go:244-256`;
  Rust `preview.rs` `guarded`).
- The handler's 5xx diagnostics row carries `<code>: <cause>` as Go's `previewFailure.Error()`.

### Resend client (`src/email/resend.rs`, `godecode.rs`, `mod.rs`)

- The client is `gohttp` with `http.DefaultTransport`'s settings: proxies from the environment,
  keep-alive, 30 s dial, 10 s TLS handshake, 60 s client timeout, redirects by `net/http`'s
  rules. The request is byte for byte resend-go's (chunked body, header order).
- A 2xx answer that does not decode fails with the decoder's own text (`EOF`, `unexpected EOF`,
  `invalid character '<' looking for beginning of value`, `json: cannot unmarshal number into
  Go struct field SendEmailResponse.id of type string`, ...), `godecode.rs`.

### Diagnostics e-mail (`src/diagnostics/mod.rs`)

- The 60 s context is created before the send and handed to the client, and the error is logged
  as the client returns it. A timeout now logs
  `failed to send diagnostics report: Post "<url>": context deadline exceeded (Client.Timeout
  exceeded while awaiting headers)`, which is what the Go binary logs (measured, below).

## How it was verified

- `tools/outbound-vectors.go` (run from `server/`, about 30 s, no network beyond 127.0.0.1)
  asks Go itself and writes `tests/outbound_go_vectors.txt`: 600 proxy decisions, 36 IDNA
  names, 85 decoder results, and 69 scripted scenarios (36 preview, 33 e-mail) in which Go's preview client (the
  service's own client with the dial guard pointed at the fakes) and resend-go talk to scripted
  raw TCP/TLS fakes: plain, gzip (also chunked, upper case, truncated, bad), redirects (chains,
  relative, cross-host, to another scheme, loops, re-validated targets), slow answers and
  timeouts, oversized bodies, keep-alive and its failure cases, HTTP proxy, CONNECT, https
  proxy, SOCKS5, credentials. The Rust unit tests replay every scenario against a Rust copy of
  the fakes (`gohttp/testwire.rs`) and compare the bytes each fake received, per connection,
  and the result or error text: `preview_wire_matches_go`, `email_wire_matches_go`,
  `proxy_decisions_match_go`, `idna_matches_go`, `decode_errors_match_go`,
  `bufio_write_pattern`, plus `worker_frame` and `stop_cancels_flights_and_refuses_new_ones`.
- `contract/parity/outbound.mjs` (new) drives both server binaries against fakes on 127.0.0.1
  (provider, second host, recording HTTP proxy, TLS provider and https proxy with a test root
  given through `SSL_CERT_FILE`, an untrusted TLS host): keep-alive and connection numbering,
  gzip answer, 301/303 redirects, drained tail, silent close, 204 / 2xx without id / 500, every
  diagnostics failure text in `app_logs` (307, 308, 429, 422, 409, empty and non-JSON 200,
  redirect loop, redirect to `ftp:`, garbage, closed without answer, the 60 s timeout), the
  loopback proxy bypass, the HTTP proxy (absolute-form, `Proxy-Authorization`, 407), CONNECT
  (refused, untrusted, tunnel and its reuse), the https proxy and CONNECT through it, and three
  link previews interrupted by Ctrl-Break (`contract/parity/tools/ctrlrun.rs`, shared with
  shutdown.mjs, starts the server in a console of its own and raises the event there; see
  w11-shutdown.md): 3 x 503 `PREVIEW_STOPPING`, exit code
  0, nothing cached. Go and Rust outputs differ in one thing only, the ALPN list (below).
- A link preview cannot be pointed at a 127.0.0.1 fake through the server binary (loopback is a
  blocked target in both), so its wire behaviour is covered by the vector replay; the blocked
  and failing paths stay covered by `messages-extras.mjs`.
- Existing scripts rerun, Go and Rust identical: `email`, `diagnostics`, `messages-extras`,
  `verification-provider` (with `HTTPS_PROXY` at a closed local port), `verification`,
  `campaign`, `lifecycle`, `startup`, `admin-delete`, `users`, `invites`, `maintenance`,
  `export`, `friends`.

## SSRF guards of the preview client, one by one

| Guard | Go (`server/services/link_preview_service.go`) | Rust (`src/msgextras/`) |
| --- | --- | --- |
| Schemes | `http`/`https` only, no userinfo, at most 4096 bytes (`:203`) | same check before the fetch (`preview.rs`); a redirect to another scheme fails in the client with Go's `unsupported protocol scheme` |
| Ports | dialer refuses every port but 80 and 443 (`:87`), on every hop | `fetch.rs` `safe_dial` (`:134`), same text `port N not allowed` |
| Private ranges | `isPrivateIP` (`:675`): loopback, RFC 1918 and ULA, link-local, multicast, unspecified, 100.64/10, 192.0.0/24, the three TEST-NETs, 198.18/15, 240/4, with IPv4-mapped IPv6 unwrapped | `is_private_ip` (`fetch.rs:61`), same list (`private_ranges` test) |
| DNS rebinding | the dialer resolves, refuses if any address is private, and dials `ips[0]` itself (`:92-101`): the checked address is the dialled one | same: resolve once, refuse on any private address, connect to the first address |
| Redirects | at most 3 (`:116`); the target host is resolved and refused when private (`:120-129`); the dial of the hop is guarded again | same order and texts (`fetch.rs` `check_redirect`; unit test `policy_redirect_check` calls it with a private address, an IPv4-mapped private address, an unresolvable name and a fourth hop, and `preview_wire_matches_go` replays Go's redirect scenarios); `too many redirects (max 3)`, `redirect DNS lookup failed: lookup H: no such host`, `private redirect target` |
| Response size | `io.LimitReader(resp.Body, 512 KiB)` after decoding (`:380`, `:438`) | `Limit` over the decoded body, `MAX_BODY` (`preview.rs:29`) |
| Time | 5 s dial, 8 s whole exchange including the body, 10 s flight, 1 s cache read and write | same values |
| Connections | `DisableKeepAlives`, no proxy (`Proxy` is nil), TLS 1.2 minimum, certificate verification on | same; the preview client never reads the proxy variables |

Nothing was loosened. The one guard-related difference is the numeric host forms (below).

## Root store

Go uses `x509.SystemCertPool`. On the production image (Debian bookworm-slim with
`ca-certificates`) that is `/etc/ssl/certs/ca-certificates.crt` plus the files of
`/etc/ssl/certs`, or what `SSL_CERT_FILE` / `SSL_CERT_DIR` name. `gohttp::roots` reads the same
files in the same order, so on the production image both servers trust exactly the same
certificates, including roots an operator adds with `update-ca-certificates` and excluding
roots Debian has removed. The Mozilla set compiled into `webpki-roots` is used only on Windows
and macOS when neither variable is set, because Go asks the platform verifier there and this
crate links none; those are development machines. For the public sites a preview reaches the
two sets rarely differ (Debian's bundle is Mozilla's), but they can: a root recently added or
distrusted upstream, or a private CA installed on the host. With the files read at run time
that difference is gone on Linux.

## What still differs, and why

- **HTTP/2 for Resend.** Go's default transport offers `h2, http/1.1` in the TLS hello and
  speaks HTTP/2 when the provider picks it. Rust offers `http/1.1` only.
  An HTTP/2 client needs the `h2` crate, which is not in `Cargo.lock`; not ported, as the rules
  ask. Visible to the provider (protocol version, frame format) and in `outbound.mjs` as the
  only diff (`"h2"` missing from the offered list, three places). Requests, headers, bodies
  and error handling are otherwise the same.
- **The preview client never uses HTTP/2 in Go either.** Its transport has a custom
  `DialContext` and `TLSClientConfig` with `ForceAttemptHTTP2: false`
  (`link_preview_service.go:104-106`), for which `net/http` sends no ALPN at all; the vectors
  show the hello without ALPN. The open-list wording "its own HTTP/1.1 client" described no
  difference in protocol.
- **TLS fingerprint.** rustls and `crypto/tls` send different ClientHello contents (cipher
  suites, extensions, their order) and may send different alerts on failure (the untrusted
  host saw alert 48 from Rust and 42 from Go). Not reachable without replacing the TLS stack.
- **Timeout text race in Go.** With resend-go's wrapped transport, Go reports a client timeout
  either as `context deadline exceeded (Client.Timeout exceeded while awaiting headers)` or as
  `net/http: request canceled (Client.Timeout ...)`, and for the diagnostics send (context and
  client timer both 60 s, microseconds apart) occasionally without the suffix; which one is a
  race inside `net/http` (40 runs of the same program: 21 / 19). Rust always writes the first
  form, the one the Go binary logged in the parity run. `outbound.mjs` folds the two suffixed
  forms into one.
- **Numeric host forms** such as `http://2130706433/`: Go's pure resolver sends them to DNS
  (the answer is then a DNS failure), while `getaddrinfo` (Rust, and Go when it uses the cgo
  resolver, which the production build with `CGO_ENABLED=1` can do) reads them as an address,
  which the private-range check then judges. Go's own result depends on its resolver choice;
  not testable without external DNS. No guard is bypassed either way.
- **Address order.** The e-mail client now splits and races the families as Go's
  `dialParallel` does (w12), but the order inside a family is the one `getaddrinfo` returns;
  Go's pure resolver sorts by RFC 6724 itself. Equal on hosts with one address per family.
- **Text of rare decode failures.** gzip and flate corruption texts are flate2's, not
  `compress/flate`'s (they reach only the preview's log record, where both are a 502
  `PREVIEW_UPSTREAM`). The YouTube oEmbed JSON error text is still generic.
- **`SSL_CERT_FILE` on Windows and macOS.** Go honours it there only with
  `GODEBUG=x509sslcertoverrideplatform=1` (the server's `go.mod` says go 1.26); Rust always
  does. `outbound.mjs` sets the variable. Linux is unaffected.
- Not in this task and unchanged: an `Immutable` diagnostics send error is not wrapped
  (`w2-misc.md`); axum's drain after the signal has no 5 s cap.

## w12 (`server/w12-net`, from a5995b65): the review of w9

### Resolver and dialer (`src/gohttp/net.rs`, new)

- `lookup_ip` runs the lookup on a helper thread and ends it at the context's deadline or
  cancellation, with Go's `*net.DNSError` texts: `lookup H: no such host`, `lookup H: server
  misbehaving`, `lookup H: i/o timeout` (only for a lookup that ends with the resolver's own
  timeout; one that the request's deadline or cancellation ends reports the context's error,
  see w13), `lookup H: operation was canceled`; on Linux with the
  ` on <first nameserver of /etc/resolv.conf>:53` Go's pure resolver adds (127.0.0.1:53 when
  there is none). Windows: `lookup H: getaddrinfow: <text>`.
- `dial_serial` (Go's `dialSerial` with `partialDeadline`, 2 s sane minimum, first error kept)
  and `dial_parallel` (Happy Eyeballs, 300 ms fallback). Errors read `dial tcp A: connectex:
  <text>` on Windows and `dial tcp A: connect: <text>` on Linux, lower-cased there as Go's
  `syscall.Errno` strings are; `dial tcp A: i/o timeout`; `operation was canceled`.
- The preview's `safe_dial` keeps its order (port, lookup, private check, `ips[0]`) and texts,
  now with the resolver's own error after `DNS lookup failed: `; the lookup is bounded by the
  request context (8 s client timeout, the flight's cancellation), as Go's `DialContext` is.

### TLS (`src/gohttp/transport.rs`)

- Session resumption is off in every client config (`Resumption::disabled()`): Go's client
  has no `ClientSessionCache` unless one is set, so it never resumes. Test
  `tls_sessions_are_not_resumed` (three handshakes against one server; with the line removed
  it sees `Full, Resumed, Resumed` and fails).
- Certificate failures in `crypto/x509`'s order and words: validity first (`x509: certificate
  has expired or is not yet valid: current time <local RFC 3339> is after <UTC>`), then the
  name (`x509: certificate is valid for a, b, not c` and the other `HostnameError` texts), then
  the chain (`certificate signed by unknown authority`); a remote alert as `remote error: tls:
  <Go's alert name>`. Tests `certificate_errors_read_as_go`, `alert_names_are_go_names`.

### Body read errors (`transport.rs`, `email/resend.rs`, `email/godecode.rs`)

- A read that fails gives Go's error: `read tcp L->R: wsarecv: <text>` (Linux `read:
  connection reset by peer`), `unexpected EOF` for a body shorter than its length, `context
  deadline exceeded` / `context canceled` (with `(Client.Timeout or context cancellation while
  reading body)` when the client's own timer ends it).
- The Resend decode follows Go 1.27's `json.Decoder` (JSON v2 underneath): it reads in Go's
  buffer steps (64 bytes, doubled at three quarters full) and feeds an incremental scanner
  (`godecode::Stream`) that resumes where it stopped. A byte the decoder refuses ends the read
  with the syntax error before any later read error; otherwise the read error; at the end of
  the body `EOF` / `unexpected EOF`. Nesting deeper than 10000 is `exceeded max depth`. The
  buffer has no size bound, as in Go (the client timeout bounds it). Vectors, Go against
  Rust: a 2xx whose body stalls (in a string, in a number, chunked, after a syntax error), is
  reset (alone, after a syntax error) or is cut short, and a 500 whose body is reset (resend-go
  answers with the status text). `outbound.mjs` drives the same cases through the server
  binaries and compares the `app_logs` rows.
- A send whose future is dropped (or stopped) cancels its request context, and the blocking
  exchange ends at once (`gohttp::CancelOnDrop`; test `dropped_send_ends_its_request`).

### Link preview flight (`src/msgextras/preview.rs`)

- The worker keeps its semaphore slot and its pending entry until the fetch has really ended:
  a cancelled flight no longer frees its slot while its blocking fetch still runs (test
  `cancelled_flight_holds_its_slot_until_the_fetch_ends`). The semaphore wait ends with the
  flight's context (Canceled, or 504 at the deadline), as `loadPreview`'s select does.
- The worker runs under the first requester's request id (Go's `pkg.WithRequestID` on the
  flight context), so its log records carry it (test `worker_logs_with_the_first_requests_id`).
- A flight cancelled during its cache write returns the preview it has, as Go does; the write
  is skipped and logs nothing once the context has ended.

### LiveKit RoomService client (`src/voice/livekit.rs`)

- The calls go through `gohttp` on the transport the Resend client uses (Go's
  `http.DefaultTransport`: system roots, keep-alive, every proxy form of
  `ProxyFromEnvironment`, `Accept-Encoding: gzip`), with lksdk's `User-Agent:
  livekit-server-sdk-go/2.19.0` (its failover transport sets it), the body with a declared
  `Content-Length` as `http.NewRequest` over a bytes buffer makes it (written as
  `bufio.Writer.ReadFrom` and the connection's `io.Copy` write it, test
  `known_length_write_pattern`; `gohttp` would send it again on a 307/308 through `GetBody`
  for a client that follows redirects), no redirect followed (Twirp's `withoutRedirects`
  sets `CheckRedirect` to `http.ErrUseLastResponse`; `gohttp::use_last_response`), one
  attempt bounded by lksdk's 10 s budget for a self-hosted server, and Twirp's error texts
  (`twirp error internal: failed to do request: Post "<url>": <cause>`, `failed to read
  response body: ...`, a 3xx as `unexpected HTTP status code 307 "Temporary Redirect"
  received, Location="..."`). Dropping the call cancels it. Unit tests
  `room_calls_go_out_as_lksdk_sends_them` (one kept connection for two calls, the headers, a
  Twirp error read from the body) and `room_calls_do_not_follow_redirects` (one request seen).
- The error body is decoded as `errorFromResponse` decodes `twerrJSON`: the first JSON value,
  names matched without regard to case, `DisallowUnknownFields` (an unknown name or a value
  of another type makes it an intermediary error), and a code outside `twirp.IsValidErrorCode`
  is `internal: invalid type returned from server error response: <code>` (test
  `twirp_error_bodies`). Before w12 unknown names were ignored and any code was taken.
- `voice.mjs`, `voice-gaps.mjs` and `voice-recheck-pool.mjs` give identical output for Go and
  Rust after the move (their fake LiveKit never redirects and answers Twirp errors in the
  plain form, so the unit tests carry the redirect and decode cases).
- The metrics scrape (`voice/metrics.rs`) and the Hetzner client moved onto `gohttp` in w13
  (below); the one-shot exchange is gone.

### Still different after w12

- **HTTP/2** (above) and the **listener during teardown / SIGTERM**: excluded from this task.
- **An empty root store** (no system roots and no `SSL_CERT_FILE`): rustls' WebPKI verifier
  cannot be built without a root, so the plain verifier reports `UnknownIssuer` before the
  name check; Go would report a name mismatch first. Not reachable on the production image.
- **A deadline that falls exactly between the semaphore and the context check** of a preview
  flight: Go returns the raw `context.DeadlineExceeded` there (500); Rust answers 504. A
  window of one statement.
- **Stopping the diagnostics and delivery sends at shutdown**: wired in w13 (below).
- **Linux texts** (lower-cased errno strings, the nameserver suffix, `read: connection reset
  by peer`) are written from Go's source and unit-tested through `os_text_for` and
  `dns_error_text`, compiled and tested on Linux since w13 (below).

## w13 (`server/w12-net`, from 8bd70514): the review of w12

Base 8bd70514 merged (77087cef): both sides' `resend.rs` kept (HEAD's `gohttp::CancelOnDrop`,
the base's `canceled_text` and `diagnostics_canceled_text`, both abandonment tests).

### Fixed

- **A lookup or dial that the request's context outlives** (`gohttp/transport.rs`
  `round_trip`): Go's `getConn` returns `context.Cause(treq.ctx)` the moment the context is
  done (`net/http/transport.go:1634-1655`), bare, whatever the dial says later. Rust maps the
  dial's failure to the context's error when the context is done. Check: test
  `a_context_that_ends_first_is_the_answer`, five `ctxend` vectors from
  `tools/outbound-vectors.go ctx` (client timeout, cancel, wrapped context, wrapped context
  just before the client, a body read); fails without the fix with
  `dial tcp: lookup stall.test: i/o timeout (Client.Timeout ...)`.
- **didTimeout** (`gohttp/mod.rs` `do_`): `setRequestCancel` (`net/http/client.go:358-421`).
  A failure while the request waits for its connection is judged at the context's deadline
  (getConn answers then; a client timer due a moment later has not fired); once on a
  connection Go waits for the reader, and the timer has fired by then (outbound `diag timeout`
  keeps `(Client.Timeout exceeded while awaiting headers)`). The body's
  `(Client.Timeout or context cancellation while reading body)` is added only when the
  client's deadline is not after the context's. Check: the vector "lookup outlives the context
  just before the client, wrapped" fails with the clock-only rule; `outbound.mjs`
  `diag timeout` fails if the context-deadline rule is applied to every phase.
- **"no such host" on a non-English Windows** (`gohttp/net.rs` `dns_error_text`): from the
  error code as `winError` does (`net/lookup_windows.go:31-36`: 11001, 9003, 9501), any other
  code `getaddrinfow: <text>`. Check: `dns_error_texts` (Turkish text with 11001, 11004).
- **`os_text`** (`gohttp/net.rs`, and `ops/backup.rs` through it): Go's `zerrors_linux` table
  (`syscall/syscall_unix.go:110-118`), 73 is `RFS specific error`, 133 is `errno 133` on
  amd64 and `memory page has hardware error` on arm64. New `gohttp/errno.rs`; check
  `errno_texts_are_gos_table` against `tests/errno_linux_go_vectors.txt` (282 lines from
  `tools/errno-vectors.go`, which parses Go's own source files).
- **`decoder_read`** (`email/resend.rs`): the buffer is zeroed once as it grows, not on every
  read. Check: `decoder_read_zeroes_each_byte_once` (a one-byte reader over 20 kB zeroes
  32768 bytes; the old code zeroed per read).
- **Hetzner client** (`ops/hetzner.rs`) on `gohttp`, as hcloud-go v2.53.0's `&http.Client{}`
  (`hcloud/client.go:277`): `resend::default_transport()` (ProxyFromEnvironment, keep-alive,
  gzip), no client timeout, net/http's redirects; the body read before any status rule and its
  error returned bare (`client.go:384-397`); a network error with `Timeout()` retried
  (`client_handler_retry.go`); a wait the context ends returns the last error; a cancelled call
  shuts its socket at once. Checks against `tools/hetzner-vectors.go` (hcloud-go itself
  against local fakes): `the_proxy_tunnel_names_the_hetzner_api` (`Get "...": Forbidden`, the
  CONNECT head with `User-Agent: Go-http-client/1.1`),
  `redirects_are_followed_as_net_http_follows_them` (Referer, `stopped after 10 redirects`
  after 10 requests), `a_body_that_ends_early_is_the_bare_read_error` (`unexpected EOF` for
  200 and 503), `a_cancelled_call_releases_its_socket_at_once`; `ops.mjs` no longer masks the
  transport text and records the proxy's whole head.
- **LiveKit /metrics** (`voice/metrics.rs`) on `gohttp`: the admin route's 5 s and the
  collector's 10 s clients, each over a transport of its own as
  `&http.Transport{TLSClientConfig: liveKitTLSConfig()}` (`livekit_admin_service.go:92`,
  `metrics_collector.go:107`): no proxy, no ALPN, no dial or handshake limit, no idle limit
  (`IdleConnTimeout` is now a `Transport` field). Head `GET /metrics HTTP/1.1`, Host,
  `User-Agent: Go-http-client/1.1`, `Accept-Encoding: gzip` (was `Connection: close`, no
  Accept-Encoding). Checks: `the_scrape_goes_out_as_go_sends_it` (head, gzip, connection
  reused), `ops.mjs` `lkHeads`.
- **The one-shot path** in `email/resend.rs` (Target, exchange, proxy_for, ProxyEnv,
  head_field, its TLS config) and `voice::livekit::target`/`http` are removed.
- **Cancellation on Windows** (`gohttp/transport.rs` `Timed`): the shutdown a cancel sends
  does not end a blocked receive on Windows while the peer keeps the connection, so a read
  under a cancel waits in 50 ms slices and looks at the cancel between them (writes keep one
  timeout, the deadline, so a send cut part way is never sent again). Check:
  `a_request_in_flight_ends_when_its_context_is_cancelled` (19.9 s without, under 2 s with).
- **stopEmailDelivery** (`email/delivery.rs`, `main.rs`): `EmailDeliveryService.Start`
  (`services/email_delivery.go:291-311`) runs under a worker context that the stop cancels;
  every statement and the send of a batch run under it, so a batch in flight fails through its
  own error paths, is logged as `email delivery batch incomplete`, and the loop returns. Same
  order as Go's `main.go` (after the friend anniversaries). Rust joins the worker after the
  cancel (Go does not wait); the batch ends at its next statement, so the join is short.
  Check: `a_stop_ends_the_batch_in_flight_and_the_worker` (a database that never answers: the
  batch and the worker end within 2 s of the stop; without the fix the worker never returns).
- **Diagnostics.Stop** was already wired (`diagnostics/mod.rs`, `handlers/diagnostics.go:124-130`).

### Still different after w13

- **Go's detached dial**: when getConn gives up, Go's dial goes on (`WithoutCancel`) and its
  connection may be pooled; Rust's dial ends with the request. Not observable in the texts.
- **Racy Go cases** left out of the vectors: a client deadline just before the context's,
  behind a wrapper, gives either `context deadline exceeded` or
  `net/http: request canceled while waiting for connection`, with or without the suffix,
  from the same binary.
- **`LIVEKIT_INSECURE_TLS`** is deliberately not ported (the owner's decision, 2026-12-23):
  the metrics clients always verify the certificate and the variable has no effect. An
  installation that sets it for a self-signed LiveKit certificate gets no metrics from that
  instance; it needs a certificate the server trusts.
- **The read slices on Windows** rely on a receive that timed out (`SO_RCVTIMEO`) being
  usable again, which Winsock's documentation leaves undefined. In practice the receive is
  retried as it is; Linux, the production target, needs no slices for the cancel (a shutdown
  ends a blocked `recv` there) but takes them the same way, harmlessly.
- **`metricsCollector.Stop`'s `CloseIdleConnections`** is not called (`voice/collector.rs` is
  outside this task); the idle connections go when the process does.

### Parity (w13)

Each script alone, Go (`hichat-go.exe`) then Rust, on 9740-9773, diffed:

- `outbound`: 3 lines, the documented `h2` ALPN offers. (A first Rust run gave a fourth line,
  `diag timeout` without its `(Client.Timeout exceeded while awaiting headers)`, when the
  context-deadline rule of didTimeout applied to every phase; fixed in f135d16b.)
- `email`, `diagnostics`, `messages-extras`, `voice`, `voice-recheck-pool`, `shutdown`,
  `lifecycle`, `verification-provider` (with dummy `RESEND_API_KEY`/`RESEND_FROM` and
  `HTTPS_PROXY` at a closed port): identical.
- `voice-gaps`: identical (the documented line did not appear).
- `w8-admin`: identical, `undecodable2xx` included (9740/9741, fakes up to 9749). A first run
  (9750/9751) differed in one count, `livekit_metrics_history` 2 against 3: the collector's
  passes during the run, a matter of how long the run took. A second run on 9772/9773 was
  identical but put its fakes on 9776-9781, two ports past this task's range; the third,
  in-range run is the one reported.
- `music`, `verification`, `campaign`, `notifications`, `friends` (the scripts that reach the
  e-mail delivery tables): identical.
- `outbound` again after the read-only slicing: the same 3 `h2` lines.
- `ops`: identical, with the Hetzner transport text no longer masked (`Get
  "https://api.hetzner.cloud/v1/servers/N": Forbidden` from both), the proxy's whole CONNECT
  head, and the new `lkHeads` (`GET /metrics HTTP/1.1 | Host | User-Agent:
  Go-http-client/1.1 | Accept-Encoding: gzip` from both). The first Go run stopped at
  "timed out waiting for the first tick" (the telemetry ticker, untouched here); the second
  Go run was identical to Rust.

### The review of w13 (settled on `server/w12-net`)

- **didTimeout on a connection** (`gohttp/mod.rs` `do_at`, `email/resend.rs` `send_until`):
  Go arms the client's deadline in `Client.do` (`c.deadline()`, `net/http/client.go:623`) in
  the caller's goroutine, microseconds after the caller made its context, and behind a
  wrapper the suffix is the timer goroutine's flag (`client.go:405-421`). Rust counted the
  client's deadline from when the blocking pool ran the exchange, after the `spawn_blocking`
  hop, so on a loaded host the client's timer was later than the context by the hop and a
  request that failed on its connection lost the suffix. `Client::do_at` takes the call's
  start; `send_until` takes it before the hop. Check: test
  `a_late_blocking_hop_keeps_the_client_timeout_suffix` (one blocking thread, busy for 80 ms
  when the send is made: without the fix `Post "...": context deadline exceeded`, with it
  Go's suffixed text), against the new Go vector "head outlives the context, the client a
  moment later, wrapped" (`tools/outbound-vectors.go ctx`). Go races itself there. Sent one at
  a time, 600 runs each on Windows and on Linux (go1.27.5, client deadline 0 or 20 us after
  the context's) gave `context deadline exceeded (Client.Timeout exceeded while awaiting
  headers)` 278 / 245 times, `net/http: request canceled (Client.Timeout exceeded while
  awaiting headers)` 305 / 342 times, and the bare `context deadline exceeded` 17 / 13 times
  (2.8% / 2.2%; 12-18% with ten requests at once). The two suffixed texts are the vector's
  lines and Rust must give one of them; the bare text is left out because it is also what the
  unfixed code gives every time. Rust always gives the first text, unless its read ends within
  the microseconds between the two deadlines, and then the bare one, as Go. The same vector is
  checked without a hop in `a_context_that_ends_first_is_the_answer`. The other clients are not affected: LiveKit's
  RoomService client has no client timeout, and the Hetzner, metrics and preview clients use
  the transport directly, where a context that ends first leaves the client's timer out.
- **The metrics scrape's timeout** (`voice/metrics.rs` `scrape`): Go's 5 s and 10 s
  `Client.Timeout` are armed by `Do` in the caller's goroutine (`net/http/client.go:623`;
  callers `livekit_admin_service.go:392`, `metrics_collector.go:229`), and `Do` or the body
  read fails when they run out. Rust counted them from when the blocking pool ran the request
  and waited for the pool without a limit. Now they count from before the `spawn_blocking` hop
  (`do_at`) and end the wait too; a request still queued then is cancelled and sends nothing.
  Test `a_full_blocking_pool_does_not_stretch_the_timeout` (one blocking thread, busy for 2 s,
  a 300 ms limit): the old code answers with metrics after 2.0 s, `do_at` without the limit on
  the wait gives None after 2 s, the fix gives None at the limit and no connection. `do_at`
  alone has no check of its own: the limit on the wait covers what it changes. It shows only
  with a full pool, so no parity script reaches it.
- **Same shape, the link preview's 8 s client** (`msgextras/preview.rs`): it counted from the
  blocking thread and its wait had no limit of its own. It now counts from the flight's call
  (`do_at`), and a fetch still queued when the time is up or the flight is cancelled is dropped
  without a dial (504 PREVIEW_TIMEOUT, cached, as Go's timeout). A fetch that runs keeps its
  slot until it ends. Test `a_full_blocking_pool_does_not_stretch_the_timeout` in `preview.rs`.
- **Stale notes**: the paragraph above that kept the one-shot functions in `resend.rs` is
  removed; `w8-ops.md`'s Hetzner proxy, transport-text and socket lines now say what the
  `gohttp` client does; `voice/metrics.rs` points here instead of a `w12-net.md` that does not
  exist; `w8-admin.md` dates the decode change to this branch and refers to `send_until` /
  `CancelOnDrop` instead of a removed line.
- **Linux**: 062e6d57 built and tested offline in a throwaway container from the local
  `rust:1.99.1-bookworm` image (`cargo test --release --offline --locked`): 527 passed, 0
  failed, 2 ignored, so the `cfg(unix)` / `target_os = "linux"` lines of `gohttp/net.rs`
  (`os_text`, `dns_error_text`) and `transport.rs` compile there. Clippy was not run on Linux
  (the image has none).

Parity of 062e6d57, each script alone, Go then Rust:

- `outbound` (9740/9760): the 3 documented `h2` lines. An earlier run had a fourth line from
  Go's side: `diag timeout` came back from the Go binary without its suffix, the race measured
  above, while Rust gave the suffix. The script does not mask it: a mask would also hide the
  defect fixed here. If that line shows up with the bare text on Go's side, run it again.
- `email`, `diagnostics`, `verification`, `campaign`, `notifications`, `friends`,
  `messages-extras`, `verification-provider`, `ops`: identical.
- `w8-admin` (9740/9741): identical in the last run. The first Go run stopped at `fetch failed`
  (cause not looked into); the second pair differed in two lines that Go itself gives both ways
  between its two complete runs: `read music requester privacy: [timeout: ]context deadline exceeded`
  and `runtime_telemetry` 1 against 0 (the minute tick). Neither is in this branch's code.
- Not run for 062e6d57: `voice`, `voice-gaps`, `voice-recheck-pool`, `music`, `shutdown`,
  `lifecycle`; all but `music` ran for a5f1662d, below.

Parity of a5f1662d (the metrics scrape), each script alone, Go on 9740 and Rust on 9760:
`ops`, `voice`, `voice-gaps`, `w8-admin`, `lifecycle`, `shutdown`, `voice-recheck-pool`,
`localtime`, `quote-snapshot`: identical.

## Lines that are now false

`PARITY.md`, "Open differences", "Outbound requests":

```
- Link preview fetch: no gzip, the webpki root set, no punycode, its own
  HTTP/1.1 client. `PREVIEW_STOPPING` cannot be reached, and a panic
  answers 502. (`messages-extras.md`)
- E-mail (Resend) client: HTTP/1.1 with `Connection: close`, no redirects,
  only plain `http://` proxies. (`email-notify-export.md`)
- Diagnostics e-mail: a timeout's error text differs. (`w2-misc.md`)
```

To be replaced by one line: "E-mail (Resend) client: HTTP/1.1 only, Go uses HTTP/2 where the
provider offers it (needs the `h2` crate). (`w9-outbound.md`)".

`parity-notes/messages-extras.md`, "Known differences":

```
- **Link preview fetch:** no `Accept-Encoding: gzip` (Go's transport asks for
  gzip and decodes it; Rust sends no Accept-Encoding, so the bytes parsed are the
  same); TLS roots are the webpki (Mozilla) set, not the system store; host
  names are not converted to punycode (Go's resolver would look up an IDN
  through IDNA); the fetch runs on a blocking thread with its own HTTP/1.1
  client (no keep-alive, no proxy, no HTTP/2).
- **`PREVIEW_STOPPING`** is mapped in the handler but practically
  unreachable: Rust has no preview `Stop()` on shutdown. A flight is aborted
  only when its last waiter has gone.
- **Panics** in the preview worker are not turned into 500
  `PREVIEW_INTERNAL`: a panic on the fetch thread would answer 502
  `PREVIEW_UPSTREAM`.
```

`parity-notes/email-notify-export.md`, "Known differences":

```
- The Rust client sends HTTP/1.1 with `Connection: close` and does not follow redirects. The
  Resend API does not redirect `POST /emails`.
- Proxies: like Go, the client honours `HTTPS_PROXY`/`HTTP_PROXY` (read once; never for localhost
  or loopback hosts) and `NO_PROXY` (`*`, hosts and domains; ports and CIDR entries are not
  interpreted). Only `http://` proxies without credentials are supported; any other proxy setting
  fails the send instead of bypassing the proxy.
```

`parity-notes/w2-misc.md`, "Known differences", "Diagnostics":

```
  - A timeout logs a bare "context deadline exceeded"; Go prefixes `Post "<url>": `.
```

(That line also described Go's text incompletely: the Go binary's text carries the
`(Client.Timeout exceeded while awaiting headers)` suffix as well.)
