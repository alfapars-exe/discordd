# Multipart sends and hub delivery (messages, DMs, group DMs, devices)

Wave 2 of the hub work. Branch `server/w2-hub-msgs`.

## What is ported

- **Hub calls.** Every former `// HUB:` site in `messages/`, `msgextras/`,
  `dms/`, `groups/` and `devices/` now goes to `crate::hub`. Each call uses
  Go's op, payload, audience and order. The shared helpers are in
  `messages/hubcast.rs`:
  - `notification_create`, built from the inbox row the List query reads;
  - `notification_read`;
  - the inbox refresh.
- **Channel `Message.Create` with `multipart/form-data`:**
  - Validation, in Go's order:
    - the form fields;
    - the half-E2EE refusals;
    - the request hash, built from `json.Marshal(req)`, each file's
      `[name,size,type]` and the file's bytes.
  - Each file gets a `channel_attachment_jobs` slot, written in the create
    transaction.
  - The file is stored through `uploads::storage`, with a sniffed type (or
    the claimed type for E2EE).
  - The `attachments` row records `channel_file_index`.
  - Each slot settles (`AttachmentOutcome`), with the 10-second heartbeat
    running meanwhile. Then `CompleteChannelSend` runs.
  - The response is 201, or 207 `{message, upload_failures}` when some
    files failed.
- **DM sends** (`DM.SendMessage` and `DM.SendIdempotentMessage`), in
  `dms/uploads.rs`:
  - Files are staged as `dmstage_{hex}_{name}` with an exclusive create, a
    sync and a sha256 digest.
  - **Legacy send:** clears `client_message_id`, sends, then adds each file
    with its own `dm_attachments` row, with no `upload_index`. A failed row
    leaves the file to the aged cleanup, as in Go.
  - **Idempotent send:** refuses a file field other than `files`, then
    checks `GetMessages(..., 1)`, then stages the files. The manifest feeds
    `Validate` and the request hash. The rows, with `upload_index`, are
    committed with the message. Staged files that no row references are
    discarded after a successful send. A failed send leaves them in place,
    because its commit may have landed.
- **Group DM sends:**
  - Form fields: `ciphertext`, `sender_device_id` and `e2ee_metadata`
    (always set, even when empty), plus `client_request_id`, `key_epoch`
    and `reply_to_id`. `key_epoch` uses `strconv.ParseInt` with the error
    ignored, so it reads 0 on bad syntax and the clamped bound on overflow.
  - `groupSendRequestHash` adds each file's fingerprint
    (`Filename`, `Size`, `ContentType`, `Digest`).
  - `PrepareSend` receives the file count.
  - Upload (`groups/uploads.rs`):
    - the file is stored under its claimed type;
    - the file key index must be below 10;
    - for a tracked send, the row is written only while the operation is
      committed and the file's slot is free.
  - `CompleteSend` receives the failed indexes. Each failure is
    `{filename, error:"upload failed", file_key_index}`.
- **Shared limiter.** `limiters.DMMessage` is now one limiter,
  `groups.message_limiter`. 1:1 DM sends draw from it, and so do the group
  actions that Go limits with it.
- **DM roster.** It reuses `devices::read_roster` and `fields_json`.
- **DM delivery wake.** The DM delivery worker now subscribes to the queue
  waker's `dm_delivery_outbox` channel, as Go's `queueWake` does.

## Parity

Run each script against Go (9200) and Rust (9201), then diff:

- `multipart-sends.mjs` (new): channel, DM legacy, DM idempotent and group
  sends, the form limits, the shared limiter, the stored rows, the upload
  directory, and the frames each socket receives.
- `dms.mjs`, `groups.mjs`, `devices.mjs` and `messages-core2.mjs` now also
  open WebSockets (`wsclient.mjs`) and compare each recipient's frames per
  step.

`wsclient.mjs` normalises each frame as follows:
- it masks `seq`, the outbox numbering (`channel_sequence`, `dm_sequence`
  and the `event_id` digits), random ids and the random prefixes of disk
  names;
- times keep their zone and whether the fraction is Go-shaped.

## Known differences

- **Group notifications:** `DeliverCommittedGroupNotifications` publishes
  after its transaction commits. Go publishes just before the commit. The
  frames are the same.
- **Bad `UPLOAD_MAX_SIZE`:** closed. Go refuses to start when the value
  does not parse, and so does Rust since `media/limits.rs` (voice-gaps.md,
  `config-strict.mjs`). These sends read the limit from there.
