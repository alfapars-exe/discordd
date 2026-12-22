# Wave 9: P2P calls

Branch `server/w9-p2p`, on top of 7da25cb7. The five P2P WebSocket ops
(`p2p_call_initiate`, `p2p_call_accept`, `p2p_call_decline`, `p2p_call_end`,
`p2p_signal`) were accepted, rate-limited and dropped. They now do what Go's
`services/p2p_call_service.go`, `ws/client_p2p.go`,
`ws/p2p_signal_validation.go` and `p2p_callback_wiring.go` do.

## What Go's P2P calls are

Read this first, because the task list asked for more than Go has.

- A call lives in memory only (`server/models/p2p_call.go:20`,
  "ephemeral, in-memory only (no DB persistence)"). There is no call table,
  no REST route, no system message in the DM and no inbox notification.
  `grep -ri p2p server/handlers server/repository` finds only the client-log
  category prefix (`handlers/client_log.go:161`, already ported in
  `admin/clientlog.rs:159`).
- Who may call whom is one rule: an accepted friendship
  (`p2p_call_service.go:101`, `InitiateCall`, through
  `friendChecker.GetByPair`). A block on either side wins because
  `GetByPair` orders blocked rows first. There is no DM-settings check.
- "Answered elsewhere" is the `p2p_call_accept` frame going to every
  connection of the receiver, not a frame of its own.
- A reconnect restores nothing: a receiver who connects while being rung
  gets no frame, but the call is still his to accept.
- `Hub.Shutdown` (`server/ws/hub.go:261`) does nothing for calls. Timers and
  calls end with the process.
- What reaches the database: the friendship and user reads of initiate, one
  `email_delivery_jobs` row for an unanswered ring, and `app_logs` rows.

## What changed

### `crates/server/src/p2p/mod.rs` (new): the call service

State under one lock, as `p2pCallService.mu`: calls by id, the call of each
user (both parties are reserved from the first ring), the v1 description
revisions of each call, the ring timers.

| Go | Rust | Behaviour |
| --- | --- | --- |
| `InitiateCall` | `initiate` / `initiate_call` | self-call → `bad request: cannot call yourself`; not an accepted friendship, or any lookup failure → `forbidden: not friends`; caller reserved → `bad request: already in a call`; receiver reserved → `p2p_call_busy {"receiver_id"}` to the caller and `bad request: user is busy`; user lookup failure → the call is removed, an `app_logs` error row (category voice) `P2P call initiate: caller lookup failed` / `… receiver lookup failed`; otherwise `p2p_call_initiate` to the receiver, then to the caller, then the 30 s ring timer if the call still rings |
| `AcceptCall` | `accept` | `not found: call not found`, `forbidden: only receiver can accept`, `bad request: call is not ringing`; otherwise active, timer stopped, `p2p_call_accept {"call_id"}` to the caller, then to the receiver (all connections) |
| `DeclineCall` | `decline` | decline by the receiver or cancel by the caller, ringing only; `p2p_call_decline {"call_id"}` to the other party only |
| `EndCall` | `end` | `bad request: not in a call`; a named id that is not the user's call → `not found: call not found`; `p2p_call_end {"call_id"}` to the other party only, ringing or active |
| `RelaySignal` | `relay` | active call and consistent membership or `forbidden: not an active call participant`; v1 revision rules (`conflict: stale description`, `conflict: unrelated answer`); a legacy description clears the pending v1 offer; `p2p_signal` to the other party |
| `HandleDisconnect` | `handle_disconnect` | the user's last connection closed: the call is removed, `app_logs` error row (category voice, the user) `P2P call ended due to WS disconnect` `{call_id}`, `p2p_call_end {"call_id","reason":"disconnect"}` to the other party |
| `expireRingingCall` | `expire_ringing_call` | `p2p_call_end {"call_id","reason":"no_answer"}` to the caller, then the receiver; the missed-call e-mail job for the receiver (`communication`, dedupe key `missed-call:<id>`), written only for a verified, enabled, human account that keeps communication e-mail on; a failed write logs `service.p2p_call` ERROR `missed call email enqueue failed` `category=communication` |

The callback failures are `server` ERROR records with Go's messages and
attributes (`p2p call initiate failed` with `area`, `caller_id`,
`receiver_id`, `err`; `p2p call accept failed` / `p2p call decline failed`
with `area`, `user_id`, `call_id`, `err`; `p2p call end failed` with `area`,
`user_id`, `err`; `p2p signal relay failed` with `area`, `sender_id`,
`call_id`, `err`), through `crate::logx`, so they are copied to `app_logs`
as Go's pipeline copies them.

### `crates/server/src/p2p/signal.rs` (new): payloads

- The handlers decode `json.Marshal(event.Data)`, not the frame's bytes, so
  every decoder reads the re-marshalled `d` (`game::wire::remarshal`).
- `decode_initiate`, `decode_call_id`, `decode_end`: the typed structs and
  `handleP2PCallEnd`'s map rule (no payload, `null` or `{}` end whatever
  call the user is in; any other object needs a non-empty string under the
  exact key `call_id`).
- `decode`: `P2PSignalData` as encoding/json of the Go binary (go1.27.5)
  fills it, including the cases a hostile client can send: keys matched
  without case, the last one winning; `null` leaving strings and integers
  and clearing `candidate`, `capabilities` and `sources`; a second array
  decoding into the first one's slice.
- `Signal::valid`: `P2PSignalData.Validate`, every rule.
- `Signal::to_json`: the relayed signal, fields in struct order with
  `omitempty`.

### `crates/server/src/hub/inbound.rs`

- `p2p_op`: the five `handleP2P*` handlers. A payload that does not decode
  is dropped without a record. One that decodes but lacks a field is
  dropped with the `ws.dispatch` WARN Go writes (`p2p_call_initiate missing
  fields`, `p2p_call_accept missing call_id`, `p2p_call_decline missing
  call_id`, `p2p_signal invalid payload`, each with `user_id`). Accepted
  ops run in the user's ordered callbacks (`HUB.serial`), and none is
  admitted once the hub shuts down, as `dispatchOwnedCallback`.
- `decode_event_or`: a number that float64 cannot hold anywhere in `d` fails
  the whole message with Go's `invalid message from client` WARN and
  encoding/json's text. This holds for every op, not only the P2P ones;
  Rust used to dispatch such a frame.

### `crates/server/src/hub/presence.rs`

`fully_disconnected` ends with `crate::p2p::handle_disconnect`, after the
stream clear, as `userFullyDisconnectedCallback` orders them.

### `crates/server/src/main.rs` (shared file, two lines)

`mod p2p;` and `p2p::init(pool.clone(), app_log.clone());` after
`voice::init`.

## How it was verified

`contract/parity/p2p.mjs` (new), Go against Rust, output identical. Nine
users, ten sockets, two devices for alice and for bob, one user who
connects late and one who never connects. Every frame every socket receives
is kept raw and listed in hub order per step. It walks:

- initiate: malformed payloads, self, stranger, pending request, blocked in
  either direction, unknown user, any `call_type` string;
- ring: both devices of both users, receiver first; every refusal while
  ringing (accept by the caller or a third user, unknown id, signal before
  accept);
- busy caller, busy receiver (ringing and active), already in a call;
- accept from one device, seen by the other; every refusal while active;
- signals: legacy offer and answer, ICE shapes, 60 invalid payloads (one
  WARN each), payloads dropped without a record, v1 revisions, answer
  relations, glare, legacy mixed into v1, arrays under keys that differ only
  in case, numbers no float64 holds;
- end with and without an id, by either party, ringing and active; decline;
  cancel;
- one device closing (nothing happens), the last device closing while
  ringing and while active, a caller leaving an offline receiver, a receiver
  connecting while rung, then accepting, then leaving;
- the 30 s timeout for an online receiver with a verified address, an
  offline one without, an offline one who turned communication e-mail off;
  an accepted call outliving its ring deadline; both free afterwards;
- 80 declines in one burst on one socket (the per-connection bucket);
- the `app_logs` rows since the start (level, category, user, message,
  metadata, event code, component, error kind, occurrences), the
  `email_delivery_jobs` rows and the row count of every table.

Unit tests (`p2p::tests`, `p2p::signal::tests`, 20 tests, and the range
cases in `hub::inbound::tests`) cover what a script cannot reach or cannot
time: the state machine in every order, Go's `p2p_call_timeout_test.go` and
`p2p_signal_test.go` cases, timers stopped by each terminal action, the
decoder vectors taken from the Go binary's encoding/json, the `Validate`
table and the marshalled frames.

Existing scripts rerun on both servers after the change, each identical
between Go and Rust: `ws.mjs`, `applog-copy.mjs`, `game.mjs`, `hub-rest.mjs`,
`email.mjs`, `voice.mjs`.

`cargo build`, `cargo test` (285 passed), `cargo clippy --all-targets -- -D
warnings` and `cargo fmt --check`, all `--release --offline`, are clean.

The wave brief names bbe653af as the newer base. This branch was cut from
7da25cb7 as its task says; `git merge-tree bbe653af HEAD` reports no
conflict.

## What still differs, and why

- **Info lines.** Go's `service.p2p_call` INFO lines (`call initiated`,
  `call accepted`, `call declined`, `call ended`, `call ended due to
  disconnect`) are written to stderr in the Rust server's line format, not
  slog's. They never reach `app_logs` on either server.
- **Database error text.** `failed to get user by id: <driver text>` in the
  `error` metadata of the lookup-failure row carries sqlx's text where Go
  has pgx's (through `logx::db_err_text`, as elsewhere). A script cannot
  reach it: the row needs the database to fail between two reads.
- **One connection for initiate's three reads.** Go takes a pooled
  connection per read; Rust holds one for the friendship and the two user
  reads. Nothing outside the server sees it.
- **`runtime_telemetry`.** `p2p.mjs` removes that table from its row
  counts: Go's runtime stats logger writes a row on its own clock. It is an
  open difference of its own, not a P2P one.

## Lines of other notes that are now false

Not edited here, as instructed.

`crates/server/PARITY.md`, "Open differences", under "Go features with no
Rust counterpart":

```
- **P2P calls.** The `p2p_call_*` and `p2p_signal` ops are accepted,
  rate-limited and dropped. (`hub.md`)
```

`crates/server/parity-notes/hub.md`, line 89 (false for P2P; the
game-activity half was already false since `game.md`):

```
The voice ops go to the voice module (`parity-notes/voice.md`). The P2P and game-activity ops are known, rate-limited and dropped; those domains are not ported.
```

`crates/server/parity-notes/hub.md`, line 123 (same):

```
- P2P and game activity are not ported, and their ops are dropped. Voice is ported (`parity-notes/voice.md`); `voice_states_sync` carries the live states.
```

`crates/server/parity-notes/logging.md`, line 176, the words `p2p calls,` in
the "Not routed" list:

```
  directory creation, p2p calls, JoinChannel cleanup and MoveUser
```
