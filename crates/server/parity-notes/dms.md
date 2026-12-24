# DMs (one-to-one): parity notes

Module: `crates/server/src/dms/` (`mod.rs` types and JSON, `repo.rs` SQL,
`service.rs`, `settings.rs`, `roster.rs`, `handlers.rs`, `delivery.rs`,
`cleanup.rs`). Script: `contract/parity/dms.mjs`.

## Ported

Handlers (routes_table.rs 108-135), all from handlers/dm.go,
dm_send_files.go (JSON path), dm_settings.go and dm_device_roster.go:

- `DM.ListChannels`, `DM.SendCapabilities`, `DM.CreateOrGetChannel`,
  `DM.GetOrCreateSelfChannel`, `DM.GetEvents`, `DM.AcceptRequest`,
  `DM.DeclineRequest`, `DM.GetMessages` (before / around / after),
  `DM.SendMessage`, `DM.SendIdempotentMessage`, `DM.EditMessage`,
  `DM.DeleteMessage`, `DM.ToggleReaction`, `DM.PinMessage`,
  `DM.UnpinMessage`, `DM.GetPinnedMessages`, `DM.SearchMessages`,
  `DM.ToggleE2EE`, `DM.MarkRead`, `DM.MarkUnread`
- `DMSettings.GetSettings`, `HideDM`, `UnhideDM`, `PinConversation`,
  `UnpinConversation`, `MuteDM`, `UnmuteDM`
- `DMDeviceRoster.Get` (Cache-Control: no-store on every answer). The device
  list comes from the shared `devices::read_roster` (multipart-sends.md).

Service rules mirrored: the privacy gates (blocks, friends, friends_only,
message_request transition, shared-server DM preferences via
`RepositoryServerDMPolicy.CanCreate`, platform-admin bypass), the in-tx
re-checks (channel lock, pending re-read, preferences row lock), send
receipts (`dm_send_receipts`, replay / conflict / edited / unavailable /
scope mismatch, request hash = sha256 of Go's json.Marshal), game-identity
grants (authorizeGameMessage, requireGameEncryptedPayload), the incoming-DM
and dm_request inbox rows, the reaction inbox row (reactionMode), the
delayed unread-DM e-mail job (category communication), auto-unhide on a new
message, read / unread watermarks and MarkDMMessagesRead, the atomic decline
(with file removal) and delete (read-state fix-up, saved messages, files,
notification rows).

Background jobs (main.go starts exactly these for one-to-one DMs):

- `StartDMDelivery`: the startup recovery (fatal "failed to initialize DM
  outbox" on failure), then the worker: tick of up to 64 claims in 10 s,
  idle poll 500 ms to 2 s, 30-second preparation recovery, 5-minute
  retention; claim / retry / acknowledge SQL as Go; payload hydration per op
  (shared with the replay).
- `StartDMUploadCleanup`: at startup, then hourly, 30 s per run; removes
  `dmstage_<16 hex>_*` files older than a day that no `dm_attachments` row
  names.

## Parity

`node contract/parity/dms.mjs <exe> <port>` against Go and Rust, then diff:
identical. The run covers every handler above, the outbox rows the worker
publishes, the frames each participant's socket receives (wave 2), the event
replay, the stored rows (messages, receipts, reads, reactions, notifications,
e-mail jobs, settings), the startup recovery and the staged-upload cleanup.
Multipart sends are covered by `multipart-sends.mjs` (see
multipart-sends.md).

## Known differences

- None left in this domain. `UPLOAD_MAX_SIZE` that does not parse is now
  fatal at startup on both servers (`media/limits.rs`, voice-gaps.md);
  SendCapabilities `max_upload_file_bytes` reads the same value.
- Group DMs and `Device.*` are other domains (groups-devices.md);
  attachment staging is in `dms/uploads.rs` (multipart-sends.md).

## Hub delivery

All done (wave 2): the worker publishes every outbox event as
`{event_id:"dm:<id>", dm_sequence, op, d}` to its recipient, else to both
participants; dm_channel_create, dm_request_accept / decline,
dm_settings_update and notification_read go out directly as Go sends them.
No `HUB:` TODO is left.
