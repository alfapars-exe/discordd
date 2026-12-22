# Wave 8: GIF search through Klipy, bot tokens on upload reads (branch server/w8-gif)

## Ported

**`Gif.Trending` and `Gif.Search` with `KLIPY_API_KEY` set** (`src/uploads/gif.rs`, `src/uploads/klipy.rs`; Go: `handlers/gif.go`).

- The checks run in Go's order (`gif.rs` `plan`): no key gives 503 "GIF service not configured"; a search without `q` gives 400 "search query (q) is required"; then the user; then one call to Klipy. `per_page` and `page` go through `pkg.ClampInt` (default 24, 1 to 50 for trending and 8 to 50 for search; page 1 to 100).
- The URL is Go's, built the same way: the key and the user id are written into it as they are, and only `q` is escaped (`url.QueryEscape`). A key that makes the URL unparsable gives 502 without a connection, as in Go.
- Every upstream failure is 502 with the route's message: "failed to fetch trending GIFs" or "failed to search GIFs". A success is `{"success":true,"data":{"has_next":…,"results":[…]}}` with Go's field order and escaping.
- **Go has no cache and no limiter for these routes.** `gif.go` keeps no state between requests, and the routes are registered with the auth middleware only. Nothing was added in Rust.
- Go writes no log record in `gif.go`; Rust writes none.
- The client (`klipy.rs`) follows `klipyHTTPClient` on `http.DefaultTransport`:
  - the request head, byte for byte as Go writes it over HTTP/1.1: `GET <path?query> HTTP/1.1`, `Host: api.klipy.com`, `User-Agent: Go-http-client/1.1`, `Accept-Encoding: gzip`, with `Authorization: Basic` and `Referer` on redirects where Go adds them;
  - 10 seconds for the whole call (`gif.go:33`), covering the resolver, the connection, redirects and the body;
  - `CheckRedirect` (`gif.go:34`): at most two redirects followed, each only to `https://api.klipy.com`; the slurp of a small redirect body;
  - only a 200 counts; a non-200 body is read up to 1024 bytes first, as Go does;
  - the body is read through a 1 MiB limit, and only to the end of the first JSON value. A syntax error fails the call at the byte that makes it;
  - decoding follows encoding/json into `klipyAPIResponse`: case-insensitive keys, `null`, duplicate keys merging (a second array reuses the elements of the first), any type error failing the call;
  - response parsing follows `http.ReadResponse` and `readTransfer`: status line, header syntax, 1xx skipping, Content-Length and chunked rules, trailers, when a connection is kept;
  - gzip follows `compress/gzip` (several members, checksums) and the order in which Go hands inflated bytes on;
  - connection reuse follows the transport: two idle connections, 90 seconds idle, draining an unread body for up to 256 KiB and 50 ms, one retry on a reused connection that fails before any answer byte;
  - `HTTPS_PROXY` and `NO_PROXY`: a CONNECT tunnel through an `http://` proxy, with Go's CONNECT request.

**`/api/uploads/...` with an `hb_` bot token** (`src/uploads/access.rs:92`, `src/admin/bots.rs:47`; Go: `handlers/upload_download.go:121`, `services/bot_service.go:209`).

- A bot token counts only in `Authorization: Bearer hb_…`. In the `hichat_media` cookie it is no credential, and a refused bot header does not fall back to the cookie.
- The token is checked as `BotService.ValidateBotToken` checks it: the hash must belong to a token that is not revoked, of a user that is a bot, not deleted, not banned and not disabled. A valid token gets its `last_used_at` stamped; a refused one does not.
- The bot then passes the same rules as a person, for every kind of file the path serves: channel attachments (membership and the read permission), DM and group DM attachments (participant or member), report attachments (reporter or platform admin), feedback attachments (owner or platform admin). Public files need no credentials, and no token is looked up for them.
- The lookup runs on the connection the access check already holds, so the request still uses one connection.
- The 501 for this case is gone (`serve.rs`).

## How it was checked

- **Klipy's answers, replayed.** Go cannot be pointed at a fake Klipy from outside: the host is a constant (`gif.go:19`) and the binary trusts the system roots. So the comparison runs inside each side's tests against the same fake.
  - `crates/server/tools/klipy-scenarios.mjs` writes `tests/klipy_scenarios.json`: 308 scenarios. Each lists the HiChat requests and what a fake Klipy answers, byte for byte.
  - `crates/server/tools/klipy_golden_test.go` runs Go's real `GifHandler.Trending` and `Search` with `klipyHTTPClient`'s transport dialling a TLS fake on 127.0.0.1 (the address and the trusted roots are the only things replaced; the file is compiled in through `go test -overlay`, nothing is added to `server/`). It records, per scenario: each answer's status, body and duration in whole seconds, the addresses dialled, and every request head the fake received with the index of its connection. The record is `tests/klipy_go_golden.json`.
  - The Rust test `uploads::klipy::tests::answers_and_requests_match_the_go_recording` replays the same file against a Rust TLS fake and compares all of it. **308 of 308 match**: status, body, seconds, dials, request heads and which connection carried each.
  - The scenarios cover: paging and escaping, odd keys, the mapping, JSON types and duplicate keys, the 1 MiB limit, status codes, status-line and header parsing, framing (length, chunked, until close, trailers), gzip, redirects, connection reuse and retry, and stalls (the 10 second timeout, including the cases where Go answers 200 only when the timeout cuts a read).
- **Unit tests** in `klipy_tests.rs` and `gif.rs` for the parts: the JSON scanner, head parsing, framing, the chunked reader, gzip, the decoder's read sizes, the page decoding, the request head, the CONNECT request through a fake proxy, a refused tunnel, an untrusted certificate, `ClampInt`, the order of checks.
- **`contract/parity/gif.mjs`** (new), Go on 9840 and Rust on 9841, with a fake proxy on port+10 set as `HTTPS_PROXY`: the answers without a key (both routes, HEAD, POST, anonymous, bad token), the checks before any upstream call with a key, and with a key the CONNECT request each server sends and its answer when the proxy refuses (403, 407, 202), answers a broken head, is not HTTP, closes, tunnels to something that is not TLS, tunnels to a TLS server with a certificate nobody trusts, stalls (502 after 10 s), or accepts and then stalls (502 after 10 s). Output identical.
- **`contract/parity/uploads-serve.mjs`** (extended): eight bots made through `POST /api/bots`. A member bot, an outsider bot and a platform-admin bot read each kind of file (channel, orphan thread, DM, the bot's own DM, report, the bot's own report, feedback, the bot's own feedback, group DM). Tokens that are revoked, of a banned, deleted or disabled bot, or of a user that is no longer a bot are refused, with GET and HEAD. Eighteen ways of writing the credential (unknown token, prefix only, other scheme spellings, two spaces, a tab, no scheme, Basic, upper-case prefix, one character short or long, cookie only, another cookie, a bad bot header with a valid cookie, a bot header with a person's cookie, a person's header with a bot cookie, the query string). HEAD and Range with a bot token. `last_used_at` before any use, after public reads and after the reads. Output identical.
- Scripts run again because the change touches what they cover: `bots.mjs`, `bots-apps.mjs`, `uploads-avatar.mjs`, `media-uploads.mjs`. All identical.
- `cargo build --release --offline`, `cargo test --release --offline` (260 passed), `cargo clippy --release --offline --all-targets -- -D warnings`, `cargo fmt --check`: clean.

## What still differs

1. **HTTP/2 is not spoken. This needs a crate that is not in Cargo.lock (`h2`), so this piece stops here.** Go's default transport offers `h2` and `http/1.1` in the TLS handshake and speaks HTTP/2 when the server picks it, with `user-agent: Go-http-client/2.0` and HTTP/2's lower-case header names. Rust offers `http/1.1` only and sends what Go sends to a server without HTTP/2 (`User-Agent: Go-http-client/1.1`). If api.klipy.com picks HTTP/2 for Go, the two requests differ in protocol and in that header. Whether it does could not be checked: no external network here. The Go recording was made against a fake that offers HTTP/1.1 only, so it does not cover HTTP/2. Cargo.lock has no HTTP/2 implementation (`h2` is absent; axum is built with `http1` only), and writing HPACK and HTTP/2 framing by hand was out of scope.
2. **The TLS handshake is rustls's, not crypto/tls's.** The ClientHello differs (cipher suites and their order, extensions, the ALPN list of point 1), as it does for the other outbound clients of this server. The server name sent is `api.klipy.com` in both.
3. **Trusted roots.** Go on Windows uses the system store; Rust uses `webpki-roots`, as the other outbound clients of this server do. A Klipy certificate that chains only to a root the machine's administrator added is accepted by Go and refused by Rust (502).
4. **Proxies.** Rust tunnels through `http://` proxies without credentials (`email::resend::proxy_for`, shared with the mail client). Go also takes `https://` and `socks5://` proxies and sends `Proxy-Authorization` for credentials in the proxy URL; Rust answers 502 for those. `NO_PROXY` matching is that function's.
5. **Dialling.** Go races IPv6 and IPv4 (Happy Eyeballs) and sets TCP keep-alive; Rust tries the addresses one after another and sets no keep-alive.
6. **A spare connection Go may open.** After a redirect whose body has to be drained, Go starts dialling while the drain runs and uses whichever is ready first. In the recording the drained connection won every time and no spare was dialled; Rust always waits for the drain (at most 50 ms). On a slower machine Go could open one more idle connection than Rust.
7. **An idle connection the server closed** is closed by Go at once; Rust notices when it next wants the connection, or after 90 seconds. The next request goes out on a new connection in both.
8. **Timing inside one read**, only for an upstream that stalls at particular bytes:
   - Go's buffered reader takes at most 4096 bytes at a time, and some of the chunked reader's decisions depend on what is in that buffer. Rust decides on everything that has arrived. The recorded stalls match; a stall placed between a chunk's last byte and its CRLF in a body split across more than one TLS record could be answered at a different moment (same status and body).
   - Go hands the tail of a gzip member to the JSON decoder in pieces sized by the decoder's buffer, and holds only the last piece until the member's trailer is read. Rust holds the whole tail. If a complete JSON value is followed by enough padding in the same member and the upstream then stalls before the trailer, Go answers 200 at once and Rust answers 200 when the timeout cuts the read.
   - A response head over 64 KiB with a malformed line is refused when the head is complete, not when the line arrives.
9. **The resolver.** Rust's lookup runs on a helper thread that is abandoned at the deadline; the answer is still 502 at 10 seconds.

The success path against the Go binary itself (not its handlers under test) was not compared: there is no way to make the binary reach a fake Klipy without changing the machine's trusted roots.

## Shared files touched

- `crates/server/src/email/resend.rs`: `proxy_for` went from private to `pub(crate)` (one word), so the Klipy client reads the proxy environment the same way.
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
