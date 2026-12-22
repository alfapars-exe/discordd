# Wave 8: GIF search through Klipy, bot tokens on upload reads (branch server/w8-gif)

## Ported

**`Gif.Trending` and `Gif.Search` with `KLIPY_API_KEY` set** (`src/uploads/gif.rs`, `src/uploads/klipy.rs`; Go: `handlers/gif.go`).

- The checks run in Go's order (`gif.rs` `plan`): no key gives 503 "GIF service not configured"; a search without `q` gives 400 "search query (q) is required"; then the user; then one call to Klipy. `per_page` and `page` go through `pkg.ClampInt` (default 24, 1 to 50 for trending and 8 to 50 for search; page 1 to 100).
- The URL is Go's, built the same way: the key and the user id are written into it as they are, and only `q` is escaped (`url.QueryEscape`). A key that makes the URL unparsable gives 502 without a connection, as in Go.
- Every upstream failure is 502 with the route's message: "failed to fetch trending GIFs" or "failed to search GIFs". A success is `{"success":true,"data":{"has_next":…,"results":[…]}}` with Go's field order and escaping.
- **Go has no cache and no limiter for these routes.** `gif.go` keeps no state between requests, and the routes are registered with the auth middleware only. Nothing was added in Rust.
- Go writes no log record in `gif.go`; Rust writes none there. The one line the HTTP client under it can write (bytes on an idle connection) is listed with the client below.
- The client (`klipy.rs`) follows `klipyHTTPClient` on `http.DefaultTransport`:
  - the request head, byte for byte as Go writes it over HTTP/1.1: `GET <path?query> HTTP/1.1`, `Host: api.klipy.com`, `User-Agent: Go-http-client/1.1`, `Accept-Encoding: gzip`, with `Authorization: Basic` and `Referer` on redirects where Go adds them;
  - 10 seconds for the whole call (`gif.go:33`), cut as `Client.Timeout` cuts it: wherever the exchange is at that moment (waiting for a connection, inside a CONNECT reply, inside a TLS record, in a head, between two bytes of a body) the call ends then. A peer that sends one byte every second gets no more time than one that sends nothing (`klipy.rs` `fetch`, `Conn::fill`);
  - the dial is not part of the request, as in `Transport.getConn` (`transport.go:1596`): when the request gives up, the dial goes on under its own limits (30 s to connect, 10 s for the TLS handshake, 1 minute for a CONNECT reply, none for a SOCKS5 handshake) and its connection is kept for the next request. A request that waits takes whichever comes first, the connection dialled for it or one another request hands back;
  - nothing holds a thread: the sockets are the runtime's (`klipy_net.rs`), and the handler waits on a task. Any number of calls can wait on Klipy at once, as any number of goroutines can. The only blocking work is the system resolver, and it runs once per name however many calls wait for it, as Go's `lookupGroup` does;
  - `CheckRedirect` (`gif.go:34`): at most two redirects followed, each only to `https://api.klipy.com`; the slurp of a small redirect body;
  - only a 200 counts; a non-200 body is read up to 1024 bytes first, as Go does;
  - the body is read through a 1 MiB limit, and only to the end of the first JSON value. A syntax error fails the call at the byte that makes it;
  - decoding follows encoding/json into `klipyAPIResponse`: case-insensitive keys, `null`, duplicate keys merging (a second array reuses the elements of the first), any type error failing the call;
  - response parsing follows `http.ReadResponse` and `readTransfer`: status line, header syntax, 1xx skipping, Content-Length and chunked rules, trailers, when a connection is kept;
  - gzip follows `compress/gzip` (several members, checksums) and the order in which Go hands inflated bytes on;
  - connection reuse follows the transport: two idle connections, 90 seconds idle, draining an unread body for up to 256 KiB and 50 ms beside the next dial (`maybeDrainBody` after `Close` has returned, `transport.go:2633`), one retry on a reused connection that fails before any answer byte;
  - an idle connection is watched, as `readLoop` watches it: when the server closes it, it leaves the pool at once; when the server writes on it, it is closed and the standard logger's line is written, `Unsolicited response received on idle HTTP channel starting with "…"; err=<nil>` (`transport.go:2656`), with the bytes quoted as `%q` quotes them and nothing logged for a 408. It goes out as Go's bridge records it (`pkg/logx/logx.go:89`): an INFO record with `via_stdlog=true`, secrets masked, not stored in `app_logs`;
  - the proxy is chosen as `http.ProxyFromEnvironment` chooses it (`src/uploads/httpproxy.rs`, a port of `golang.org/x/net/http/httpproxy`): `HTTPS_PROXY`/`https_proxy`, and every `NO_PROXY` form (`*`, `host`, `.host`, `*.host`, `host:port`, an address, an address with a port, a CIDR range, loopback and `localhost` never proxied);
  - through the proxy: a CONNECT tunnel through `http://` (Go's CONNECT request, `Proxy-Authorization: Basic` for credentials in the URL, only a 200 opens it), the same inside TLS for `https://` (no ALPN offered to the proxy), SOCKS5 for `socks5://` and `socks5h://` (Go's handshake byte for byte, with the username/password method when the URL has a user);
  - dialling follows `net.Dialer`: the addresses of one family first and the other family 300 ms later or as soon as the first fails, each attempt with its share of the 30 seconds, keep-alive probes (30 s idle, 15 s apart, 9 probes);
  - every connection makes a full TLS handshake: no session is resumed, as with Go's transport, which sets no `ClientSessionCache`;
  - a peer whose first bytes are not a TLS record is closed without an alert, as crypto/tls closes it;
  - the trusted roots on Linux are the ones crypto/x509 loads: `SSL_CERT_FILE` or the first bundle that exists, and every certificate in `SSL_CERT_DIR` or the two default directories (`klipy_net.rs` `system_roots`).

**`/api/uploads/...` with an `hb_` bot token** (`src/uploads/access.rs:92`, `src/admin/bots.rs:47`; Go: `handlers/upload_download.go:121`, `services/bot_service.go:209`).

- A bot token counts only in `Authorization: Bearer hb_…`. In the `hichat_media` cookie it is no credential, and a refused bot header does not fall back to the cookie.
- The token is checked as `BotService.ValidateBotToken` checks it: the hash must belong to a token that is not revoked, of a user that is a bot, not deleted, not banned and not disabled. A valid token gets its `last_used_at` stamped; a refused one does not.
- The bot then passes the same rules as a person, for every kind of file the path serves: channel attachments (membership and the read permission), DM and group DM attachments (participant or member), report attachments (reporter or platform admin), feedback attachments (owner or platform admin). Public files need no credentials, and no token is looked up for them.
- The lookup runs on the connection the access check already holds, so the request still uses one connection.
- The 501 for this case is gone (`serve.rs`).

## How it was checked

- **Klipy's answers, replayed.** The Go binary can be pointed at a fake Klipy only where it reads its roots from a file (Linux, see `gif.mjs` below). So the detailed comparison runs inside each side's tests against the same fake.
  - `crates/server/tools/klipy-scenarios.mjs` writes `tests/klipy_scenarios.json`: 331 scenarios. Each lists the HiChat requests and what a fake Klipy answers, byte for byte, with pauses between writes where a scenario needs them and bytes written after an answer in a write of their own.
  - `crates/server/tools/klipy_golden_test.go` runs Go's real `GifHandler.Trending` and `Search` with `klipyHTTPClient`'s transport dialling a TLS fake on 127.0.0.1 (the address and the trusted roots are the only things replaced; the file is compiled in through `go test -overlay`, nothing is added to `server/`). It records, per scenario: each answer's status, body and duration in whole seconds, the addresses dialled, every request head the fake received with the index of its connection, and every line the standard logger wrote. The record is `tests/klipy_go_golden.json`.
  - The Rust test `uploads::klipy::tests::answers_and_requests_match_the_go_recording` replays the same file against a Rust TLS fake and compares all of it. **331 of 331 match.** A scenario that differs only in a duration is replayed once more with no other scenario beside it, and that run is compared: the durations are whole seconds, and on a loaded machine an instant answer once took more than half of one.
  - Two scenarios are marked `varies` ("redirect with a big body", "redirect with a 5000 byte body, two calls"): Go's own recordings of them differ from run to run in the number of connections dialled (1 in some runs, 2 in others), because the drain of the redirect body and the dial for the next request run side by side. For these two the answers, the request heads and the log lines are compared, not which connection carried what. "redirect whose body arrives late" pins the mechanism where it is not random: the body comes 40 ms after the head, Go dials a second connection every time, and so does Rust.
  - The scenarios cover: paging and escaping, odd keys, the mapping, JSON types and duplicate keys, the 1 MiB limit, status codes, status-line and header parsing, framing (length, chunked, until close, trailers), gzip, redirects, connection reuse and retry, stalls (the 10 second timeout, including the cases where Go answers 200 only when the timeout cuts a read, and a head, a body and chunks dripped a byte at a time past the timeout), and 19 ways for a server to write on an idle connection (in the answer's write or a later one, a 408 in three spellings, bytes that are not text, a secret, after a non-200, an unread body, a failed decode, a redirect, a chunked body, a close).
- **Unit tests** in `klipy_tests.rs`, `httpproxy.rs` and `gif.rs`:
  - the parts: the JSON scanner, head parsing, framing, the chunked reader, gzip, the decoder's read sizes, the page decoding, the request head, an untrusted certificate, `ClampInt`, the order of checks;
  - `the_timeout_cuts_the_call_wherever_the_peer_stops`: 13 peers that stop or drip at a different point each (silent after the TCP handshake, stopped inside the ServerHello, a handshake a byte at a time, stopped inside a record of the answer, a record a byte at a time, the body a record at a time, an http proxy stopped inside its CONNECT reply, dripping it, or silent once the tunnel is open, a SOCKS5 proxy silent or stopped inside its answer, an https proxy silent or stopped inside its CONNECT reply). Each call answers 502 between 9.9 and 11 seconds;
  - `a_dial_that_outlives_its_request_serves_the_next`, `calls_need_no_blocking_thread` (40 calls at once on a runtime whose blocking pool is one thread, already taken), `lookups_of_a_name_share_one_question`;
  - `a_deeply_nested_document_needs_no_stack`: a document nested to just under the decoder's limit of 10,000, read on a thread with a 64 KiB stack. Values the page has no field for are skipped by a scanner that keeps its nesting in a vector, not on the stack;
  - the idle watcher: `bytes_on_an_idle_connection_are_logged_and_close_it`, `a_408_on_an_idle_connection_closes_it_quietly`, `an_idle_connection_the_server_closes_is_dropped_at_once`, `the_unsolicited_line_is_gos`;
  - `no_tls_session_is_resumed` (it fails when resumption is switched back on: checked);
  - proxies: `tunnels_through_a_proxy_as_go_does`, `proxy_credentials_go_out_with_the_connect`, `only_a_200_opens_the_tunnel`, `the_socks5_handshake_is_gos` (every refusal with Go's message), `tunnels_through_a_socks5_proxy`, `tunnels_through_an_https_proxy`, `the_first_hop_is_the_one_go_dials`;
  - `addresses_are_dialled_as_net_dials_them` (the 300 ms fallback, the share of the deadline), `roots_are_loaded_from_pem_as_go_loads_them`, `the_shared_transport_is_set_up_as_gos` (the transport the handlers use: its ALPN lists, its route, its limits);
  - `httpproxy::tests::proxies_are_chosen_as_go_chooses_them`: 3330 vectors written by Go (`tools/httpproxy-vectors.go` into `tests/httpproxy_go_vectors.json`): 93 `NO_PROXY` values against 34 request URLs, and 42 proxy values with and without `REQUEST_METHOD`;
  - `a_live_call_to_klipy` is ignored by default: with `KLIPY_API_KEY` and the network it makes one real call through the shared transport (`cargo test --release -- --ignored a_live_call_to_klipy`). It was not run here: no external network.
- **`contract/parity/gif.mjs`**, Go and Rust one after the other, with fakes on port+10 (http proxy), +11 (SOCKS5), +12 (a TLS server as api.klipy.com) and +13 (https proxy). The script needs `openssl` for a certificate and fails without it; it no longer skips anything. Output identical (392 lines). It compares:
  - the answers without a key (both routes, HEAD, POST, anonymous, bad token) and the checks before any upstream call with a key;
  - the CONNECT request each server sends and its answer when the proxy refuses (403, 407, 202), answers a broken head, is not HTTP, closes, tunnels to something that is not TLS, or tunnels to a TLS server whose certificate nobody trusts;
  - five ways of stopping, each answered 502 at 10 seconds by both: nothing after the CONNECT, half a reply line, a reply dripped one byte a second, silence after the 200, half a TLS record in answer to the hello;
  - proxy settings: credentials in the URL (the `Proxy-Authorization` header), a proxy without a scheme, a `NO_PROXY` full of entries that look like api.klipy.com and do not name it;
  - SOCKS5: every message each server sends, in hex, for `socks5://` (open, refused, no acceptable method) and `socks5h://user:pass@` (login accepted, login refused, no login asked), and that nothing is sent after an answer that is not TLS;
  - an `https://localhost` proxy: one TLS hello, the name asked for, no ALPN offered;
  - `SSL_CERT_FILE` naming the fake's certificate. Where the server reads that file (Linux) both answer 200 and the request heads the fake received are compared: a whole call through the server as it runs in production. On Windows, where this was run, Go asks the system's verifier and Rust uses its bundled roots, so both answer 502 and only that was compared.
- **`contract/parity/uploads-serve.mjs`** (extended): eight bots made through `POST /api/bots`. A member bot, an outsider bot and a platform-admin bot read each kind of file (channel, orphan thread, DM, the bot's own DM, report, the bot's own report, feedback, the bot's own feedback, group DM). Tokens that are revoked, of a banned, deleted or disabled bot, or of a user that is no longer a bot are refused, with GET and HEAD. Eighteen ways of writing the credential (unknown token, prefix only, other scheme spellings, two spaces, a tab, no scheme, Basic, upper-case prefix, one character short or long, cookie only, another cookie, a bad bot header with a valid cookie, a bot header with a person's cookie, a person's header with a bot cookie, the query string). HEAD and Range with a bot token. `last_used_at` before any use, after public reads and after the reads. Output identical.
- Scripts run again because the change touches what they cover: `uploads-serve.mjs`, `bots.mjs`, `bots-apps.mjs`, `uploads-avatar.mjs`, `media-uploads.mjs`. All identical.
- `cargo build --release --offline`, `cargo test --release --offline` (341 passed, 1 ignored: the live call), `cargo clippy --release --offline --all-targets -- -D warnings`, `cargo fmt --check`: clean.

## What still differs

1. **HTTP/2 is not spoken. This needs a crate that is not in Cargo.lock (`h2`), so this piece stops here.** Go's default transport offers `h2` and `http/1.1` in the TLS handshake and speaks HTTP/2 when the server picks it, with `user-agent: Go-http-client/2.0` and HTTP/2's lower-case header names. Rust offers `http/1.1` only and sends what Go sends to a server without HTTP/2 (`User-Agent: Go-http-client/1.1`). If api.klipy.com picks HTTP/2 for Go, the two requests differ in protocol and in that header. Whether it does could not be checked: no external network here. The Go recording was made against a fake that offers HTTP/1.1 only, so it does not cover HTTP/2. Cargo.lock has no HTTP/2 implementation (`h2` is absent; axum is built with `http1` only), and writing HPACK and HTTP/2 framing by hand was out of scope.
2. **The TLS handshake is rustls's, not crypto/tls's.** The ClientHello differs (cipher suites and their order, extensions, the ALPN list of point 1), as it does for the other outbound clients of this server. The server name sent is `api.klipy.com` in both, and neither resumes a session.
3. **Trusted roots outside Linux.** Go on Windows and macOS asks the system's verifier; Rust uses `webpki-roots` there, as the other outbound clients of this server do (no crate for the system stores is locked). A Klipy certificate that chains only to a root the machine's administrator added is accepted by Go and refused by Rust (502). On Linux both read the same files.
4. **Host names that are not ASCII in `HTTPS_PROXY` or `NO_PROXY`.** Go turns them into their `xn--` form (`httpproxy/proxy.go:269`, `:285`) before it compares or dials; Rust takes them as written (`httpproxy.rs:24`). api.klipy.com is ASCII, so this needs a proxy with such a name, or a `NO_PROXY` entry written in characters IDNA maps to ASCII.
5. **How many bytes the unsolicited-response line quotes**, in one case: Go quotes what its 4096-byte reader holds at that moment, Rust the bytes that have arrived, cut to 4096. They are the same unless the server sends more than fits in what was left of Go's buffer after the answer. The recorded scenarios match.
6. **Timing inside one read**, only for an upstream that stalls at particular bytes:
   - Go's buffered reader takes at most 4096 bytes at a time, and some of the chunked reader's decisions depend on what is in that buffer. Rust decides on everything that has arrived. The recorded stalls match; a stall placed between a chunk's last byte and its CRLF in a body split across more than one TLS record could be answered at a different moment (same status and body).
   - Go hands the tail of a gzip member to the JSON decoder in pieces sized by the decoder's buffer, and holds only the last piece until the member's trailer is read. Rust holds the whole tail. If a complete JSON value is followed by enough padding in the same member and the upstream then stalls before the trailer, Go answers 200 at once and Rust answers 200 when the timeout cuts the read.
   - A response head over 64 KiB with a malformed line is refused when the head is complete, not when the line arrives.
7. **The spare dial beside a drain is a race in Go itself**, so the number of connections after a redirect with an unread body cannot be matched run for run: see the two `varies` scenarios above. Rust runs the same two things side by side.

The success path against the Go binary itself was compared only as far as the machine allows: `gif.mjs` makes whole calls where the binary reads `SSL_CERT_FILE` (Linux). On Windows there is no way to make the Go binary trust a fake Klipy without changing the machine's trusted roots, and that part of the script compares two 502s.

## Shared files touched

- `crates/server/src/email/resend.rs`: `proxy_for` went from private to `pub(crate)` (one word) in wave 8. The Klipy client no longer calls it: it reads the proxy environment through `uploads/httpproxy.rs`. `proxy_for` still matches `NO_PROXY` its own way (no ports, no CIDR, no `*.host`); the mail client should move to `httpproxy` too.
- `crates/server/src/uploads/mod.rs`: one line, `pub mod httpproxy;`.
- `crates/server/Cargo.toml`: `socket2` named as a dependency (it was already in Cargo.lock through tokio; the lock file gains the one dependency line), for the keep-alive probes.
- `crates/server/src/admin/bots.rs`: `validate_bot_token_on` added (the token check on a connection the caller holds); `validate_bot_token` now shares its two statements. No behaviour change for existing callers (`bots.mjs` and `bots-apps.mjs` identical).
- `crates/server/src/handlers/mod.rs`: not touched. Both handlers were already registered.

## Lines of the "Open differences" list that can go

Under "Requests that answer 501":

```
- `Gif.Trending` and `Gif.Search` when `KLIPY_API_KEY` is set. (`uploads.md`)
- `/api/uploads/...` read with an `hb_` bot token in `Authorization`.
  (`uploads.md`)
```

And the two rows of the 501 table:

```
| `Gif.Trending` and `Gif.Search` with `KLIPY_API_KEY` set | Klipy results | 501 (400 for a search without `q`, as in Go) | `parity-notes/uploads.md` |
| `/api/uploads/...` with an `hb_` bot token in `Authorization` | the file, when the bot may read it | 501 | `parity-notes/uploads.md` |
```

The HTTP/2 point above (difference 1) is a new entry for that list.
