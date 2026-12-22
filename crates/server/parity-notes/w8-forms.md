# Wave 8: multipart feedback and reports, DM and group report sources

Branch `server/w8-forms` (from `95968634`). Commits:

- `017bbfd5` server(rust): multipart forms keep Go's memory budget and end of input
- `a82751b5` server(rust): feedback tickets and replies accept multipart forms
- `97293500` server(rust): reports accept multipart evidence and DM and group sources
- `866817dd` parity: forms script for multipart feedback and reports, DM and group report sources
- (this notes commit)

Before this branch the four requests answered 501 in Rust
(`admin/feedback.rs` `multipart_501`, `admin/reports.rs` `NOT_PORTED`, both
removed).

## What was ported

| Go | Rust |
| --- | --- |
| `handlers/feedback.go:29` `CreateTicket`, multipart branch (`:48`–`:95`) | `admin/feedback.rs` `create`. Content type test is the byte prefix `multipart/`. The limiter runs first (429 before the body is read). `LimitedParseMultipartFormN(…, 5)` failure is 400 "invalid multipart form" (plain message, no code). `type`, `subject`, `content` come from the URL query first, then the form (`r.FormValue`). After the ticket row, each `files` part is uploaded; the 201 body carries `attachments` only when at least one was stored. |
| `handlers/feedback.go:141` `AddReply`, `:221` `AdminReply`, `:257` `parseAndCreateReply` | `admin/feedback.rs` `reply`, `add_reply`, `admin_reply`. Parse failure is `bad request: invalid multipart form` (BAD_REQUEST). Files are stored with the reply id. `AdminReply` has no limiter. |
| `services/feedback_upload_service.go:46` `Upload`, `services/report_upload_service.go:59` `sniffImageUpload`, `:72` `Upload`, `services/upload_file_writer.go` | `admin/forms.rs` `store_image` and the two `upload` functions. Order and texts as in Go: `file too large (max {n}MB)` when the part is over `UPLOAD_MAX_SIZE`; the first 512 bytes sniffed and normalized, only `image/jpeg`, `image/png`, `image/gif`, `image/webp` (the claimed `Content-Type` is never read): `only images are allowed (got: …)` / `only images are allowed for report evidence (got: …)`; disk name `{16 hex}_{SanitizeFilename(name)}` in `UPLOAD_DIR` through the safe join; `failed to create file: open {path}: {system text}`; `file_url` `/api/uploads/{disk name}`; the row (`feedback_attachments` with a UUID id, `report_attachments` with a 16-hex id). A file whose row cannot be written is removed. |
| The failed-upload log rows (`handlers/feedback.go:75`, `:86`, `:286`, `:296`) | `admin/feedback.rs` `upload_all`: app log, level `error`, category `feedback`, the user, no server, `failed to upload file {name} for ticket {id}: {error}` / `failed to upload reply attachment {name}: {error}`, through `app_log.log` with the request id. |
| `handlers/report.go:35` `CreateReport`, multipart branch (`:58`, `:90`) | `admin/reports.rs` `create`. Multipart is the prefix `multipart/form-data`; any other content type takes the JSON path. Parse failure is 400 "failed to parse multipart form". Fields: `reason`, `description`, `source_kind`, `source_server_id`, `source_channel_id`, `source_message_id`, `evidence_consent` (only the text `true`), `evidence_content` (set when not empty). Files that fail are skipped without a log row. `attachments` is always an array; an attachment's `created_at` is read back from the row. |
| `services/report_service.go:84` source kind `dm` (`dmService.GetMessagesAround(reporter, channel, message, 1)`) | `dms/report.rs` `Dms::report_source_author`: the reporter's membership of the DM, the anchor in that channel, the one-message window and its enrichment; anything else is `forbidden: message is unavailable`. |
| `services/report_service.go:90` source kind `group` (`IsMember`, `GetMessage`) | `groups/report.rs` `Groups::report_source_author`: membership, then the group's message; anything else is `forbidden: message is unavailable`. |
| `pkg/multipart.go:59` `LimitedParseMultipartFormN` over `mime/multipart.ReadForm` | `uploads/multipart.rs` (shared parser, see below). |

The author check (`reported user did not author this message`), the
pending-report check by message, the snapshot (`evidence_content`,
`evidence_shared`) and the `reports` row were already there for channel
sources and now run for `dm` and `group` too.

Go sends no WebSocket frame and no e-mail for a ticket, a reply or a
report (`handlers/feedback.go`, `handlers/report.go`,
`services/feedback_service.go` and `services/report_service.go` hold no hub
or mail call), so there is nothing to port there.

Serving the stored files was already ported (`uploads/access.rs`: a
feedback attachment for the ticket's owner or a platform admin, a report
attachment for the reporter or a platform admin). The script checks it.

### The shared multipart parser

`uploads/multipart.rs` is used by every multipart route. Three things moved
to Go's behaviour there, for all of them:

- **Memory budget.** `ReadForm` lets a form keep `maxMemory + 10 MiB` in
  memory: each part's name plus 200, each value's bytes, each file part's
  header size plus 300, and file bytes while they fit in `maxMemory` (past
  that Go writes the file to disk and it costs nothing). A form over the
  budget is refused. The header reader also takes Go's limits on lines,
  count and size.
- **End of input inside a header block.** Go ends the form there and keeps
  the parts read so far; Rust used to refuse the form.
- **Body over the cap.** `http.MaxBytesReader` hands out the bytes under
  the cap before it fails, so a form that finishes inside the cap parses
  even when more bytes follow. Rust now reads up to the cap and refuses
  only when the parser needs more.

`Form` also keeps the first value of a field as bytes when it is not UTF-8
(`value_bytes`), which the two handlers here need.

## How it was verified

`contract/parity/forms.mjs` (new), 166 requests on a fresh database with
`UPLOAD_DIR` in a temp folder and `UPLOAD_MAX_SIZE=65536`, then a restart
with 3 MiB. Go and Rust output is **byte-identical**. It covers:

- Tickets: no files, one to five files, six files, files under another
  field (counted, not stored), a file over the size limit, a body over the
  cap, each refused type (text, empty, SVG, HTML, PDF, BMP) with its app-log
  row, jpeg/png/gif/webp with a lying `Content-Type`.
- Ticket validation through the form: type (wrong case, missing, a secret
  that is redacted, bytes that are not UTF-8), subject and content length
  edges in characters, non-UTF-8 subject (500 from the database on both),
  repeated fields, the query string over the form, a bad query string.
- Content types: `multipart/mixed`, `multipart/related`, no boundary, wrong
  boundary, `Multipart/…`, quoted boundary, a JSON body sent as a form, an
  empty body, urlencoded, JSON as `text/plain`.
- Form shapes: LF-only lines, preamble and epilogue, quoted-printable, no
  final boundary, input ending in a header block, after a boundary and in
  part data, a malformed header, a part without a name, an empty file name.
- File names: Unicode, `..`, a path, bidi and zero-width characters, spaces,
  a control character, names Windows refuses (the `open …` failure is
  logged with the same text), a 300-character name, duplicates, bytes that
  are not UTF-8.
- Replies: the admin route (files, refused files, empty, missing and long
  content, six files, over the cap, wrong content types, query over form,
  missing ticket, non-admin, anonymous) and the user route (own ticket,
  someone else's, the limiter before the parse, six files).
- Read back: the owner's and the admin's ticket detail and lists, the
  `feedback_attachments` rows, each stored file's hash against what was
  sent, the directory listing, `/api/uploads/{name}` for the owner, an
  admin, another user and no user (status, headers, body hash), ticket
  deletion removing the ticket's and the replies' files.
- Reports through the form: every validation text, the content types that
  pick the form or the JSON path, six files, over the cap, files (stored,
  skipped, exact size limit), the query string over the form.
- Report sources: DM (not a member, unknown channel, unknown message, a
  message of another DM, a group id, wrong author, own message, non-UTF-8
  id, success, duplicate by message in both body forms, consented evidence
  with files, the other side reporting back) and group (not a member, a
  removed member, unknown group or message, a message of another group, a
  DM id, wrong author, success, duplicate, evidence, an author who left,
  another member), and a channel source through the form.
- What an admin reads back (`GET /api/admin/reports`), the status change
  and a new report after it, the `reports` and `report_attachments` rows,
  the stored files, serving to the reporter, an admin, the reported user,
  another user and no user. No app-log row is written for a skipped report
  file.
- The memory budget with 3 MiB files: a value that fits exactly and one
  byte over, a value after a file kept in memory and after a file that goes
  to disk, a file of exactly the limit and one byte over.
- Row counts of every table at the end.

Unit tests (`cargo test --release --offline`, 253 passed):
`uploads::multipart` (`memory_budget_is_gos`,
`input_that_ends_in_a_header_block_ends_the_form`,
`keeps_the_bytes_of_a_value_that_is_not_utf8`) and `admin::forms`
(`stores_only_sniffed_images`, `names_and_create_failures`,
`path_error_text`, `field_forms`).
`cargo clippy --release --offline --all-targets -- -D warnings`: clean.

Existing scripts rerun against both servers, because the parser is shared
or the handlers changed: `admin-feedback`, `admin`, `multipart-sends`,
`diagnostics`, `uploads-avatar`, `uploads-expressions`, `media-uploads`,
`dms`, `groups`, `uploads-serve`, `admin-badges-users`, `gate-body`,
`messages`, `messages-core2`, `admin-delete`, `hub-rest`,
`uploads-cleanup`, `applog-http`: identical. `path-ids`: identical apart
from the known 30-against-31-second cooldown text (two lines).

## What still differs, and why

- **Database error text in a log row.** If the attachment row cannot be
  written, the logged message ends with the driver's error text, which is
  sqlx's in Rust and pgx's in Go. The response is the same (the file is
  left out). Not reached by the script.
- **Field bytes that are not UTF-8.** Go sends the raw bytes to PostgreSQL,
  which refuses them; Rust sends a NUL in place of each such byte, which
  PostgreSQL refuses as well. Both answer 500 "internal server error" (in
  the script); only the server-side error text names a different byte. In
  an error message that echoes the value both print U+FFFD.
- **System error text outside Windows.** `failed to create file: open …:`
  ends with the system's text. On Windows both servers print the system
  message (identical in the script). On other systems Go prints the errno
  text in lower case; Rust takes std's text, drops ` (os error N)` and
  lowers the first letter, which matches for the common errors but was not
  run on Linux here.
- **`failed to save file` and `failed to finalize file`.** A write error
  mid-file is reported with Go's text; a close error cannot be observed in
  Rust, so the second text is never produced.
- **Large files stay in memory.** Go spools a file past `maxMemory` to a
  temp file; Rust holds the request body, at most the cap (five times
  `UPLOAD_MAX_SIZE` plus 1 MiB). Nothing differs on the wire.

## Lines that can be removed from the open list

From "Open differences", "Requests that answer 501" in `PARITY.md`:

```
- Feedback with a multipart body (`Feedback.CreateTicket`, `AddReply`,
  `AdminReply`). JSON bodies work. (`admin.md`)
- `Report.CreateReport` with a multipart body, and a report whose source
  kind is `dm` or `group`. (`admin.md`)
```

The matching rows of the 501 table further down in `PARITY.md`:

```
| Feedback create and replies with a multipart body | ticket or reply with attachments | 501 after the limiter | `parity-notes/admin.md` |
| `Report.CreateReport` with a multipart body | report with evidence files | 501 | `parity-notes/admin.md` |
| `Report.CreateReport` with source kind `dm` or `group` | report | 501 | `parity-notes/admin.md` |
```

And in `parity-notes/admin.md`, "Still 501":

```
  - multipart `Feedback.CreateTicket`, `AddReply` and `AdminReply`. These answer 501 after the limiter check, which matches Go's order;
  - `Report.CreateReport` with a multipart body;
  - report sources of kind `dm` or `group`, which need the DM and group repositories.
```

`forms.mjs` belongs in the script list of `PARITY.md`.
