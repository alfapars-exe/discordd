# w13-web: the HTTP connection layer on the wire

Go 1.27.5's net/http server against hyper 1.13 (through axum::serve). The
Go references are to `C:/Program Files/Go/src` and to `server/`.

Checks: `contract/parity/http-wire.mjs` (raw sockets, one connection per
case), `contract/parity/frontend.mjs` (big and none), and the unit tests named
below. Each was run against Go and Rust one after the other, never at the same
time.

## The head gate (src/conn_head.rs, linger.rs `HeadGate`)

hyper parses request heads by its own rules. It answers some heads Go refuses
and refuses some Go answers. It also writes its own refusals as an empty body
with Content-Length and Date, where Go writes text raw to the socket and then
closes.

`LingerStream` therefore holds each head back from hyper until the head is
complete, and judges it first by Go's rules:

- `net/http/request.go:1101` readRequestLimit, which covers:
  - parseRequestLine (`:1040`);
  - validMethod (`:857`);
  - ParseHTTPVersion (`:830`);
  - url.ParseRequestURI (`net/url/url.go:420`, `:432`): control bytes, empty target, `*`, scheme, `invalid URI for request` (`:471`), parseAuthority and parseHost (`:512`, `:549`), and path unescape;
  - "too many Host headers" (`:1165`);
- `net/textproto/reader.go:523` readMIMEHeader:
  - the folded first line (`:549`);
  - canonicalMIMEHeaderKey (`:757`), where a key with a space is kept, and refused later;
  - value bytes and continuation lines;
  - the 500-value cap, which is errTooLarge;
- `net/http/transfer.go`:
  - readTransfer (`:499`): Transfer-Encoding is ignored on HTTP/1.0;
  - parseTransferEncoding (`:639`): anything but a single `chunked` is unsupportedTEError;
  - parseContentLength (`:1093`): differing values are a 400, and equal duplicates are kept once;
  - fixTrailer (`:775`, "bad trailer key" `:806`);
- `net/http/server.go:1028` conn.readRequest:
  - leading CR/LF is skipped only after a POST (`:1048`);
  - hitReadLimit gives 431 (`:1052`, limit 1 MiB + 4096);
  - an unsupported version gives 505 (`:1059`, `:1125`);
  - isH2Upgrade (`:1066`);
  - "missing required Host header" (`:1068`);
  - "malformed Host header" (`:1071`);
  - "invalid header name" (`:1075`).

The verdict is one of these:

- **Refuse.** conn.serve's answer (`server.go:2091-2125`) is written raw:
  - `HTTP/1.1 400 Bad Request` with `Content-Type: text/plain; charset=utf-8`, `Connection: close` and the body `400 Bad Request`;
  - `HTTP/1.1 400 Bad Request: <text>` or `505 HTTP Version Not Supported: <text>` for a statusError;
  - `501 Not Implemented` with "Unsupported transfer encoding" (`:2111`);
  - `431`, followed by closeWriteAndWait.

  None of them carries a Date or a Content-Length. The connection then closes. A partial head followed by EOF is a 400 (measured on the Go binary); EOF with nothing read closes silently, and so does EOF with under 4 bytes of a next request (Peek(4)). A read timeout also closes silently (isCommonNetReadError `:2114`), but bufio's ReadLine hands out a line that was cut short before it gives the error, so a half line is judged as if it had ended there: `GET /api/n` and then nothing is a 400 at 15 s, `GET /api/n HTTP/1.1` and then nothing is silence (`HeadReader::cut_off`).
- **Accept.** The head goes on to hyper, rewritten where hyper would read it differently or refuse it:
  - a folded line is joined with one space;
  - `HTTP/1.x` with x > 1 becomes HTTP/1.1 (Go: ProtoAtLeast(1,1));
  - `PRI * HTTP/2.0` without headers becomes HTTP/1.1, and the mux then answers 400;
  - Transfer-Encoding is dropped on HTTP/1.0;
  - Content-Length is dropped next to `chunked`, as readTransfer deletes it. Before this, hyper closed the connection after such a request.

  - The target is written so that the http crate takes it (`Target::for_hyper`): in origin form, the path as URL.EscapedPath gives it (`net/url/url.go:687`), and the bytes the http crate refuses in a query as %XX. Go takes every byte from 0x21 to 0xff but 0x7f in a target (and a `%` in a path only before two hex digits); the http crate refuses `<`, `>`, a backtick, lone 0x80-0xff and more. The query as sent goes beside the head ([`linger::RawQuery`]), because redirects repeat it (`server.go:2443` Redirect, `fs.go:787` localRedirect) with non-ASCII bytes as lower-case %xx (`http.go:156`). `http:/x`, `http:///x`, `mailto:x` and `CONNECT a:1/x` go the same way. An absolute target's host replaces the Host line, as r.Host is that host (`request.go:1101`); the WebSocket origin check compares it (`server/ws/handler.go:95`).
  - A header name over 65535 bytes, which the http crate cannot hold, is left out. No handler asks for one.
  - A head hyper would refuse for its size goes on without the lines hyper has no use for, and `Turn::begin` puts them back on the request (`Beside::aside`). hyper takes at most 100 header lines (DEFAULT_MAX_HEADERS) and has a read buffer of about 400 KB; axum::serve gives no way to raise either. Go takes 500 header values and 1 MiB + 4096 bytes. Everything but Host, Connection, Content-Length, Transfer-Encoding, Expect and Upgrade goes around hyper once a head has over 100 lines or 256 KiB. Repeated Connection and Upgrade lines are joined into one, and only the first Expect goes to hyper.

  After the head comes the body: a Content-Length body passes byte for byte, and a chunked body passes as far as its framing is followed (chunk sizes, extensions, data, the last chunk and its trailer). The next head is judged from its own first byte.
- **More.** The head is not complete yet. It stays under the read deadlines, as before. `HeadReader` keeps its place: each line is judged once, when it has ended, and nothing before it is read again, folded lines included.

**One request at a time.** conn.serve (`server.go:2070-2215`) reads the next request after the answer to the last one. hyper reads on while a handler runs, and before its service has begun. So once a head has gone to hyper, the gate gives hyper nothing of the next one, accepted or refused, until the answer is flushed (`HeadGate::in_flight`). What goes beside a head (empty path, raw query, lines put aside) can then only meet its own request, and a refusal comes after every answer owed. Before this, a pipelined request got the empty path, the login or the request id of its neighbour, and a refused third head replaced the second answer. Bytes of a next head that came in the same read count for its deadline: 15 s from the answer.

The gate also tells `Turn::begin` when a target had no path (`GET http://host HTTP/1.1`, `CONNECT *`). Go's r.URL.Path is "" there, and the mux redirects to `/` (or `/?x=1`). The http crate reads that path as `/`, so `web::route` gives the mux "" ([`linger::EmptyPath`]), and the access line has path="".

Tests:
- `conn_head::tests`, with vectors as the Go binary answered them on the wire;
- `linger::tests::the_head_gate_answers_and_rewrites_as_go_reads`;
- `the_chunked_framing_is_followed_to_its_end`;
- `a_head_in_single_bytes_is_judged_like_a_whole_one`;
- `conn_head::tests::a_large_head_goes_around_hyper` and `linger::tests::lines_put_aside_are_back_on_the_request`; on the wire, http-wire `headers`: 99, 100, 150, 499 and 500 lines, 150 Connection lines, a 70000-byte name, 5000 folded lines, and a request id and a login behind a 1000000-byte header and behind 150 lines (500000 bytes, as the case was at first, passes without the lines put aside: hyper's buffer had room);
- `linger::tests::the_next_head_waits_for_the_answer`, `half_a_next_head_in_the_same_read_has_the_read_timeout`; on the wire, http-wire `pipelined` (every kind of answer followed by a second request, and heads that never end);
- `conn_head::tests::every_byte_go_takes_gets_to_the_handler`, `goresp::tests::a_redirect_repeats_the_query_as_sent`; on the wire, http-wire `bytes` (all 256 values in a path and in a query) and `targets`;
- `conn_head::tests::a_head_in_pieces_is_read_once` counts the bytes looked at;
- `a_head_after_a_chunked_body_is_judged_from_its_start`;
- http-wire.mjs sections `requestLine`, `headers`, `framing`, `cut`, and `after` (two-fault ordering, pipelining).

## Targets the mux and the server decide (web.rs, linger.rs)

- **Decoded socket paths.** RequestLogger (`server/middleware/request_logger.go:152`) and finalHandler (`server/main.go:412`) compare r.URL.Path, which is the decoded path. So `/%77s` is `/ws`, and `/api/internal/music-worker/%6Aob` is the job socket: no request id, no CORS. Checked by http-wire `targets` and frontend `muxTargets`.
- **`*` with any method but OPTIONS.** ServeMux.ServeHTTP (`server.go:2913`) answers 400 with `Connection: close` (HTTP/1.1), after the middleware ran. Checked by frontend none `muxTargets`, and by http-wire `GET *` and `POST * with a body`.
- **CONNECT.** chunkWriter.writeHeader (`server.go:1434`) does not reuse a connection after a CONNECT. A refused CONNECT says `Connection: close` (`:1570-1581`). A 2xx CONNECT closes without the header, and no unread body is discarded (`Turn::respond`). The gate stands aside after a CONNECT head. Checked by http-wire `targets` (CONNECT cases) and frontend `muxTargets`. No route of this server answers a CONNECT with a 2xx, so the 2xx branch has no check.
- **Expect.** conn.serve (`server.go:2130-2139`):
  - a value other than 100-continue gets sendExpectationFailed (`:2284`): 417, `Connection: close`, before any middleware;
  - `100-continue` is hasToken (`request.go` expectsContinue);
  - with no body it changes nothing. It used to close the connection here (`finish_unread`).

  Checked by http-wire `Expect other` and `Expect 100-continue no body`, and by `conn_head::tests::has_token_is_net_https`.
- **A connection that closes anyway.** chunkWriter.writeHeader discards an unread body only when the connection would be reused (`server.go:1447`), and writes `Connection: close` only for HTTP/1.1 (`:1535-1548`). So a request with `Connection: close`, or HTTP/1.0 without keep-alive, is answered at once whatever its body does, and the HTTP/1.0 answer has no Connection header. Expect counts only from HTTP/1.1 on (`:2131`). Checked by http-wire `closing`.
- **`OPTIONS *` with a chunked body.** globalOptionsHandler (`server.go:4191`) reads the body through a 4 KiB MaxBytesReader on the server's own writer. Past the limit, requestTooLarge (`server.go:566`) closes the connection. Checked by frontend `notMatched` "OPTIONS * chunked body 5000".

## requestTooLarge behind RequestLogger: already equal

The review asked for `Connection: close` on an over-limit body. Go does not send it on this server's routes:

- maxBytesReader.Read (`request.go:1269-1272`) calls requestTooLarge only when its writer has that unexported method.
- Every handler writes through RequestLogger's statusRecorder (`server/middleware/request_logger.go:84`). Its embedded http.ResponseWriter interface does not carry the method.
- So Go keeps the connection open after client-log's 16 KiB 400, and answers the next request on it.
- Past the 8 MiB BodyLimit, the unread rest is over 256 KiB and closes the connection by the ordinary rule.

Both are in http-wire `after`, and Rust gives the same answers. Only globalOptionsHandler (above) hits requestTooLarge.

## TCP keep-alive (linger.rs `set_keep_alive`)

newTCPConn (`net/tcpsock.go:289`) with ListenConfig.KeepAlive 0 sets these on every accepted socket (`net/dial.go:18-27`; Windows sets all three, tcpsockopt_windows.go):
- idle 15 s;
- interval 15 s;
- count 9.

Test: `linger::tests::accepted_sockets_have_go_keep_alive` reads back SO_KEEPALIVE and the count. Windows has no getter for the idle time or the interval.

## Timeouts

http.Server (`server/main.go:464-466`) sets ReadTimeout 15 s, WriteTimeout 15 s and IdleTimeout 60 s. It sets no ReadHeaderTimeout, so the head has the read timeout. These were already ported (linger.rs `Deadlines`, w6-conn).

A head the gate holds back is read under the same deadlines. The linger tests that modelled hyper reading half a head now expect the gate to hold it until the deadline. timeouts.mjs is in the sweep.

## Handlers whose second Decode fails on a failed read

json.Decoder's second Decode reads on to io.EOF. A body whose read fails (the read deadline, a broken chunk) fails it, even when a whole value came first. `read_body` hands over what arrived before the failure, so these handlers now also ask `linger::body_failed`:

| Go | Rust | http-wire case |
| --- | --- | --- |
| account_lifecycle.go:29, account_anonymization.go:35, application_removal.go:39, server_ownership.go:38 | auth/handlers.rs `read_confirmation` | `after`: POST /api/users/me/disable |
| email_verification.go:120 | auth/handlers.rs `verification_body` | verify email |
| bot.go:81,148,188 | bots/mod.rs `strict_body` | bot create, transfer request |
| application_registry.go:20 | bots/apps.rs `limited_body` | manifest |
| application_game_grants.go:40-41 | bots/games.rs | game identity |
| email_campaign.go:53 | campaign/mod.rs | campaign |
| media_label.go:47 | media/media_label.rs | media label |
| server_event.go:59 | servers/handlers.rs event body | event |
| group_dm.go:61 (decodeGroupJSON, every group route with a JSON body) | groups/handlers.rs `body` | group create |
| preferences.go:62 | users/handlers.rs `update_preferences` | preferences |
| spam_inbox.go:70 | spam/handlers.rs `write` | spam |
| email_unsubscribe.go:110 (ParseForm, io.ReadAll inside) | email/unsubscribe.rs | unsubscribe |

Together with the io.ReadAll handlers w6-conn did, that is every Go handler that needs the end of the body.

Check: http-wire `after` "stalled body after a whole value (second Decode)" and the section `stalled`. Each case sends a whole value the handler would act on, or refuse with another answer, a Content-Length 10 bytes longer, and the end of the head one second late. Go answers the 400 at 15 s, and `stalledRows` shows that nothing was stored. Negative control: the build of 8b5372e7, which has none of these checks, differs in all 12 `stalled` cases (201 and a row for the bot, the campaign and the event; the unsubscribe token consumed; 404, 409, or another 400 for the rest). The disable case was measured with a build that left out only the check in `read_confirmation`: 409.

## RequestLogger's access line and duration (logx.rs `access`, ops/http_stats.rs)

`server/middleware/request_logger.go:189-229`: one record per request that reaches the middleware. WebSocket paths, refused heads, `OPTIONS *` and the 417 never reach it.

- The message is `http request`, and the attributes come in this order: event_kind=http_access, route, request_id, method, path (diagnosticPath), status, bytes, duration_ms, ip (ratelimit.ExtractIP).
- Level: Debug for a status below 400 on /api/client-log, /api/version, /api/health, /api/ready and `*/music/state`; Info for everything else, and Info for any request over 2 s.
- LOG_LEVEL applies.
- The line goes to stdout in slog's form. That is text when LOG_FORMAT=text, or when it is unset and ENVIRONMENT is development, dev or local (config.defaultLogFormat). Otherwise it is JSON, with time as RFC3339Nano and strings without HTML escaping.
- Records of kind http_access are not copied to app_logs (pipelineHandler).

**The duration** is the one the HTTP-window rollup also gets:
- It ends where `next.ServeHTTP` returns: when the handler (with the middleware) has its answer.
- For a streamed body, it ends when the last frame has been handed on, and the bytes are those handed on (0 for a HEAD of a file, which Go's ServeContent does not write). The first version of this branch observed a streamed answer when it began, with 0 bytes: `Pending::done` fixes that.
- What the server does after that is not counted: the discard of an unread body (finishRequest, `finish_unread`, `Turn::respond`) and the flush. Before this change it was counted, up to the last byte on the socket.

**Bytes** is the body length the handler produced: 0 for 1xx, 204 and 304; the full length for HEAD, as statusRecorder counts it.

**Abandoned requests** are observed once, when their handler ends (a detached handler), or when the connection is lost during the discard after an answer (`http_stats::Pending`). A client that leaves while a gate's query runs has no answer: Go's query fails with context.Canceled, pkg.ErrorCtxErr (`server/pkg/response.go:110`) returns without writing, and RequestLogger turns `rec.status == 0` into 499 (`request_logger.go:193-196`). Rust records 499 with 0 bytes there.

**Text form.** needsQuoting (`log/slog/text_handler.go:148`) decides, and strconv.Quote writes: `\x01`, `\u200b`.

Checks:
- http-wire `access`: field order, values, level, and whether the duration stays under a second. The trickled 200 KB body to a 404 and to the 401 of `POST /api/servers` is read after the answer.
- `logx::tests::the_access_line_is_request_loggers`.
- `http_stats::tests::an_answered_request_is_observed_once_where_it_was_answered` (a 300 ms discard lands in the 25 ms bucket).
- `a_streamed_answer_is_observed_at_its_end`, `a_request_dropped_before_any_answer_is_a_499`.
- http-wire `access` also has a streamed file (GET, HEAD, Range), a path slog quotes, and a client that leaves while `auth_sessions` is locked (499). The build before this change differs in all of these but the HEAD.
- The JSON form was compared by hand with LOG_FORMAT=json against the Go
  binary (`/api/nope` with X-Forwarded-For, `/api/a%3Cb%3E`): same keys,
  order, values, `<` unescaped, time with Go's trimmed nanoseconds.

## Left as they are

- **A target over 65534 bytes.** The http crate cannot hold it (`MAX_URI_LEN`), and hyper answers 414 with an empty body; Go serves it (404 here). It is the one difference in http-wire (`long target 70000`, 21 lines).
- **One framing value over hyper's buffer** (a Connection or Host value of over about 400 KB) is still hyper's 431. Read from the code, not measured. The same limit of 65534 bytes holds for a target that grows past it when its bytes are escaped.
- **A chunked body with broken framing.** The gate cannot follow it, so the rest passes to hyper unjudged until the answer is flushed.
- **How a connection ends after its last answer.** After `Connection: close` or HTTP/1.0 with an unread 300000-byte body, Go drops the socket and the client may see a reset; here it is a FIN. After an HTTP/1.1 `Expect: 100-continue` whose body never comes, the answer is the same and says `Connection: close`, but Go keeps the socket until the body or the read deadline (body.Close, `transfer.go:1019`), and here it closes at once. http-wire `closing` leaves both out of the comparison.
- **Large answers of known length.** For these, the duration ends when the handler returns. Go's handler blocks in Write once its 4 KiB buffer and the socket are full, so a client that reads slowly makes Go's duration longer. hyper takes the whole body at once. Answers this server builds in memory are small JSON and text. Files and other large bodies are streamed, and their span ends with the last frame.
- **A client that leaves while its handler runs.** One record on both sides, but Go's handler is cancelled at its next database call and often ends as a 499, where Rust's handler runs to its end and its status is recorded (w6-conn.md). Also, a gone client whose cancelled query is the users row (auth.go GetByID) is a 401 in Go's line and a 499 in Rust's.
- **Debug routes, by design** (frontend `pprofAdmin`). pprof is not ported. With HICHAT_PPROF=1 and a platform admin:
  - Go answers 200 with runtime data; Rust answers 501 with a JSON error. Routes: `GET /debug/pprof/` (index), `GET /debug/pprof/profile`, `GET|POST /debug/pprof/symbol`, `GET /debug/pprof/trace`, `GET|HEAD /debug/pprof/heap`, `GET /debug/pprof/goroutine` (also `?debug=2`), `GET /debug/pprof/allocs`, `GET /debug/pprof/block`, `GET /debug/pprof/mutex`, `GET /debug/pprof/threadcreate`.
  - `GET /debug/pprof/cmdline` answers in both.
  - An unknown profile name is a 404 in both.

## Parity sweep

Every script in contract/parity, Go then Rust, never both at once on this branch's side; other work ran on the machine and the test database meanwhile. All are equal except:

| Script | Lines | Why |
| --- | --- | --- |
| http-wire | 21 | `long target 70000`, above |
| frontend big, none | 60 each | `pprofAdmin` only, above |
| forms | 8 | Go leaves a temp file and closes after it; known before this branch |
| path-ids | 4 | cooldown 31 s (Go) against 30 s: the Windows clock tick, known before this branch (admin.md) |
| outbound | 3 | Go offers h2 in its TLS ALPN; known before this branch |
| export-bound | 6 | the script orders two rows by job id, one of them random; differs from run to run |

After the pipelining change these were run again, Go then Rust each alone, with the numbers above or 0: http-wire, timeouts, gate-body, shutdown, ws, ranges, uploads-serve, multipart-sends, ops, landing, applog-http, frontend (big, none), path-ids, forms, hub-rest, media-uploads, messages, lifecycle, bots, groups, email, verification, account, outbound, music, voice. The other scripts were not. Of three timeouts runs one was equal, and two differed by one rounded second in one case (`readerBack13` 14 against 13, where Go gives both; `stalledAfterValue` 16 against 15, cause not established; the next run was equal). outbound once had a second row of a timeout's text differ (5 lines), then 3 again.

Negative controls: the build of 05f4a781 differs in 40 http-wire cases of `headers`, `targets`, `bytes`, `pipelined` and `closing`; the build from before large heads went around hyper answers 431 to the 1000000-byte case. With the hold and the kept place taken out, four unit tests fail (`the_next_head_waits_for_the_answer`, `half_a_next_head_...`, `the_head_gate_answers_...`, `a_head_in_pieces_is_read_once`).

The pair scripts mfa-login and lock-handover (Go, Rust) and reverse (both directions) exit 0.

Not equal the first time, equal when run again: timeouts (the Rust server's connections were all reset at 6 s; cause not found, two later runs equal), game, startup, viewers-errors, messages and ops (a wait or a second count that fell differently), gif (its port was taken).
