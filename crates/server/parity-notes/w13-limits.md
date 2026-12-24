# Wave 13: every time limit, Go next to Rust

Branch `server/w13-limits`, from `b8b9daf7`. `w13-pg-pem.md` left open whether
another place in Rust lacks a limit Go has. This compares them one by one:
every `context.WithTimeout` and `WithDeadline`, client timeout, timer, ticker,
retry delay and socket deadline in the non-test Go code. The list comes from

    grep -rnE "WithTimeout|WithDeadline|time\.(AfterFunc|NewTimer|NewTicker|After|Tick|Sleep)\(|Set(Read|Write)?Deadline|[A-Za-z]*Timeout:|Timeout\s*=|WaitDelay" --include=*.go .

in `server/`, plus the callers of `BroadcastContext`. The comparison is by
reading; what was run is at the end. Rust sites are names, which outlive line
numbers. "Fixed" is a difference this branch removed.

## What was fixed

| Go | Covers | Rust before | Seen when the database or LiveKit stalls |
| --- | --- | --- | --- |
| `services/cosmetic_service.go:222,285`, 5 s | the whole broadcast of a cosmetics change | none, on the request's connection | the request hung after its commit |
| `services/pin_service.go:56`, 5 s | the listeners of a pin or unpin | the same | the same |
| `services/friendship_service.go:239`, 3 s | the mail of a friend request or its acceptance | the same | the same |
| `services/dm_message.go:394`, 3 s | the unread-DM mail | 3 s, on the request's connection | the next statement waited on for the one that was cut off |
| `voice_callback_wiring.go:47,55,63`, 5 s | one whole voice moderation event | 5 s for each read, up to four | a move answered after 20 s |
| `services/voice_lifecycle.go:267,286`, 10 s | one removal: two look-ups and the LiveKit call | none for the look-ups; ten seconds for the call alone | the removal, and the stop that waits for it, hung |
| `services/voice_lifecycle.go:551`, 10 s | the look-ups before a server mute | none | the unmute never started |
| `auth_session_touch_writer.go:17`, 5 s a write, off the request | a session's last-active time | inside the request, no limit | a locked session row hung every request of that session |
| `services/channel_delivery.go:135`, 10 s | the recovery the start waits for | none | the start hung |
| `database/database.go:100`, 90 s | connect, version and migrations | the migrations only | the start hung on a server that logs in and then says nothing |
| `database/singleton.go:133`, 5 s | the reclaim of a stale owner, inside the acquire context | a plain 5 s | the wait for the ownership overran by up to 5 s |
| `handlers/image_gif.go:44`, 10 s | the wait for the animated slot and the frames | the wait only | a GIF that takes longer was accepted; Go says 503 |
| `services/audit_log_service.go:30`, 5 s from the stop | the entry being written and the backlog | the backlog, from when the entry ended | the stop hung |
| `services/app_log_service.go:322,371,392` | 2 s a write, also while stopping; 5 s from the stop; a purge ends with the stop | up to 5 s for one write; the stop waited for the purge | a stop up to 4 s later; a purge that ran out was not logged |
| `services/dm_upload_cleanup.go:32`, 30 s | one pass | the limit was there, silent | no "DM staging cleanup failed" record |
| tickers of `voice_usage_delivery`, `voice_maintenance` (orphans), `channel_delivery`, `dm_delivery`, `app_log_service` | | tokio fires every tick a slow pass missed; `time.Ticker` keeps one | after a stall, a burst of passes |

Where the work follows a commit in a request, the request now gives its
connection back first and the work takes one from the pool, as in Go. Cutting a
statement off on a held connection frees nobody: the next statement on it waits
for the old answer. That second connection can fail too, and what is stored
then stays the answer: a friend request still answers and sends its event, a
direct message still answers, a role change answers with the profile redacted.
Go treats each of these steps as best effort. Only a join ends with `failed to
get server`, as in Go.

**A statement cut off by a plain timeout** (`db::within`, `tokio::time::timeout`,
a request that was dropped). sqlx takes the connection back and waits, without
a limit, for the abandoned statement; with a locked table each such statement
took a place in the pool until the lock was gone. The patched pool now waits
one second (`RETURN_LIMIT`, `vendor/README.md`), gives the place up and hands
the connection to `export/pgcancel.rs`, which cancels the statement on the
server and closes it, as pgx's asyncClose does. This is in the pool and not at
the call sites, so no place can be forgotten. A statement that fails by itself
within that second leaves a connection the pool closes; every close that holds
a place has a limit too (one second for a broken connection, else five), since
over TLS it could wait for a server that has nothing more to say.

The cancel names the backend by its id and its start time, so that it cannot
hit another session that has the id after a restart of the server.

The voice access recheck reads the permissions of a channel in three
statements whatever the number of its sessions (`bulk_perms`, Go's
`ResolveChannelPermissionsBulkFresh`). One by one, a full channel on a slow
link ran out of the five seconds, and then nobody was removed. It has a
connection of its own; its callers give theirs back first.

The session writer is `src/auth/touch.rs`: one pending touch per session, 1024
at most, dropped ones counted and reported once a minute, five seconds for the
stop. As in Go the answer already shows the new time, and other devices' rows
may lag by as long as their touch waits. `revoke_others` still writes inside
its transaction, as Go's does.

A pool wait that ran out is now logged as `context deadline exceeded`
(`logx::db_err_text`), as in Go. It was sqlx's own sentence.

## Different, left

| Go | Rust | Consequence |
| --- | --- | --- |
| `audit_log_service.go` cancels the entry it is writing when the stop comes, and loses it | it may finish inside the five seconds | one entry more is kept |
| the 5 s of presence and typing callbacks (`init_callbacks.go`): the read in flight is logged as failed | the callback ends without a record (`hub/presence.rs`, `hub/inbound.rs`) | log only |
| the AFK sweep's 10 s (`voice_lifecycle.go:856`): the read in flight fails, the users found so far are still removed | the pass is dropped (`voice/lifecycle.rs`) | they are removed by the next pass, 30 s later |
| the 10 s of a server mute attempt (`voice_lifecycle.go:597`) are logged by the call in flight | dropped silently when muting; retried alike when unmuting | log only |
| pgx cancels a statement on the server and closes its connection the moment its limit passes | the same a second later where the limit is a plain timeout or the request was dropped (below); at once in the session writer and the workers (`export/pgcancel.rs`) | for that second the statement can still succeed although it was reported as failed, and it keeps its place in the pool |
| pgx keeps a connection whose answer is slow, and does not test one that is given back | one that takes more than a second to answer when it is given back is closed: a statement cut off and a slow link look the same (`RETURN_LIMIT`) | on a stalled link or an overloaded database, connections are closed that Go keeps. Each has its replacement, and a third for the cancel, for up to 15 s: up to three sessions for one place. Not capped: a cap would leave statements running |
| a CancelRequest needs no free session on the server | the cancel is a session (`export/pgcancel.rs`) | on a server that is full it is not sent; the process log then says `statement cut off but not cancelled on the server` with a category, and the statement runs until it ends by itself |
| the permission for a server mute or a disconnect is read holding `s.mu` (`voice_admin.go:51,831`) | read without the lock, then checked against the session, channel and generation; a target that moved is checked again in the new channel (`lock_permitted`) | none: the same answers, inside the same five seconds |
| `queue_wake.go`: a lost LISTEN connection is opened again after the back-off, 1 s doubling to 32 s | sqlx opens it at once, then the same back-off (`hub/waker.rs`) | a little sooner |
| the pool wait: the request's context | 30 s (`WAIT_LIMIT`; `w13-pg-pem.md`) | |
| no limit on the Hetzner request; the server's 15 s write deadline makes a later answer unsendable | 15 s (`HETZNER_LIMIT`, `admin/livekit.rs`) | none |
| `db.Close` at the end of the stop has none | 10 s (`close_pool`, `main.rs`) | the process ends |
| memory sweeps of the caches and rate limiters: 30 s, 60 s or the cache's own interval (`pkg/cache`, `pkg/ratelimit`) | 60 s and 300 s (`permcache.rs`, `ratelimit.rs`) | memory only: an entry's age is checked when it is read |

## The same

| Go | Value | Rust |
| --- | --- | --- |
| `main.go:464-466` | read 15 s, write 15 s, idle 60 s | `linger.rs` |
| `maintenance_mode.go:25` | header 5 s, idle 60 s | `linger.rs` |
| `main.go:501` | 3 min for the running export | `main.rs` |
| `main.go:524` | 5 s for requests in flight | `main.rs` |
| `main.go:94`, `database/singleton.go:21,97,108,177,187` | owner wait 3 min (30 at most), retry 5 s, look-up 2 s, probe 1 s and 5 s, idle session 30 s | `owner.rs` |
| `database/postgres.go:70`, `postgres_connect_error.go:20` | connect 10 s; retries after 500 ms and 1 s | `db.rs` |
| `health.go` | probe 2 s, every 30 s; insert and purge 2 s, every minute | `state.rs`, `ops/runtime_stats.rs`, `main.rs` |
| `maintenance.go:170,175` | hourly, 1 min a pass | `maintenance.rs` |
| `presence_debounce.go:90` | 8 s | `hub/presence.rs` |
| `voice_activity_writer.go` | 5 s a write and for the stop, report every minute | `voice/ops.rs` |
| `voice_authorizer.go:50` | 5 s, apart from the event's own | `voice/ops.rs`, `authorized` |
| `game_activity_callback_wiring.go`, `game_join_offer_adapter.go:29`, `services/game_activity_service.go:113,508` | 5 s; worker every 10 s | `game/` |
| `init_callbacks.go`, `services/entrance_service.go:399` | 5 s each | `hub/`, `media/` |
| `ws/client.go`, `ws/client_dispatch.go`, `ws/handler.go:634` | write 10 s, pong 90 s, ping 30 s; session check and voice sync 5 s | `hub/` |
| `handlers/message.go:330,352` | 5 s | `messages/service.rs`, `PERSIST_TIMEOUT` |
| `services/channel_delivery.go:150-237` | poll 500 ms to 2 s, 10 s a pass, sweeps 10 s and 5 min; heartbeat 10 s, 5 s each | `messages/delivery.rs`, `messages/service.rs` |
| `services/message_service.go:423` | 5 s | `messages/delivery.rs` |
| `services/channel_message_notification_worker.go:121,131` | 15 s a batch | `messages/notify_worker.rs` |
| `services/dm_delivery.go:53-134` | start 10 s, 10 s a pass, sweeps 30 s and 5 min | `dms/delivery.rs` |
| `services/dm_upload_service.go:148`, `dm_upload_cleanup.go:29` | 5 s; hourly | `dms/uploads.rs`, `dms/cleanup.rs` |
| `services/dm_message.go:450` | 5 s, but the work is already done by then | `dms/service.rs`, `finalize` |
| `services/reminder_service.go:195,212` | every 15 s, 10 s each | `msgextras/reminders.rs` |
| `services/link_preview_service.go` | client 8 s, dial 5 s, shared fetch 10 s, cache read and write 1 s | `msgextras/preview.rs`, `msgextras/fetch.rs` |
| `services/email_delivery.go`, `pkg/email/email.go:66` | every minute, 45 s a batch, 10 s a mail; client 1 min | `email/delivery.rs`, `email/resend.rs` |
| `services/friend_anniversary_worker.go`, `server_event_worker.go` | 15 min and 15 s; 10 s a pass | `email/anniversary.rs`, `notifications/server_events.rs` |
| `services/online_friend_notifier.go:123`, `stream_start_notifier.go:17` | 5 s; 15 s | `notifications/` |
| `services/account_asset_cleanup.go:57,63` | every minute, 30 s a pass | `uploads/cleanup.rs` |
| `services/p2p_call_service.go:49,493` | ring 30 s; 3 s | `p2p` |
| `services/voice_admin.go:653` | 750 ms for a new read of the target, inside the event's 5 s | `voice/state.rs`, `move_user` |
| `services/voice_lifecycle.go:410,597,610,621,774` | departed 10 s; attempts 10 s, after 1, 2 and 4 s; join check 3 s | `voice/lifecycle.rs` |
| `services/voice_maintenance.go:38`, `voice_state.go:622` | 5 s and 30 s; credit 10 s | `voice/lifecycle.rs` |
| `services/voice_state_fanout.go:277`, `voice_stream_verifier.go:17` | 5 s; 5 s | `voice/fanout.rs`, `voice/` |
| `services/voice_usage_delivery.go:33` | every second, 10 s a pass | `media/voice_usage.rs` |
| `services/metrics_collector.go`, `livekit_admin_service.go:93` | 60 s a pass, client 10 s; 5 s | `voice/collector.rs`, `voice/metrics.rs` |
| `services/backup_service.go:184,192`, `backup_service_rotation.go:257` | first after 5 min; 60 min a sync | `ops/backup.rs` |
| `repository/sqlite_data_export_archive.go` | 15 min an export, lease renewed every 40 s, clean-ups 5 s, poll 30 s | `export/archive.rs`, `export/mod.rs` |
| `handlers/diagnostics.go:32`, `handlers/gif.go:33` | 60 s; 10 s | `ops/`, `uploads/klipy.rs` |

## Music: listed only

`src/music/` belongs to another branch. The values read alike; whether each
covers the same work was not compared here.

| Go | Value | Rust |
| --- | --- | --- |
| `handlers/music.go:103,193`, `music_control.go:126` | write deadline 25 s (search), 45 s | `handlers.rs` |
| `services/music_bot_service.go:64` and its users (`music_access_scope.go`, `music_audience.go`, `music_requester_privacy.go`) | 5 s | `service.rs`, `SESSION_REPO_TIMEOUT` |
| `music_bot_service.go:44,1045,1060` | idle leave 5 min; reconnect at 0, 500 ms, 1 s, 2 s with 12 s each | `service.rs` |
| `music_bot_metadata.go:163,344` | metadata 30 s, search 20 s | `metadata.rs` |
| `music_bot_pipeline.go:78,147,150,158,162,478` | join 10 s; stall 45 s, looked at every 5 s; reap 3 s; pipes 5 s; address check 5 s | `lk/engine.rs`, `pipeline.rs`, `service.rs` |

## Not ported

SQLite only: `database/retry.go`, and the limits for snapshot, restore,
integrity check and pruning in `services/backup_service_*.go`. Run by hand:
`cmd/`, `database/thread_channel_migration_remote.go`. The separate music
worker, which stays a Go program: `musicworker/worker.go`, `musicjs/`,
`services/music_worker_runner.go`. (The server's side of it, and the limits
there, came later: `music.md`.)
`services/auth_maintenance.go` (hourly) starts nothing in Go either: sessions
are kept in the database (`auth_service.go:312`). Of the stop:
`logx.Flush` (Sentry) and `main.go:556` (a last backup, SQLite). Idle timers of
Go's worker goroutines (`ws/hub_presence_callbacks.go:158`,
`voice_state_fanout.go:148`) have nothing to do in Rust. `testutil/` is for
tests.

## Checked

Unit tests with a database that takes the login and never answers, on a clock
that moves by itself: opening, the ownership reclaim, the channel recovery, the
listeners of a pin, a cosmetics broadcast, the mails, a removal and a mute, the
session writer, the stop of the audit and of the application log. The animated
image has a test with a deadline already past. With `HICHAT_E2E_POSTGRES_DSN`
set, against PostgreSQL 18: cut statements and a locked `app_logs` leave the
pool whole and nothing on the server; a cancel spares a backend with the same
id; three statements for a channel of 41; a target that moves while its
permission is read, for a deafen and a disconnect; a recheck in a pool of one.
Without it those pass unrun: `.github/workflows/rust-server.yml` starts
PostgreSQL with `scripts/start-e2e-postgres.sh` and fails when the variable is
missing. The missed ticks and the two new
log records have none. The stalls themselves were not replayed on the Go
server.
