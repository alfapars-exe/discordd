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
- The old one-shot client functions stay in `resend.rs` because the LiveKit metrics scrape
  (`voice/metrics.rs`) and the Hetzner client (`ops/hetzner.rs`) use them. The LiveKit
  RoomService client moved onto `gohttp` in w12 (below).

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
  misbehaving`, `lookup H: i/o timeout`, `lookup H: operation was canceled`; on Linux with the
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
- The metrics scrape (`voice/metrics.rs`) and the Hetzner client still use the one-shot
  exchange; those files are outside this task.

### Still different after w12

- **HTTP/2** (above) and the **listener during teardown / SIGTERM**: excluded from this task.
- **An empty root store** (no system roots and no `SSL_CERT_FILE`): rustls' WebPKI verifier
  cannot be built without a root, so the plain verifier reports `UnknownIssuer` before the
  name check; Go would report a name mismatch first. Not reachable on the production image.
- **A deadline that falls exactly between the semaphore and the context check** of a preview
  flight: Go returns the raw `context.DeadlineExceeded` there (500); Rust answers 504. A
  window of one statement.
- **Stopping the diagnostics and delivery sends at shutdown**: Go cancels them through the
  lifecycle context (`server/main.go`); the Rust client cancels on drop, but the wiring belongs
  in `main.rs` and `diagnostics/mod.rs`, outside this task.
- **Linux texts** (lower-cased errno strings, the nameserver suffix, `read: connection reset
  by peer`) are written from Go's source and unit-tested through `os_text_for` and
  `dns_error_text`, but this machine has no Linux target, so the Linux build was not compiled.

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
