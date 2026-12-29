# Connection layer and request lifecycle (wave 6): parity notes

Branch `server/w6-conn`, based on 95968634. Review findings 10 (the global part), 11, 14, 16 and 19.

Files: `linger.rs`, `web.rs` (`entry`, `gate`, `finish_unread`), `main.rs`.
Outside the group, one or a few lines each: `music/handlers.rs`, `e2ee/handlers.rs`, `media/cosmetics.rs`, `media/game_join.rs`.
New: `contract/parity/timeouts.mjs`, `crates/server/tools/disconnect-check.mjs`.

## A client that goes away mid-request (findings 10, 11, 19)

### What Go does

- `conn.serve` starts a background read once the request body is at EOF (`startBackgroundRead`). When that read sees the client's EOF or an error it calls `cancelCtx()`. Nothing else happens: the handler goroutine keeps running until it returns.
- The handlers pass `r.Context()` on (701 uses under `server/handlers`), so after the cancel every context-bound database call fails with `context canceled`. Steps that take no context still run: `os.Remove`, hub broadcasts, cache invalidation, anything on `context.Background()`.
- So a Go handler is never stopped between two statements, but it does stop early: at its next context-bound call, through its normal error path, with its cleanup code.
- Waits tied to the request context in Go: the animated-image slots (`image_banner`, expressions, gif), the game activity lock, the link-preview flight and semaphore, music `waitReady`, the WebSocket handler's registration.

### What Rust did

hyper drops the service future when the client closes mid-request (`mid_message_detect_eof`). The handler was polled inside that future, so it stopped at whatever `.await` it had reached, with no error path and no cleanup: between a file write and its row, or between a committed delete and its event, audit row or cache invalidation.

### The fix

`web::gate` runs the handler through `web::detached`: a spawned task that keeps the request's logx scope (`logx::current` / `logx::scope`, the crate's only task-local). A panic in the task is raised again in `entry` (`JoinError::try_into_panic`, `resume_unwind`), so `catch_unwind` still answers 500 and records it.

Unit tests in `web::tests`: `a_handler_runs_to_its_end_when_its_request_is_dropped`, `a_detached_handler_keeps_the_request_scope`, `a_detached_handler_panic_reaches_the_recover_layer`.

### Does any handler need the drop to end?

No handler was found that does.

- Long waits are bounded on their own: animated slots (`ANIMATED_TIMEOUT`), link preview (8 s deadline and a semaphore), pool acquire (10 s), voice and export timeouts. Music `wait_ready` is resolved by `connect_bot`, which always sends `ready`.
- Streamed responses (`Body::from_stream` in `export/handlers.rs`, `servecontent.rs`, `landing.rs`, the music stream) are polled by hyper after the handler returned, not by the handler. They are still dropped with the connection.
- A WebSocket upgrade returns its 101 from the handler; the socket runs in axum's `on_upgrade` task as before.

### Accepted difference: Rust finishes what Go abandons

After the client is gone, Go stops at the next context-bound database call; Rust now runs the handler to its end. This is the review's fix, and it keeps the rule that nothing is lost: every state Rust can reach here is one Go also reaches when the client leaves a moment later.

`crates/server/tools/disconnect-check.mjs` sends 11 attachment uploads (16 MB each) and 11 moderator deletes and closes each connection 0–160 ms after the last byte. It is a check, not a parity script, because Go's own output differs from run to run.

| Server | Uploads stored | Messages deleted / audit rows | Leftovers |
|---|---|---|---|
| Go (2 runs) | 3 of 11 | 4 / 4, 5 / 4 | one run: 1 deleted message without audit row, 2 files without a row |
| Rust before (2 runs) | 2 of 11 | 6 / 6, 7 / 7 | one run: 1 file without a row, 1 message without its attachment row |
| Rust now (3 runs) | 11 of 11 | 11 / 11 | none |

One more run of Go and of the old Rust build ran side by side and their outputs were not labelled: 7 deleted / 6 audit rows with 2 files without a row, and 7 / 5 with 4.

In an earlier run Go also left an attachment row without its file: the cancel reached an INSERT that PostgreSQL had already committed, and the handler removed the file.

Other limits:

- hyper also drops the request when the client only half-closes (it does not allow half-close). Go would still write the answer; Rust runs the handler but the answer has nowhere to go.
- At shutdown, detached handlers of clients that are already gone end with the runtime.
- Each request costs one `tokio::spawn`.

## Deadlines (finding 14)

`server/main.go:461-467`: ReadTimeout 15 s, WriteTimeout 15 s, IdleTimeout 60 s, no ReadHeaderTimeout. `linger.rs` keeps them as deadlines on the socket, the way `conn.serve` and `conn.readRequest` set them. The module comment has the rules. The review's four corrections are in:

1. No idle phase before the first request: its 15 s run from the accept.
2. An expired deadline makes `poll_read` / `poll_write` return `io::ErrorKind::TimedOut`; hyper then closes without an answer, as Go does.
3. The stream and `web::entry` share per-connection state (`Arc<Conn>`) through a custom `Connected` type (`linger::Peer`). `entry` reports the start of a request, the end of its body, the end of its response and a 101 (`linger::Turn`). `ConnectInfo<SocketAddr>` is still set for its two readers.
4. A timed-out body, compared with Go:
   - A handler that decodes JSON from the stream gets what arrived, and answers as Go's `json.Decoder` does (400 "invalid request body" for a cut value; a complete value is used).
   - Multipart answers 400 "bad request: failed to parse multipart form". `read_capped` already did.
   - The four handlers whose Go originals use `io.ReadAll` (cosmetics, group session upload, game join, music control) now treat a failed read as Go's error: `linger::body_failed`.
   - The answer carries `Connection: close`, as `chunkWriter.writeHeader` sets it. hyper closed without the header.

Per-route exceptions: `music` play (45 s, two places) and search (25 s) move the write deadline (`linger::set_write_deadline`), as `ResponseController.SetWriteDeadline` does in `handlers/music.go:103,193` and `music_control.go:126`. A hijacked connection (101) has no HTTP deadline; the hub's own ping (30 s), pong (90 s) and write (10 s) deadlines apply.

Go's `HICHAT_MAINTENANCE` listener (ReadHeaderTimeout 5 s) was ported later (`src/maintenance_mode.rs`, `w13-startup.md`). The music worker bridge came in w14; its limits are in `music.md`.

### Unread request bodies

Measuring the slow-body case showed one more rule that the deadlines depend on. Before the answer to a request whose body the handler left unread, net/http reads up to 256 KiB of the rest (`chunkWriter.writeHeader`), for as long as the read deadline allows. hyper answers at once and closes.

`Turn::respond` now does this for every request; `finish_unread` only did it for gate refusals.

- A body that never comes: the answer waits for the read deadline and says `Connection: close`.
- A body that comes late: the answer waits for it and the connection stays open.
- A body declared at 256 KiB or more, or one still waiting for `100 Continue`: no wait, `Connection: close`. `finish_unread` now skips the read for a declared length too; it used to read 256 KiB first.
- Not done when the connection closes anyway: a request with `Connection: close`, an HTTP/1.0 request, a response with `Connection: close`.

### Evidence

`contract/parity/timeouts.mjs` (new, about 100 s per server, raw sockets, times rounded to the second): identical on Go and Rust, 292 lines. Go's measured behaviour:

| Case | Go |
|---|---|
| Nothing sent; head late; head dripped | closed at 15 s, no answer |
| Head in time, dripped | answered |
| JSON body stalls or drips past the deadline | 400 at 15 s, `Connection: close`, closed |
| Body stalls after a complete JSON value | handler's answer (401) at 15 s, `Connection: close` |
| The same on an `io.ReadAll` route | 400 at 15 s |
| Multipart body stalls | 400 at 15 s |
| Gate refusal, body stalls | 401 at 15 s; declared 300 000 bytes: 401 at once |
| Unread body never comes / comes at 5 s / declared 300 000 bytes | 200 at 15 s and closed / 200 at 5 s, open, idle close at 65 s / 200 at once and closed |
| Idle keep-alive; with 3 bytes sent | closed 60 s after the answer |
| Idle, then a head that stalls / a body that stalls | closed 15 s after its first bytes / 400 then |
| Idle 20 s, then a request | answered; closed 60 s later |
| Reader stops, resumes at 13 s / at 16 s | complete / cut off, closed at 16 s |
| WebSocket answering pings | open at 75 s |
| WebSocket silent | closed at 90 s (hub pong deadline) |

Unit tests in `linger::tests` (10 for the deadlines, with short timeouts): first request from the accept, the body's deadline and its end, idle from the flush, four bytes starting the next request, an already waiting read, pipelined bytes, the write deadline, a hijack, a late report.

### Known differences (not fixed)

- **TCP keep-alive.** Go's listener turns it on (15 s). tokio's `TcpStream` has no setter and `socket2` is not a direct dependency, so it is left out (the review accepts this). It is not visible to a client that answers.
- **A body that stalls after a head sent in one piece right at the connect.** In Go the read deadline (start of the request + 15 s) and the write deadline (end of the head + 15 s) are then microseconds apart, and whether the answer still gets out is a race. In 12 tries Go answered 5 times and closed without an answer 7 times; as the second request of a kept-alive connection it never answered (12 tries). Rust's timers have 1 ms granularity; in the same test it did not answer any of the 5 requests whose body the handler read. `timeouts.mjs` sends the end of the head one second late to stay out of this.
- **A pipelined request whose first bytes arrive in the same read as the previous request**, and then stalls: Rust gives it 60 s (it cannot see the boundary inside hyper's buffer until the previous response is flushed, and then counts 15 s only when four bytes are there); Go gives it 15 s.
- **Bytes delivered to a reader that stopped reading** depend on the kernel's buffers on both servers.

Outside this group, seen while measuring:

- `ws.mjs` `readLimit.closed`: Go usually reports no close frame, Rust code 1009. The build before this change does the same (2 of 2 runs each); in the last run both agreed.
- `startup.mjs` `livekit_metrics_history` differed once (Go 2, Rust 0), from Go's own collector timing; three later runs were identical.
- A silent WebSocket's third ping is due at 90 s, the same moment as the pong deadline, on both servers.

## TCP_NODELAY (finding 16)

`LingerListener::accept` sets it on every accepted socket, as net's `newTCPConn` does. Unit test: `linger::tests::accepted_sockets_have_nodelay`.

## Parity scripts run, Go against Rust, final build

All identical: `timeouts`, `gate-body`, `ranges`, `landing`, `uploads-serve`, `media-uploads`, `ws`, `hub-rest`, `music`, `export`, `startup`, `applog-http`, `applog-copy`, and for the body changes `e2ee`, `media`, `game`, `messages`, `multipart-sends`, `uploads-avatar`, `dms`, `groups`.
