# Admin domain: parity notes

Branch `server/p2-admin`. The code is in `src/admin/`.

## Ported

### Gates (`web.rs`)
- `Gate::AuthAdmin` follows Go's AdminMiddleware:
  - no user gives 401 "user not found in context";
  - a user who is not an admin gives 403 "platform admin access required".
- Bot tokens (`hb_…`) follow Go's bot path in AuthMiddleware (`admin/bots.rs`):
  1. `validate_bot_token` runs ValidateBotToken's SQL and stamps `last_used_at`;
  2. the bot user is loaded;
  3. `is_bot` and not platform-banned are required;
  4. the password hash is cleared.
  - The errors are "invalid bot token", "bot user not found" and "account suspended".

### Handlers (Go names)
- `Stats.GetPublicStats`
- `AuditLog.ListServerAudit`
- `ClientLog.Log`
- `Admin.ListAppLogs`, `Admin.AppLogHealth`, `Admin.ClearAppLogs`
- `Report.CreateReport` (JSON body), `Admin.ListReports`, `Admin.UpdateReportStatus`
- `Badge.ListBadges`, `CreateBadge`, `UpdateBadge`, `DeleteBadge`, `AssignBadge`, `UnassignBadge`, `GetUserBadges`
- `Admin.ListUsers`, `Admin.ListServers`, `Admin.PlatformBanUser`, `Admin.PlatformUnbanUser`, `Admin.SetUserPlatformAdmin`
- `Admin.ListLiveKitInstances`, `Admin.GetLiveKitInstance`, `Admin.DeleteLiveKitInstance` (including the `migrate_to` move), `Admin.MigrateServerInstance`
- `Feedback.CreateTicket`, `ListMyTickets`, `GetTicket`, `AddReply`, `DeleteTicket`, `AdminListTickets`, `AdminGetTicket`, `AdminReply`, `AdminUpdateStatus`, all with JSON bodies. They share limiters.Feedback (2 a minute, then a 30 s cooldown), which the main sweep cleans up. Deleting a ticket removes its attachment files from the upload dir.
- `Message.DeliveryHealth` was already written. It is now reachable through the admin gate and covered by `admin.mjs`.

### Background jobs
- The app log service (`admin/applog.rs`) mirrors `services/app_log_service.go`:
  - two queues: 512 for errors and 256 for the rest;
  - batches of 64, flushed every second, with grouping into `occurrence_count`;
  - metadata trimmed to fit 8 KiB;
  - the hourly 7-day purge, also run at start;
  - the per-minute drop watchdog;
  - health counters;
  - a 5 s drain on shutdown.
- The client log limiter (`admin/clientlog.rs`):
  - per user, a burst of 10 at 1 token per 2 s, plus an error reserve of 5 at 1 per 5 s;
  - idle buckets are purged after 10 minutes, with at most 10000 buckets.

## Parity scripts (diff: identical)

| Script | What it covers |
| --- | --- |
| `contract/parity/admin.mjs` | gates; bot tokens (valid, revoked, banned bot, unknown, prefix only, and the `last_used_at` row); delivery health; stats; audit list (permissions, limit, before, before_id, snapshots); client log validation, limiter burst, stored rows, redaction and metadata; admin logs filters, paging, dates, health and clear; report validation, sources, duplicates, list, paging, attachments and status |
| `contract/parity/admin-badges-users.mjs` | badge CRUD, validation, assign (including the limit of 3), unassign and user badges; admin users and servers lists (counts, storage_mb as floats, last activity); ban, unban and set-admin with every error path and the resulting rows; LiveKit list, get, migrate (same instance, missing target, at capacity) and delete (self-hosted, `migrate_to` checks, the move itself) with the resulting counts |
| `contract/parity/admin-feedback.mjs` | ticket and reply validation, the shared limiter, ownership, ticket detail with replies and attachments, lists, filters and paging, status, delete |
| `contract/parity/path-ids.mjs` | covers the new routes too. Identical except one line: `Feedback.AddReply` reaches the feedback limiter, and Go reported "31 second(s)" where Rust reported "30" (the Windows clock difference below). I did not change this shared script. |

## Known differences
- **The bot gate's last two errors cannot be reached.** Go's token SQL already drops tokens of banned users and of users who are no longer bots. So "bot user not found" and "account suspended" can only come back through a race. A test of a token whose user stopped being a bot gets "invalid bot token" from both servers.
- **Feedback cooldown on Windows.** Go's coarse Windows clock can report a fresh 30 s cooldown as 31 s. `admin-feedback.mjs` normalizes this, as other scripts do (see PARITY.md).
- **Go's slog sink.** Ported later (`logging.md`): warn and error records are copied into `app_logs` as in Go. The scripts of this note still compare only the client rows, and `tables()` leaves `app_logs` out.
- **Metadata trim ties.** When two metadata values have the same longest length, Go drops one at random (map order). Rust drops the first by key order.
- **Caches.** Rust has Go's 30 s user cache and 5 s permission cache now, with the same invalidation on ban, unban, set-admin and hard delete (`perf.md`). A flag set directly in SQL takes up to 30 s to apply on both servers.
- **Voice state in the admin lists.** Go raises `last_activity` to "now" in ListUsers and ListServers for users and servers that are in a voice call (`livekit_admin_service.go`). Rust has voice state now (`voice.md`), but the two lists in `admin/users.rs` do not read it: they return the stored value.
- **Ban side effects.**
  - The voice disconnect is done: `hub::publish::disconnect_user` also disconnects the user's voice session, as Go pairs `voiceKit.DisconnectUser` with `hub.DisconnectUser` (`voice.md`).
  - The ban notice e-mail is not sent. Go sends it when a reason is given, the user has an address and a sender is configured. `send_platform_ban` exists in `email/mod.rs`, but `admin/users.rs` does not call it.

## Hub calls
Done (`hub-rest.md`): `badge_assign` and `badge_unassign` go to every client, and a platform ban closes the banned user's sockets.

## Still 501
- Multipart `Feedback.CreateTicket`, `AddReply` and `AdminReply`. The first two answer 501 after the limiter check, which matches Go's order. JSON bodies are ported.
- `Report.CreateReport` with a multipart body.
- `Report.CreateReport` with a source of kind `dm` or `group` ("private message reports").

## Ported since this note was written
- `Badge.UploadBadgeIcon`, `Admin.HardDeleteUser`, `Admin.AdminDeleteServer`, `Diagnostics.Report`, `SpamInbox.*`, `Auth.RemoveApplication` and the bot account routes: `w2-misc.md`.
- The application registry and game grants (the other `d.botHandler.*` routes): `w3-bots.md`.
- The LiveKit admin routes (create, update, quota settings and report, metrics, history, time series): `voice.md`.

## Background jobs not ported
- The runtime stats logger and the telemetry rollup. Go records process numbers (goroutines, heap, database pool stats), hub stats and an HTTP stats aggregator that RequestLogger feeds. Porting it means changes to hub.rs and to the request path in web.rs.
- The backup service. Without `HF_TOKEN` it only logs "disabled". With it, it runs the `hf` CLI to upload to a Hugging Face bucket, which is an external call. On PostgreSQL the database snapshot is always skipped ("remote DSN, upstream is already persistent", `backup_service_snapshot.go`); only the SQLite path runs `sqlite3 VACUUM INTO`. So on PostgreSQL the job at most uploads the uploads directory.

## Changes to shared files
- **The gate applies before the handler.** Every AuthAdmin route answers 401 or 403 to non-admins first. `admin.mjs` checks this on an `EmailCampaign` route (`campaignMember`), which was unported at the time and is ported now (`w2-misc.md`).
- **`web.rs`:**
  - one `admin` field in both `App` and `Domains`;
  - `error_ctx_500` is now `pub(crate)`;
  - the AuthAdmin gate now has its body;
  - the bot-token branch calls `require_bot`;
  - the local `BOT_TOKEN_PREFIX` constant moved to `admin::bots`.
- **`main.rs`:** `mod admin;`, construction of AppLog and Admin, `app_log.stop()` on shutdown, and `sweeper.admin.sweep()` in the periodic sweep.
- **`handlers/mod.rs`:** `map.insert` lines only.
- **`messages/mod.rs`:** `mod service` is now `pub(crate)`, so reports can use `Cursor`.
- **`messages/delivery.rs`:** `go_float` is now `pub(crate)`.
