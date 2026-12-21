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
  list is read directly from `user_devices` inside the module (the `Device.*`
  domain is another agent's).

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

`node contract/parity/dms.mjs <exe> <port>` against Go (9130) and Rust
(9131), then diff: identical except `sendMultipart` (Go 400 "bad request:
message content is required" for an empty form, Rust 501). The run covers
every handler above, the outbox rows the worker publishes, the event replay,
the stored rows (messages, receipts, reads, reactions, notifications, e-mail
jobs, settings), the startup recovery and the staged-upload cleanup.

## Known differences

- Multipart sends (`DM.SendMessage` / `DM.SendIdempotentMessage` with
  `multipart/form-data`) answer 501 "not implemented in the Rust server yet:
  multipart DM sends" after the DM and upload limiters (the shared
  `messages.upload_limiter`). Go parses the form. Needs the uploads domain.
  The script's `sendMultipart` is the only line of the diff.
- Go's queue waker (LISTEN on the DM delivery channel) is not ported (as in
  the channel port, messages/delivery.rs); the
  worker is woken by `finalize` after a send and otherwise by its idle poll.
- `UPLOAD_MAX_SIZE` that does not parse: Go refuses to start, Rust keeps the
  25 MiB default (SendCapabilities `max_upload_file_bytes`). It is shared
  config (config.go), left to the uploads port.
- Group DMs, `Device.*` and attachment staging are out of scope.

## HUB TODOs (no hub clients yet)

With the outbox (`deliveryDB` set) Go's service hub is `dmDurableHub`, which
drops the durable ops (dm_message_create / update / delete / pin / unpin,
dm_reaction_update, dm_channel_status_change, dm_read, dm_channel_update and
DM notification_create); those reach clients only through the delivery
worker. The remaining direct broadcasts and the worker's publish:

- `src/dms/delivery.rs:205` `publish`: every hydrated outbox event
  `{event_id:"dm:<id>", dm_sequence, op, d}` to its recipient, else to both
  participants.
- `src/dms/service.rs:402` `get_or_create`: dm_channel_create to the other user (the
  caller as other_user) and to the caller.
- `src/dms/service.rs:435` `self_channel`: dm_channel_create to the caller.
- `src/dms/service.rs:755` `unhide_for_new_message`: dm_settings_update
  `{dm_channel_id, action:"unhidden"}` to that user.
- `src/dms/service.rs:849` `mark_read`: notification_read (ids, counts) to the caller.
- `src/dms/service.rs:915,920` `accept`: dm_request_accept `{dm_channel_id}` to both;
  notification_read to the caller.
- `src/dms/service.rs:945,947` `decline`: dm_request_decline `{dm_channel_id}` to both;
  notification_read to the caller.
- `src/dms/settings.rs:56` `change_setting`: dm_settings_update `{dm_channel_id,
  action}` to the caller.
- Durable ops are marked where Go would have sent them (edit, delete,
  reactions, pin, unpin, E2EE toggle, read state).
