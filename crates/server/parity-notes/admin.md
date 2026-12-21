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
- **Go's slog sink.** Go stores its own warn and error log lines in `app_logs`; Rust does not. The scripts compare only the client rows, and `tables()` leaves `app_logs` out.
- **Metadata trim ties.** When two metadata values have the same longest length, Go drops one at random (map order). Rust drops the first by key order.
- **No caches in Rust.** Go caches users for 30 s and permissions for 5 s, so in Go a ban or an admin flag set directly in SQL takes up to 30 s to apply. Rust applies it at once. Routes that change these flags invalidate Go's cache, so they match.
- **Voice state.** Go raises `last_activity` to "now" in ListUsers and ListServers for users and servers that are in a voice call. Go keeps this voice state in memory, and the Rust server has no voice state yet.
- **Ban side effects.**
  - Go asks LiveKit to remove the banned user from voice rooms (`voiceKit.DisconnectUser`). Rust has no voice yet.
  - Go sends the ban notice email only when an email sender is set up. Rust has no email sender.

## HUB TODOs
| Spot | Event | Audience |
| --- | --- | --- |
| `src/admin/badges.rs:351` | `badge_assign` `{user_id, user_badge}` | every client (BroadcastToAll) |
| `src/admin/badges.rs:384` | `badge_unassign` `{user_id, badge_id}` | every client (BroadcastToAll) |
| `src/admin/users.rs:328` | hub.DisconnectUser (close every socket) | the banned user |

## Still 501
- **Uploads (multipart):**
  - `Badge.UploadBadgeIcon`;
  - multipart `Feedback.CreateTicket`, `AddReply` and `AdminReply`. These answer 501 after the limiter check, which matches Go's order;
  - `Diagnostics.Report`, which only accepts multipart and sends the file by SMTP;
  - `Report.CreateReport` with a multipart body;
  - report sources of kind `dm` or `group`, which need the DM and group repositories.
- **Admin, not ported:**
  - `Admin.HardDeleteUser` (a large cascade plus file removal);
  - `Admin.AdminDeleteServer` (the server delete cascade plus file removal).
- **LiveKit:**
  - Not ported for lack of time, though they need only the database: `Admin.CreateLiveKitInstance` and `UpdateLiveKitInstance` (AES-GCM sealing of the key and secret with the LiveKit encryption key, which `gocrypto::encrypt` already provides), `UpdateLiveKitQuotaSettings`, `GetLiveKitInstanceMetricsHistory` and `GetLiveKitInstanceMetricsTimeSeries`.
  - These need a live LiveKit: `Admin.GetLiveKitInstanceMetrics` (it fetches `/metrics`) and `Admin.GetLiveKitQuotaReport`.
- **Other handler groups:**
  - `SpamInbox.*`, which checks message sources across channels, DMs and groups. Not ported for lack of time; the channel source could reuse the reports lookup.
- **Bots:** `Auth.RemoveApplication` and every `d.botHandler.*` route (bot CRUD, tokens, installs, manifests, invocations, transfers, game grants). Only bot-token authentication is ported.
- **Background jobs:**
  - The runtime stats logger and the telemetry rollup. Go records process numbers (goroutines, heap, database pool stats), hub stats and an HTTP stats aggregator that RequestLogger feeds. Porting it means changes to hub.rs and to the request path in web.rs.
  - The backup service. Without `HF_TOKEN` it only logs "disabled". With it, it runs the `hf` CLI to upload to a Hugging Face bucket, which is an external call. On PostgreSQL the database snapshot is always skipped ("remote DSN, upstream is already persistent", `backup_service_snapshot.go`); only the SQLite path runs `sqlite3 VACUUM INTO`. So on PostgreSQL the job at most uploads the uploads directory.

## Changes to shared files
- **The gate now applies to unported routes.** Every unported AuthAdmin route, `EmailCampaign.*` included, now answers 401 or 403 to non-admins before it reaches the 501. `admin.mjs` checks this (`campaignMember`).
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
