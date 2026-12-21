# Warn/error log records copied into app_logs (branch `server/w3-game`)

Module: `crates/server/src/logx.rs`.

## Ported

Go's `pkg/logx` pipeline with `logx.SetAppSink(svcs.AppLog.ConsumeRecord)`
(main.go): every record at Warn or above is copied into `app_logs` unless
its `event_kind` is `http_access`, it carries `skip_app_log=true`, or its
component starts with `service.applog` / `app_log.`.

- The record: `component` first (logx.Component), then its attributes.
  The message is bounded to 1024 bytes, string attributes to 4096, secret
  keys become `***`, and attributes are kept within a 6500-byte JSON
  budget (minus the message), as `pipelineHandler.Handle` does.
- `AppLogService.ConsumeRecord`: metadata = every attribute; level warn or
  error; category from the component (`voice`/`p2p` → voice, `auth` →
  auth, prefix `ws` → ws, `livekit` → livekit, else general), overridden
  by a `category` attribute; `user_id` / `server_id` from the attributes;
  then the existing `AppLog::log` (its 48-key / 4600-byte bounds, event
  code, component, error kind, the queue and the batched writer).
- `logx.EmitAppEvent` (`logx::app_event`): `category`, `event_code`
  (`event_code`, else `event`, else `APP_<LEVEL>`), `user_id`, then the
  other metadata.
- The sink is bound in `main.rs` right after `AppLog::start`; each record
  is also printed to stderr.

Callers switched (the records a parity script reads):

| Go | Rust |
| --- | --- |
| `ws.dispatch`: invalid message, bot inbound op rejected, rate limit exceeded, unknown op, invalid presence status, send buffer full | `hub/inbound.rs`, `hub.rs` |
| `ws.handler`: origin not allowed, websocket upgrade failed (gorilla's handshake error texts), user info fetch failed | `hub/conn.rs` |
| `Hub.logEvent` warn/error (`ws.hub`): WS connect invalid ticket, legacy `?token=` rejected, invalid token, scoped token, user lookup failed, token revoked, account suspended, bot on human gateway | `hub/conn.rs` |

`hub/inbound.rs` now also decodes a `null` message as Go does (the zero
Event: op `""`, so it is rate-limited and logged as an unknown op instead
of an invalid message). `hub/conn.rs`'s handshake checks return gorilla's
error text (`handshake_error`); the shared `upgrade()` keeps calling them
unchanged.

Other `eprintln!` warn/error lines in the server are not routed yet; Go
copies those records too (see "Known differences").

## Parity script

`contract/parity/applog-copy.mjs`: on a fresh database, a WebSocket
client sends a JSON string, an array, `null`, an unknown op, a bad
presence status and five `game_join_offer` frames (two over the limit);
then refused connections (bad ticket, legacy token, foreign origin with a
valid ticket, and a revoked token version and a suspended account, which
both servers refuse at session validation before the gates that log, so
they write no row). Rows written after a marker
are compared (level, category, user, server, message, metadata, request
id, event code, component, error kind, occurrence count) with ids and the
peer port masked.

Result: Go (9270) and Rust (9271) outputs are identical.

## Known differences

- `invalid message from client`: Go's `err` is encoding/json's text. Rust
  reproduces it when the document is not an object (`json: cannot
  unmarshal <kind> into Go value of type ws.Event`); for syntax errors
  and field type errors it writes `invalid message`.
- `WS connect: invalid token` (legacy path, opt-in only) writes `invalid
  token` as its error rather than the JWT library's text.
- Warn/error records elsewhere (services, HTTP 5xx "server error"
  diagnostics with their error text, voice, music, etc.) are still only
  printed by the Rust server; the ones that already wrote `app_logs`
  directly keep doing so. Route them through `crate::logx` as their
  domains need it.
