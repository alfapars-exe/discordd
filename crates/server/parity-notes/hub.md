# The WebSocket hub (`ws/`, `handlers/ws*.go`, `database/queue_wake.go`)

Branch `server/p2-hub`. Parity: `contract/parity/ws.mjs`. Run it once per server
and diff the two outputs.

## Ported

| Go | Rust |
| --- | --- |
| `WS.HandleConnection` (`/ws`) | `hub::conn::handle_connection` |
| `WS.HandleBotConnection` (`/api/bot/gateway`) | `hub::conn::handle_bot_connection` |
| `ws.Hub` (register, unregister, broadcasts, server index, invisibility, disconnects) | `hub.rs` (`State`, `add_client`, `remove_client`, `publish`) |
| `ws.Client` read and write pumps | `hub::conn::pump` (one select loop) |
| inbound ops and per-op rate limits | `hub::inbound` |
| presence callbacks (`UpdateStatus`, `UpdateManualPresence`, the 8 s offline debounce) | `hub::presence` |
| `publishDelivery` / `allowedViewers` (`channel_delivery.go`) | `messages::delivery::publish` with `hub::publish::channel_readers` |
| `database.QueueWaker` (LISTEN `hichat_queue_wake`) | `hub::waker::QueueWaker`, which wakes the channel delivery worker |

The waker holds one LISTEN connection, the same count as Go (`ws.mjs` checks `pg_stat_activity`). A row marked ready by hand reaches the clients through NOTIFY within the 300 ms step on both servers. In a separate latency run, publication followed the NOTIFY by 12 to 22 ms on both, where the idle poll would take up to 2 s.

### Handshake, in Go's order

1. Ticket (`?ticket=`): a missing ticket gives 401 `missing ticket` and an unknown or reused one gives 401 `invalid ticket`. With `HICHAT_ALLOW_LEGACY_WS_TOKEN=1` the legacy `?token=` access token is accepted. Without it the response is 401 `legacy token path disabled — use /api/auth/ws-ticket`.
2. `ValidateSession`. Failure gives 401 `session revoked or expired`.
3. User gates. Failures give 401 `user not found`, 401 `token revoked`, 403 `account suspended` or 403 `bots must use the bot gateway`. The server-ban check is skipped because Go wires `banChecker` as nil.
4. Gorilla's checks, in its order:
   - Connection upgrade, else 400;
   - Upgrade websocket, else 426 with `Upgrade: websocket`;
   - GET, else 405;
   - version 13, else 400;
   - CheckOrigin, else 403;
   - Sec-WebSocket-Key, else 400.

   Each refusal sends `Sec-Websocket-Version: 13` with the body `StatusText\n`.

   CheckOrigin allows:
   - an empty origin, `null`, or `file://`;
   - an origin whose host is the request's Host;
   - an exact entry of the initCORS origin list.
5. The 101 response carries no middleware headers, because Go hijacks the connection.

### Limits and timeouts

- Read limit: 32768 bytes. A larger message is closed with 1009.
- Write deadline: 10 s.
- Pong wait: 90 s.
- Ping: every 30 s. Before each ping the session or bot token is validated again. An unauthorized result closes with 4001 `session_revoked` (bots: `credential_revoked`).
- Send queue: 256 frames. When it is full the connection is dropped: it leaves the hub and its socket closes at once, also while a write is blocked on a peer that stopped reading (Go's `removeClient` closes the conn under the write). `Client::dropped` ends the write, the session check and the ping in progress; a `Kick::Close` (DisconnectUser, DisconnectSession) still waits for the write in progress, as gorilla's WriteControl waits for the writer. Test: `hub::conn::tests::a_slow_reader_leaves_the_hub_when_its_buffer_overflows` (Go: `ws/slow_client_cleanup_test.go`).

### Close handshake and malformed frames

`ws.mjs` compares these on both servers (`capacitorClose`, `carolClose`, `closeHandshake`, `frames`).

- A Close frame from the client is echoed with the same code and no text, then the socket closes (gorilla's default close handler). A Close without a status, or with a one-byte payload, is echoed empty. The client sees a clean close.
- A malformed frame is answered with Close 1002 and gorilla's text, then the socket closes:

  | frame | text |
  | --- | --- |
  | not masked | `bad MASK` |
  | RSV1 set | `RSV1 set` |
  | reserved opcode N (3-7, 11-15) | `bad opcode N` |
  | control frame longer than 125 bytes | `len > 125 for control` |
  | control frame without FIN | `FIN not set on control` |
  | continuation with nothing to continue | `continuation after FIN` |
  | a new text or binary frame inside a fragmented message | `data before FIN` |

- The 32768-byte read limit counts the fragments of one message together (1009).
- These closes are written with gorilla's own control deadline of 1 s, not the 10 s write deadline.
- tungstenite is reached only through axum, so `hub::conn::read_failure` maps its error texts (tungstenite 0.29) to gorilla's. A tungstenite upgrade has to keep `hub::conn::tests::read_failures_get_gorillas_answer` and the `frames` section of `ws.mjs` passing.

### Frames

- After registering, a human gets `ready`, then `voice_states_sync`. `ready` contains the same fields as Go's:
  - `servers`: id, name, icon_url;
  - the muted lists;
  - `pref_status`;
  - the visible online users;
  - `durable_channel_sends`;
  - the two epochs.
- Frames sent to a single connection carry no `seq`. Broadcasts take a global `seq`.
- Bots only read and only receive `BotReadableOps`. Their only inbound op is `heartbeat`.

### Inbound ops

`heartbeat`, `presence_update` (manual or `is_auto`, invisible as `offline`), `typing` and `dm_typing_start` are handled as in Go:
- `typing` goes to the other online readers of the channel, and only if the sender may read it. A permission lookup that fails drops the event and logs what Go logs (component `server`, `area=typing`): `typing bulk permission resolve failed` with `channel_id` and `err`, or, for a sender who is not in the bulk answer, `typing sender permission resolve failed` with `channel_id`, `user_id` and `err`.
- `dm_typing_start` goes to the other DM member.

The voice ops go to the voice module (`parity-notes/voice.md`). The P2P and game-activity ops are known, rate-limited and dropped; those domains are not ported.

### Presence

- The first connection writes `status` and broadcasts `presence_update` to everyone.
- The last disconnect writes `offline` after an 8 s debounce, with generation checks and a compensating online write on a reconnect race.
- Several connections of one user aggregate by priority: online, then idle, then dnd, then offline.
- The SQL matches Go's: `account_lifecycle` guards and `last_seen_at`.

## Publication API (`crate::hub::publish`)

Other domains call these free functions. Each one is Go's hub method of the same meaning.

- `Frame { dm_sequence, event_id, channel_sequence, op, data, seq, server_id }` is `ws.Event`.
  - `data` is the JSON of `Data`; `""` leaves `d` out, like a nil `Data`.
  - `to_json` marshals with Go's field order and omitempty.
- `to_all(frame)` / `to_all_except(user, frame)` are BroadcastToAll and BroadcastToAllExcept.
- `to_user(user, frame)` / `to_users(&[user], frame)` are BroadcastToUser and BroadcastToUsers. An empty list takes no seq.
- `to_server(server, frame)` / `to_server_except(server, user, frame)` are BroadcastToServer and its Except variant. They set `server_id`.
- `online_user_ids()`, `visible_online_user_ids()`, `online_user_ids_for_server(server)`, `is_visible_online(user)`, `is_invisible(user)` and `set_invisible(user, bool)` are the online queries and invisibility.
- `disconnect_user(user)` / `disconnect_session(user, session)` are DisconnectUser and DisconnectSession.
- `add_client_server_id` / `remove_client_server_id` are the server index.
- `update_user_info(user, username, display_name, avatar_url)` is UpdateUserInfo.
- `channel_readers(pool, channel)` is allowedViewers: the online users who may read the channel. A lookup failure returns `None`.
- `in_server_order(server, job)` runs a job behind the server's pending broadcast jobs. It matches the ordered dispatch of Go's broadcastVisibleChannel.

The `Hub` seam methods that the servers, social and users domains already call (`to_server`, `channel_to_viewers`, `member_joined`, `membership_added`/`removed`, `to_user`, `profile_updated`) now deliver. The voice seams call the voice module (`parity-notes/voice.md`); the game-activity seams stay no-ops.

## Known differences

- `audit_event` is not broadcast. `audit.rs::persist` (around line 197) still ends with the comment that nobody can be online. Go sends `audit_event` to the online server members whose permissions pass `canViewAudit` (Admin, KickMembers, BanMembers, MuteMembers or DeafenMembers). This is the only difference `ws.mjs` shows; see the HUB TODO below.
- `app_logs` rows (`hub.logEvent`) are not written.
- The presence dispatcher is an ordered per-user task chain. Go uses 8 workers with a 256-ticket queue. The order per user is the same.
- The online-friend notifier (inbox notifications when a friend comes online) is not ported.
- P2P and game activity are not ported, and their ops are dropped. Voice is ported (`parity-notes/voice.md`); `voice_states_sync` carries the live states.
- `profile_audience_invalidated` is not sent.
- Permissions for `channel_to_viewers` and `channel_readers` are resolved fresh for each user. Go uses a cached bulk resolver. The audience is the same.

### Close frames and malformed frames that cannot match

axum's `WebSocket` hands over whole messages and tungstenite decides what it writes back. `HICHAT_WS_KNOWN_DIFFERENCES=1 node contract/parity/ws.mjs …` adds a `knownDifferences` section that shows each of these on both servers. HiChat's own client sends none of them; a browser cannot send most of them.

| the client sends | Go (gorilla) | Rust (tungstenite) |
| --- | --- | --- |
| Close with a reason, e.g. 1000 `bye` | echoes 1000 with no text | echoes 1000 `bye` |
| Close with a code that may not be sent (below 1000, 1004-1006, 1014-2999, above 4999) | Close 1002 `bad close code N` | Close 1002 `Protocol violation` |
| Close whose reason is not UTF-8 | Close 1002 `invalid utf8 payload in close frame` | closes the socket without a Close frame |
| a frame with RSV2 or RSV3 | Close 1002 `RSV2 set` / `RSV3 set` | Close 1002 `RSV1 set` (tungstenite does not say which bit) |
| a frame with several violations, e.g. RSV1 and no mask | one Close 1002 naming all of them (`RSV1 set, bad MASK`) | Close 1002 naming the first one tungstenite checks (`bad MASK`) |
| a control frame over 125 bytes and without FIN | `len > 125 for control, FIN not set on control` | `FIN not set on control` |
| only the two header bytes of a bad frame | Close 1002 at once | nothing until the payload arrives (or the 90 s read deadline): tungstenite checks the opcode after the header, the rest after the payload |
| a text message that is not UTF-8 | handled (`encoding/json` replaces the bytes) or logged and skipped; the connection stays | the connection closes without a Close frame |

The last row cannot be fixed without replacing axum's WebSocket with a hand-written frame reader: tungstenite validates text itself and has no switch for it. The same bytes in a binary message are handled alike on both servers. tungstenite gives one error for invalid UTF-8 in a text message and in a close reason, so the close-reason row stays silent too.

## HUB TODO (call sites outside the hub)

| file:line | event | audience (Go) |
| --- | --- | --- |
| `src/audit.rs:197` | `audit_event` (the entry with snapshots, id, created_at) | online server members passing `canViewAudit` |
| `src/social/mod.rs:355,384` | `notification_read` sent without `d` | the user; Go sends `{ids, all, …, unread_count, badge_unread_count}` |
| `src/social/mod.rs:376,378` | `dm_request_accept` sent without `d` | both members; Go sends the DM channel |
| `src/social/mod.rs:437,458` | `friend_remove` sent without `d` | the target; Go sends `{"user_id": …}` |
| `src/social/mod.rs:460,461` | `user_block` sent without `d` | blocker and target, with Go's payload |
| `src/social/mod.rs:488` | `user_unblock` sent without `d` | the blocker, with Go's payload |
| `src/users/mod.rs:196` | `preferences_changed` sent without `d` | the user; Go sends `{"user_id": …}` |
| `src/users/profile.rs:554` | `notification_create` sent without `d` | the friend; Go sends the notification |
| `src/auth/repo.rs:282` (revoke all), `auth/account.rs:156,174,192`, logout | `DisconnectUser` / `DisconnectSession` are not called | the user's sockets; today the 30 s ping revalidation closes them with 4001 |
| the admin and bot services (not ported) | `DisconnectUser` | — |

The module comments in `social/mod.rs`, `users/mod.rs`, `users/profile.rs` and `audit.rs` still say that the hub drops events. Those files belong to other domains and were left as they are.

## Left 501

Nothing for `/ws` or `/api/bot/gateway`.

## Shared files changed

- `Cargo.toml`: added the axum `ws` feature, and `Cargo.lock` with it. tokio-tungstenite and its dependencies came from the offline cache. No new direct crate.
- `main.rs`: added `hub::init(pool)`, the queue waker (subscribing the delivery wake, started with the pool's connect options), and `hub::shutdown()` after serve.
- `handlers/mod.rs`: added two `map.insert` lines.
- `web.rs` (outside the brief's allowance, which covers only an App/Domains field): two early returns for a 101 response, so it skips the security headers and request id in `entry` and the CORS merge in `dispatch`. Go hijacks the connection and gorilla writes the 101 itself. `ws.mjs` shows no extra headers on the 101 from either server.
- `auth/ws_ticket.rs`: removed the `dead_code` expectation on `consume`.
- `messages/delivery.rs`: `publish` delivers to the viewers, narrowed to the recipient.
