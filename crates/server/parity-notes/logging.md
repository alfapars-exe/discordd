# Warn/error log records copied into app_logs (branches `server/w3-game`, `server/w4-logs`)

Module: `crates/server/src/logx.rs`.

## Ported

Go's `pkg/logx` pipeline with `logx.SetAppSink(svcs.AppLog.ConsumeRecord)`
(main.go): every record at Warn or above is copied into `app_logs` unless
its `event_kind` is `http_access`, it carries `skip_app_log=true`, or its
component starts with `service.applog` / `app_log.`.

- The record (`logx::Rec`): `component` first (logx.Component; none for
  the default logger, `Rec::bare`), then its attributes, string or raw
  (numbers and booleans, budgeted unquoted as Go's JSON does). The
  message is bounded to 1024 bytes, string attributes to 4096, secret
  keys become `***`, and attributes are kept within a 6500-byte JSON
  budget (minus the message), as `pipelineHandler.Handle` does.
- The request context: `web::entry` runs every non-WebSocket request
  inside a task-local `logx::Request` (RequestLogger's context: request
  id, method, `diagnosticPath` path with invite codes masked, start time,
  the `ClaimRequestError` flag and the matched route
  `"METHOD /pattern"`). A record built with `.ctx()` (Go's `*Context` /
  `LogAttrs(ctx, …)`) gets `request_id` appended when it has none, and
  the row's request id, as the pipeline and `enqueue` do. Records logged
  with `context.Background()` in Go are built without `.ctx()`.
- `AppLogService.ConsumeRecord`: metadata = every attribute; level warn or
  error; category from the component (`voice`/`p2p` → voice, `auth` →
  auth, prefix `ws` → ws, `livekit` → livekit, else general), overridden
  by a `category` attribute; `user_id` / `server_id` from the attributes;
  then `AppLog::log` (48-key / 4600-byte bounds, event code, component,
  error kind, the queue and the batched writer).
- `logx.EmitAppEvent` (`logx::app_event`, `logx::app_event_ctx`):
  `category`, `event_code` (`event_code`, else `event`, else
  `APP_<LEVEL>`), with a request context `operation`, `path`,
  `duration_ms`, then `user_id`, then the other metadata.
- `Rec::log` prints and forwards.
- `logx::stdlog`: a line net/http gives the standard logger, through the
  bridge's slogWriter (Info, no component, `via_stdlog=true`).
- `logx::db_err_text` / `err_text`: the text Go's driver gives an error
  (`ERROR: <message> (SQLSTATE <code>)` for a PostgreSQL error, `sql: no
  rows in result set`), for `err` attributes.

### HTTP diagnostics (pkg.DiagnosticError, RequestLogger, Recover)

- `HTTP_INTERNAL` (`server error`, component `http`, error kind
  `internal`, level error; attributes `event_code`, `error_kind`,
  `status`, `request_id`, `method`, `path`, `err`, `operation`,
  `duration_ms`): written by `goresp::error` for every 5xx (pkg.Error →
  ErrorCtxErr inside the request logger), by `web::error_ctx_500`
  (ErrorCtx), by `bots::internal` with the driver's error text, and by a
  few handlers that answer a hand-written 500 where Go uses ErrorCtx
  (uploads serve, badge icon, voice states, music, export).
  `ErrorCtxCode`'s upstream/timeout kinds are written at Warn (music's
  502/504 with `component=music`, `operation`).
- `HTTP_UNREPORTED`: `web::entry` writes it for a 5xx that no handler
  reported (`err` empty, plus `route` and a second `duration_ms`), e.g.
  `ErrorWithMessage(503, …)`.
- `HTTP_PANIC` (`panic recovered in HTTP handler`) for a caught panic.
- `AUTH_RECOVERY_FAILED` (status 200) for a forgot-password attempt
  that could not complete.
- WebSocket and music-worker paths have no request context, as in Go;
  there `goresp::error` logs pkg.Error's bare record (`server error`,
  `status`, `err`, no component).
- The link preview claims cached failures (no record) and writes
  ErrorCtxCode's record with `component=link_preview`, `host` and its
  own `duration_ms` (Warn for upstream/timeout).
- `path` is `r.URL.Path`: escapes decoded, invalid UTF-8 as one U+FFFD
  per run (pkg.SafeLogString).

### Records routed

- Hub (`ws.dispatch`, `ws.handler`, `ws.hub`): the inbound frame
  warnings, refused connections, mute check failures, voice op field and
  permission warnings (see `applog-copy.mjs`), and `WebSocket unexpected
  close` for close codes 1006 (EOF without a close frame), 1011 and 1012
  with gorilla's CloseError text. The other unexpected codes but 1000 and
  1001 are an Info line (`ws.dispatch` `unexpected websocket close`); the
  info row Go also gives them in `app_logs` is not written.
- `service.member` `failed to notify profile update` with Go's err text
  (errors.Join of the recipients' failures, encoding/json's
  UnmarshalTypeError for a non-bool flag).
- Auth (`auth`, category auth, request context): `Login failed: invalid
  password`, `Login blocked: account suspended`, `password change
  attempted with wrong current password`, `Refresh token reuse detected —
  all sessions invalidated` (error, claims the request error, event code
  `token_compromise_detected`), plus the reset-token and session
  revocation warnings.
- Services, with Go's component, message and attribute keys:
  `service.message` (channel outbox/preparation, attachment fetch,
  mention permission), the default logger's message attachment and send
  completion records, `service.reaction`, `service.notification`,
  `service.channel_message_notification`, `service.group_dm`,
  `service.dm` (outbox, unread e-mail with category communication,
  attachment and notification cleanup, staging cleanup),
  `service.link_preview`, `service.saved`, `service.search`,
  `message_reminders`, `server_event_notifications`,
  `friend_anniversary_notifications`, `service.email_delivery`,
  `service.channel`, `service.server`, `service.member`,
  `service.friendship`, `service.upload_cleanup`,
  `account_asset_cleanup`, `service.expression_clone`, `service.device`,
  `service.auditlog`, `service.admin_user`, `service.admin_server`,
  `service.musicbot` (sessions, queue caps, requester privacy, publisher
  reconnects, playback persistence, yt-dlp diagnostics),
  `handler.livekit_webhook` (all nine records), `voice` (fanout,
  credits, moderation on join, permission recheck, the `voiceLogger`
  records paired with each lifecycle `logError` row), `server` with
  `area=voice|typing|presence`, `service.cosmetic`, `boot`,
  `maintenance` (sweeps, orphan census), `service.e2ee`.
- `music playback failed` and the AdminUpdateState / AdminDisconnectUser
  permission failures are AppLogger rows in Go (not pipeline records)
  and are written the same way.

## Error reporting to Sentry (`src/sentry.rs`)

Go's `pkg/logx/sentry.go`: off without `SENTRY_DSN`; a DSN that does not
parse is a warning and the server runs without it. `logx` hands over every
`Rec` (and `logx::line`) at Error whose `event_kind` is not `http_access`,
after the redaction and the size limits of the log record. An event is the
message, level, tags (`component`, `event_code`, `error_kind`, `category`),
fingerprint, `contexts.attributes`, environment and release. Rows that go
to `AppLog` directly (`music playback failed`, for one) are not events, as
in Go.

- No `sentry` crate: the event is one small POST, sent with `gohttp` (the
  client and TLS roots the server already has).
- One thread sends, from a queue of 1000 events; an event that finds it
  full is dropped. 429, `Retry-After` and `X-Sentry-Rate-Limits` pause it.
  A clean stop and `logx::fatal` wait for it for at most 2 s.
- Script: `contract/parity/sentry.mjs <server-exe> <port>`.

Different from Go, on purpose:

- Not sent: the host name (`server_name`), module list, device, OS, runtime
  and trace contexts, the DSN in the envelope header, client reports, a
  stack trace. `platform` is `native` and the SDK is `hichat.rust`. The
  release is `RELEASE` or the SDK's environment variables, never a guess
  from the version control system.
- A redirect is not followed.
- The init warning names what is wrong with the DSN without quoting it. A
  key with unprintable characters is refused there (Go accepts it and then
  fails every request).

## No line outside the log (branches `server/w14-log-records`, `-2`)

`src/` has no `eprintln!` (one test prints a timing):
what the server reports is a record in LOG_FORMAT, at LOG_LEVEL, and from
Warn up in app_logs and, for an Error, in Sentry.

- One `server error` record per 5xx answer, with the cause. The helpers
  (`From<sqlx::Error> for GoError`, each module's `fail` / `internal`)
  used to print the cause and answer with a bare "internal error". The
  text now travels in the `GoError` (`goresp::internal`, `goresp::Wrap`
  for `fmt.Errorf("…: %w", err)`, `db::wrap` for the repositories' own
  contexts) and only `goresp::error` writes it, redacted. The answer is
  still "internal server error"; an error that is swallowed on the way
  leaves no trace, as in Go.
- The rest: a print next to a `Rec` is gone, a print alone became Go's
  record, and where Go says nothing (the unsubscribe page's 503) so does
  Rust. Records Go does not have: `boot` `pprof: Go runtime profiles do
  not exist…` (Info), and two Warns of `service.musicbot`: `a peer
  connection has stopped, reconnecting` and the unavailable `turns:`
  relay.
- The app log's own failures (`service.applog`: failed batch, purge,
  dropped entries) are records too. Go gives them no `skip_app_log`
  attribute; its sink leaves the component out, and so does `logx`.
- `contract/parity/error-records.mjs <server-exe> <port> [all]` renames a
  table away under requests of every module and compares the answer, the
  printed record and the app_logs row. `all` breaks each table in turn
  under each request; `all <regexp>` does so for some of them and starts
  the server again when a rate limit answers, `all <regexp> cold` before
  every request.

### The LiveKit client's lines (`music/lk/`)

Go's SDK and pion log through stdr and the standard logger, which the
bridge makes Info records (`via_stdlog=true`), errors too. `lk/logs.rs`
writes the same text through `logx::stdlog`, and is the sink of the `log`
crate for the WebRTC stack at the level pion prints. What the SDK logs at a
higher verbosity Go does not print, and neither does Rust.

Not written:

- The whole `httpResponse` of a failed validation. Go's text has the
  request's `Authorization` header in it; Rust writes the status code only.
- `no publisher peer connection`, `could not find track to unpublish`,
  `error creating validate request`, `could not add transceiver`, `music
  access validator panicked`, the write-deadline Warns of the music handler
  and the region discovery lines: no such step or failure in Rust.
- pion's own Info lines where webrtc-rs says nothing or something else.

### Go's Info records

Every `Info` call of `server/` outside the tests has its record in Rust,
but these:

- SQLite: `using local SQLite`, `connected and migrations applied`,
  `migration applied`; the snapshot, upload, prune, restore and final
  shutdown lines of `service.backup`. Go does none of this on PostgreSQL,
  and nothing calls its restore.
- `auth` `password reset completed`: on the path of old constructors only;
  the running Go server returns before it.
- `cmd/resize_avatars` and `cmd/music-worker`: programs of their own.
- `audit entry persisted`: `actor_id` and `target_id` are pointers in Go,
  so its line has their memory addresses. Rust writes the ids.

The `voice` Debug lines (`voice move credentials`, the lock timings) are not
written at LOG_LEVEL=debug.

## Parity scripts

- `contract/parity/applog-copy.mjs`: the hub records (unchanged).
- `contract/parity/applog-http.mjs` (new): requests carry a fixed
  `X-Request-Id`; rows written after a marker are compared with ids,
  times and durations masked. It provokes: `HTTP_INTERNAL` from
  CompleteInvocation (the statement PostgreSQL cannot prepare, err
  `ERROR: could not determine data type of parameter $8 (SQLSTATE
  42P18)`), `HTTP_UNREPORTED` from the GIF 503, the LiveKit webhook's
  `failed to load keys` and its `HTTP_UNREPORTED` 500, `service.server`'s
  missing platform LiveKit warning, `service.search`'s allow-list cap
  (501 readable channels), the auth events above (login failures,
  suspension, wrong current password, refresh-token reuse after the 5 s
  grace).

Result: Go and Rust outputs are identical for both scripts.

Wider check (not committed): with a temporary harness change that
appended every script's grouped `app_logs` rows to its output, the whole
suite was run on both servers. Every warn/error row matches in level,
category, event code, component, error kind, message, metadata keys and
path; the remaining differences are `err` texts (listed below), info rows
(`user fully disconnected`, LiveKit joins, which are direct AppLogger
info rows), the diagnostics e-mail `bytes` count (timing) and the music
bot's `connectBotToRoom: livekit dial failed` (media connection not
ported). Every other
parity script was also re-run on both servers (ports 9504/9512) after
this change. All are identical except the three known, pre-existing
differences: `path-ids` (the Windows 31/30-second cooldown lines),
`uploads-avatar` (the wallpaper stale-user cache, parity-notes/uploads.md)
and `voice-gaps` (its "rtc dials (Go only)" stderr line; stdout is
identical).

## Cannot be provoked from outside

Background workers and failures that need a broken database, a full
queue or an external service: outbox/claim/retention failures,
notification and e-mail workers, music (yt-dlp, LiveKit publisher),
voice lifecycle calls into LiveKit, upload cleanup, audit buffer
overflow, maintenance sweep failures, e2ee backup tampering (possible
with SQL but not covered), panics.

## Known differences

- Invalid UTF-8 path ids: Rust's mux sends NUL instead of the bytes, so
  PostgreSQL's refusal says `0x00` where Go's names the bytes (`0xff`,
  `0xc3`, `0xe2 0x82 0x20`).
- `err` texts: sqlx error texts that are not PostgreSQL errors keep their
  own wording (a pool or connection failure); stored data that does not
  decode has a fixed text where Go shows encoding/json's or time.Parse's
  (requester queue, preferences, game activity settings, join
  preferences, event times); a column that is NULL or of the wrong type
  gives sqlx's decoding text, in places without Go's `failed to scan …
  row` or `failed to get channel by id` in front, and an unknown
  profile audience is called `invalid target preferences`;
  Rust I/O errors add `(os error N)`; e-mail errors use Rust's text;
  JWT/protojson verification texts in the webhook are not reproduced
  (only a missing secret is told apart).
- `invalid message from client` and the legacy `WS connect: invalid
  token` write Rust's error text for syntax/field-type errors (as
  before).
- The info rows the hub writes to `app_logs` (`user fully disconnected (all
  tabs closed)` and the unexpected closes) are not written; the printed
  Info lines are.
- `HTTP_PANIC`'s `panic_type`/`stack` are not Go's (`stack` is empty). The
  `path` attribute is the decoded path on both servers
  (`logx::unescape_path`); an earlier version of this note said Rust
  logged the raw path.
- With `server_members` gone, `PATCH /api/servers/reorder` fails at the
  first UPDATE, Go at preparing it: the inner text differs.
- `DELETE …/bans/{id}`, `GET` and `PUT …/applications` with `roles` gone:
  a permission cache that is still warm answers as if nothing had happened,
  one that has expired is a 500. With both servers started right before the
  request both answer 500 with the same record.
- Not routed (no Rust code path, or Go logs before `SetAppSink` / after
  it is cleared): startup repair and dependency warnings, owner-wait,
  JoinChannel cleanup and MoveUser
  `logError` rows, hub marshal errors, the preview worker panic, DM
  outbox completion, the channel notification actor lookup, the ban
  notification e-mail, `handler.auth` media token failure (the Rust signer cannot
  fail).
- `voice state fanout online recipient limit exceeded` can be written
  once per channel run rather than once per batch; yt-dlp search reports
  `validation_ms` 0; the e-mail batch timeout logs `delivered=0`.
