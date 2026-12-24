# Wave 8: multipart feedback and reports, DM and group report sources

Branch `server/w8-forms` (from `95968634`). Commits:

- `017bbfd5` server(rust): multipart forms keep Go's memory budget and end of input
- `a82751b5` server(rust): feedback tickets and replies accept multipart forms
- `97293500` server(rust): reports accept multipart evidence and DM and group sources
- `866817dd` parity: forms script for multipart feedback and reports, DM and group report sources
- (this notes commit)

Review fixes on branch `server/w10-forms` (from `bbe653af`) are folded into
the text below: the parser reads the body as it arrives and spools large
files to a temp file, a stored file is tied to its row the moment the row
is written, the remaining log texts exist, and the script records the
connection's fate at the limit.

Before this branch the four requests answered 501 in Rust
(`admin/feedback.rs` `multipart_501`, `admin/reports.rs` `NOT_PORTED`, both
removed).

## What was ported

| Go | Rust |
| --- | --- |
| `handlers/feedback.go:29` `CreateTicket`, multipart branch (`:48`–`:95`) | `admin/feedback.rs` `create`. Content type test is the byte prefix `multipart/`. The limiter runs first (429 before the body is read). `LimitedParseMultipartFormN(…, 5)` failure is 400 "invalid multipart form" (plain message, no code). `type`, `subject`, `content` come from the URL query first, then the form (`r.FormValue`). After the ticket row, each `files` part is uploaded; the 201 body carries `attachments` only when at least one was stored. |
| `handlers/feedback.go:141` `AddReply`, `:221` `AdminReply`, `:257` `parseAndCreateReply` | `admin/feedback.rs` `reply`, `add_reply`, `admin_reply`. Parse failure is `bad request: invalid multipart form` (BAD_REQUEST). Files are stored with the reply id. `AdminReply` has no limiter. |
| `services/feedback_upload_service.go:46` `Upload`, `services/report_upload_service.go:59` `sniffImageUpload`, `:72` `Upload`, `services/upload_file_writer.go` | `admin/forms.rs` `store_image` and the two `upload` functions. Order and texts as in Go: `file too large (max {n}MB)` when the part is over `UPLOAD_MAX_SIZE`; the first 512 bytes sniffed and normalized, only `image/jpeg`, `image/png`, `image/gif`, `image/webp` (the claimed `Content-Type` is never read): `only images are allowed (got: …)` / `only images are allowed for report evidence (got: …)`; disk name `{16 hex}_{SanitizeFilename(name)}` in `UPLOAD_DIR` through the safe join; `failed to create file: open {path}: {system text}`; `file_url` `/api/uploads/{disk name}`; the row (`feedback_attachments` with a UUID id, `report_attachments` with a 16-hex id). The part is opened first (`fh.Open()`, the handler's own step) and copied from where the form left it (memory, or its section of the temp file) to the upload directory on the blocking pool, with `writeUploadFile`'s three texts: `failed to create file: open …`, `failed to save file: read|write …` (`short write` for io.ErrShortWrite), `failed to finalize file: close …`. The cleanup guard exists from the moment the file is created, before its first byte, and comes back with the result. `FileGuard::record` runs the insert: the file is kept the moment the insert succeeds (for a report, before `created_at` is read back) and removed when the insert fails or never finishes. |
| The failed-upload log rows (`handlers/feedback.go:75`, `:86`, `:286`, `:296`) | `admin/feedback.rs` `upload_all` and `failure_text`: app log, level `error`, category `feedback`, the user, no server, through `app_log.log` with the request id. All four texts: `failed to open uploaded file {name}: {error}` and `failed to open reply attachment {name}: {error}` (the part's temp file cannot be opened), `failed to upload file {name} for ticket {id}: {error}` and `failed to upload reply attachment {name}: {error}`. The error goes through the secret masking, the name does not, as in Go. |
| `handlers/report.go:35` `CreateReport`, multipart branch (`:58`, `:90`) | `admin/reports.rs` `create`. Multipart is the prefix `multipart/form-data`; any other content type takes the JSON path. Parse failure is 400 "failed to parse multipart form". Fields: `reason`, `description`, `source_kind`, `source_server_id`, `source_channel_id`, `source_message_id`, `evidence_consent` (only the text `true`), `evidence_content` (set when not empty). Files that fail are skipped without a log row. `attachments` is always an array; an attachment's `created_at` is read back from the row. |
| `services/report_service.go:84` source kind `dm` (`dmService.GetMessagesAround(reporter, channel, message, 1)`) | `dms/report.rs` `Dms::report_source_author`: the reporter's membership of the DM, the anchor in that channel, the one-message window and its enrichment; anything else is `forbidden: message is unavailable`. |
| `services/report_service.go:90` source kind `group` (`IsMember`, `GetMessage`) | `groups/report.rs` `Groups::report_source_author`: membership, then the group's message; anything else is `forbidden: message is unavailable`. |
| `pkg/multipart.go:59` `LimitedParseMultipartFormN` over `mime/multipart.ReadForm` | `uploads/multipart.rs` (shared parser, see below). The four form routes here use `parse_limited_n_spooled`. |
| `services/feedback_service.go:187` `UpdateStatus`: `%w: %s` with `pkg.ErrText` of "invalid feedback status: …" | `admin/feedback.rs` `admin_status`: the text goes through `redact::redact_secrets`, as the type's text already did. |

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

`uploads/multipart.rs` is used by every multipart route. It reads the body
as it arrives (no copy of the whole body is held) and stops reading where
the form ends or fails; what is left of the body is `linger::Turn::respond`'s
to discard or to close on, as it is net/http's in Go. A part's bytes are
copied once, from the socket's chunk to where the part is kept.

It follows Go 1.27's `mime/multipart`, `net/textproto` and
`mime/quotedprintable` in these points, for all routes:

- **Memory budget.** `ReadForm` lets a form keep `maxMemory + 10 MiB` in
  memory: each part's name plus 200, each value's bytes, each file part's
  header size plus 300, and file bytes while they fit in `maxMemory`. A
  form over the budget is refused. The header reader also takes Go's limits
  on lines, count and size.
- **Files past `maxMemory`.** With `parse_limited_n_spooled` (the feedback
  and report routes) they are written to one temp file,
  `multipart-{random number}` in the system temp directory, each as a
  section of it at its offset, exactly as `ReadForm` lays them out
  (`formdata.go`, the combined layout). What such a request holds in memory
  is Go's: at most `maxMemory` of files plus the 10 MiB of everything else.
  `SpooledFile::open` is `FileHeader.Open`. The other routes
  (`parse_limited`, `parse_limited_n`) keep every file in memory as before:
  their handlers work on the bytes, and a file past `maxMemory` there costs
  the budget nothing, as in Go.
- **End of input inside a header block.** Go ends the form there and keeps
  the parts read so far. That includes input that ends in the blanks of a
  continuation line: `readContinuedLineSlice` returns io.EOF before the
  header pair collected so far is looked at, so even a pair with a bad key
  or value ends the form quietly. With text after the blanks, or a line
  end, the pair is validated and a bad one refuses the form.
- **Body over the cap.** `http.MaxBytesReader` hands out the bytes under
  the cap before it fails, so a form that finishes inside the cap parses
  even when more bytes follow.
- **Quoted-printable parts** are decoded as `quotedprintable.Reader` does
  it: a line at a time through a 4096-byte buffer (a longer line refuses
  the form), `=` followed by something other than two hex digits kept as it
  is unless it ends the line, soft line breaks, trailing blanks of a line
  dropped, a bare LF kept as LF and CRLF as CRLF, bytes outside the
  printable range refused. The earlier Rust decoder refused `a=ZZ`, turned
  a bare LF into CRLF and had no line limit.

`Form` also keeps the first value of a field as bytes when it is not UTF-8
(`value_bytes`), which the two handlers here need.

The parser's answers are pinned to Go's by a table of 64 bodies whose
expected results were produced by running Go's `multipart.Reader.ReadForm`
on them (`uploads::multipart::tests::vectors`, `answers_are_gos`). Each is
fed whole, cut at every single position and a byte at a time (bodies up to
600 bytes), cut at random positions, and with a temp file.

## How it was verified

`contract/parity/forms.mjs`, 199 answers on a fresh database with
`UPLOAD_DIR` and the servers' temp directory (`TMP`, `TEMP`, `TMPDIR`) in a
temp folder and `UPLOAD_MAX_SIZE=65536`, then a restart with 3 MiB. Go and
Rust output is byte-identical except the three values under
`knownDifferences` (see "What still differs"). A request that gets no
answer makes the script exit 1 instead of printing a value to compare. It
covers:

- Tickets: no files, one to five files, six files, files under another
  field (counted, not stored), a file over the size limit, a body over the
  cap, each refused type (text, empty, SVG, HTML, PDF, BMP) with its app-log
  row, jpeg/png/gif/webp with a lying `Content-Type`.
- The connection at the limit (`limitConnection`, each on a keep-alive
  connection of its own: status, error, the `Connection` response header,
  whether the server closed): a body one byte over the cap and one over it
  by 200 KiB (no header, connection kept, on both), one over it by 2 MiB
  (`Connection: close` and closed, on both), six files, the same through the
  admin reply and the report routes, and a JSON body over its 4 KiB limit.
- Ticket validation through the form: type (wrong case, missing, a secret
  that is redacted, bytes that are not UTF-8), subject and content length
  edges in characters, non-UTF-8 subject (500 from the database on both),
  repeated fields, the query string over the form, a bad query string.
- Content types: `multipart/mixed`, `multipart/related`, no boundary, wrong
  boundary, `Multipart/…`, quoted boundary, a JSON body sent as a form, an
  empty body, urlencoded, JSON as `text/plain`.
- Form shapes: LF-only lines, preamble and epilogue, no final boundary,
  input ending in a header block, after a boundary and in part data, input
  ending in the blanks of a continuation line (after a bad pair and after a
  good one: both accepted), in continuation text, after a continuation line
  and in an unfinished bad header (all three refused), a folded header, a
  malformed header, a part without a name, an empty file name.
- Quoted-printable (`ticketQuoted`): a literal `=`, lower-case hex, soft
  breaks with CRLF, LF and trailing blanks, `=` at the end of the input,
  `==`, `=A` before a line end, bare LF and CR, trailing blanks, a control
  byte, DEL, bytes over 127, a 4095-byte and a 4097-byte line, a file part,
  a part without a name.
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
  message of another DM, a group id, wrong author, own message, bytes that
  are not UTF-8 in the message id, the kind, the channel id, the server id,
  the evidence and the consent, success, duplicate by message in both body
  forms, consented evidence with files, the other side reporting back) and
  group (not a member, a removed member, unknown group or message, a
  message of another group, a DM id, wrong author, success, duplicate,
  evidence, an author who left, another member), and a channel source
  through the form.
- What an admin reads back (`GET /api/admin/reports`), the status change
  and a new report after it, the `reports` and `report_attachments` rows,
  the stored files, serving to the reporter, an admin, the reported user,
  another user and no user. No app-log row is written for a skipped report
  file.
- The feedback status change (`feedbackStatus`): a status holding
  `token=…` comes back masked, as do the other refused values, on both.
- The memory budget with 3 MiB files: a value that fits exactly and one
  byte over, a value after a file kept in memory and after a file that goes
  to disk, a file of exactly the limit and one byte over.
- The temp file with 3 MiB files (`tempFile`, `tempFileReport`,
  `tempFileFailed`): a ticket with four files of which the second and the
  third (2 MiB each) do not fit in memory. The body is held back in the
  middle of the third file until exactly one new `multipart-{number}` file
  is in the temp directory and holds the second file; then all four stored
  files are compared with what was sent, by hash. The same through a report
  (one file over the size limit among them), and a form that fails after a
  file went to the temp file (nothing is left, on both).
- Row counts of every table at the end.

Unit tests (`cargo test --release --offline`, 331 passed):

- `uploads::multipart`: `answers_are_gos`,
  `answers_do_not_depend_on_how_the_body_arrives`,
  `answers_are_gos_with_a_temp_file` (the Go-produced table),
  `files_past_the_budget_are_sections_of_one_temp_file`,
  `nothing_is_read_past_the_end_of_the_form`,
  `the_cap_hands_out_the_bytes_under_it`, `memory_budget_is_gos`,
  `input_that_ends_in_a_header_block_ends_the_form`,
  `keeps_the_bytes_of_a_value_that_is_not_utf8` and the older ones.
- `admin::forms`: `stores_only_sniffed_images`,
  `stores_a_part_from_the_forms_temp_file` (also: a part whose temp file is
  gone is the "open" failure and writes nothing),
  `the_row_keeps_or_removes_the_file` (kept once the insert returned,
  whatever happens after; removed when the insert fails or is abandoned),
  `write_failures_have_gos_texts_and_remove_the_file` (create, write, short
  write, read and close failures), `a_stored_file_is_whole_after_its_close`
  (was `a_stored_file_is_flushed`), `finalize_is_the_close_on_a_pipe` (Unix),
  `names_and_create_failures`, `path_error_text`, `field_forms`.
- `admin::feedback`: `a_left_out_file_has_gos_log_text` (the four log
  texts).

`cargo clippy --release --offline --all-targets -- -D warnings`: clean.

Existing scripts rerun against both servers, because the parser is shared
or the handlers changed: `admin-feedback`, `admin`, `multipart-sends`,
`diagnostics`, `uploads-avatar`, `uploads-expressions`, `media-uploads`,
`dms`, `groups`, `uploads-serve`, `admin-badges-users`, `gate-body`,
`messages`, `messages-core2`, `admin-delete`, `hub-rest`,
`uploads-cleanup`, `applog-http`, `timeouts`: identical. `path-ids`:
identical apart from the known 30-against-31-second cooldown text (two
lines).

## Wave 13 runs (`server/w12-misc` on 8bd70514)

Go on 9780 and Rust on 9800, each server alone, one after the other, on
the final build: `forms` identical except its `knownDifferences` (the same
10 lines as before: `Connection: close` and the temp files left by an
over-cap body); `uploads-avatar`, `uploads-serve`, `uploads-expressions`,
`uploads-cleanup`, `uploads-cleanup-bound`, `media-uploads`,
`multipart-sends`, `groups`, `dms`, `admin-feedback`: identical. All of
them but `forms` and `admin-feedback` were also run on the plain merge of
8bd70514 before any change: identical as well, except one `dms` run whose
rate-limit wait read 5 s in Go and 4 s in Rust; run again alone it was
identical.

## What still differs, and why

Seen by the script (`knownDifferences` in `forms.mjs`):

- **The form's temp file after the request.** The Go server leaves it in
  the temp directory for good; the Rust server removes it when the request
  is over (`Spool`'s drop). net/http removes a form's files at the end of
  the request (`server.go:1743`, `w.req.MultipartForm.RemoveAll()`), but on
  the request it created; the handlers parse a copy of it (the request
  logger's `r.WithContext`, `middleware/request_logger.go:190`, and the
  auth middleware's, `middleware/auth.go:104`), so `w.req.MultipartForm` is
  nil and nothing is removed. `handlers/feedback.go` and
  `handlers/report.go` do not call `RemoveAll` themselves
  (`handlers/message.go:225` does). The leak is not ported: it is not part
  of what a client or the database sees, and each leaked file is up to the
  form's cap. A form that fails is cleaned up by `ReadForm` itself in Go,
  and by the Rust server too.
- **Open: `Connection: close` just past 256 KiB of unread body.** The limit
  itself adds nothing in Go on these routes: `http.MaxBytesReader` gets the
  request logger's `statusRecorder`, which has no `requestTooLarge`, so the
  header comes only from net/http's own rule, when 256 KiB or more of the
  body are unread once the handler answers (`limitConnection` shows both
  servers agree one byte, 200 KiB and 2 MiB over the cap, and for a JSON
  body over its limit). The difference is in how much counts as unread: Go
  stops one byte past the cap; the Rust parser has taken the whole chunk
  that crossed the cap (`uploads/multipart.rs`, `Input::more`), so
  `linger::Turn::respond` sees up to one chunk less. A body 257 KiB over
  the cap closes in Go and is read to its end and kept open in Rust
  (`knownDifferences.ticketOver257k`). The fix belongs to the connection
  layer (`linger.rs` / `web.rs`): it needs the count of bytes a capped
  reader took past cap + 1.

Not seen by the script:

- **`failed to finalize file` is the close.** Go reports what `Close`
  returns. Since `server/w12-misc`, `Dest::finalize` takes the handle out
  of the std File and closes it itself (`close(2)`, or `CloseHandle` on
  Windows, as os.File.Close does) and returns that result; there is no
  flush to the device any more. The text is Go's (`failed to finalize
  file: close {path}: {system text}`) and the file is removed, as in Go.
  No script makes a close fail; `finalize_is_the_close` shows that a
  handle a flush would fail on closes fine and that the file is gone from
  the handle at once. That test only bites on Windows (fdatasync on a
  read-only file succeeds on Linux), so wave 13 adds
  `finalize_is_the_close_on_a_pipe` (`#[cfg(unix)]`): the write end of a
  pipe closes fine, and fdatasync on it fails with EINVAL, so a finalize
  that flushed fails there. Run on Linux (local `rust:1.99.1-bookworm`
  container, no network, wave 13b): the whole suite passes, 516 passed and
  2 ignored; with `finalize` changed back to `sync_data()` this test alone
  fails, with `Os { code: 22, kind: InvalidInput }`, while
  `finalize_is_the_close` still passes. The form's temp file is closed by tokio; its
  `flush` reports a failed write, which refuses the form as Go's
  `file.Close()` error does.
- **Database error text in a log row.** If the attachment row cannot be
  written, the logged message ends with the driver's error text, which is
  sqlx's in Rust and pgx's in Go. The response is the same (the file is
  left out).
- **Field bytes that are not UTF-8.** Go sends the raw bytes to PostgreSQL,
  which refuses them; Rust sends a NUL in place of each such byte, which
  PostgreSQL refuses as well (a Rust `String` cannot carry the bytes and
  sqlx binds text from one). Both answer 500 "internal server error" (in
  the script, for every field); only the server-side error text names a
  different byte. In an error message that echoes the value both print
  U+FFFD.
- **System error text outside Windows.** `failed to create file: open …:`
  and the other path errors end with the system's text. On Windows both
  servers print the system message (identical in the script). On other
  systems Go prints the errno text in lower case; Rust takes std's text,
  drops ` (os error N)` and lowers the first letter, which matches for the
  common errors but was not run on Linux here.
- **Quoted-printable corners that depend on Go's buffer state.** A final
  line of exactly 4096 bytes with no line end is accepted or refused in Go
  depending on where its bufio buffer happens to be filled; Rust refuses
  it. A part without a name: the next part closes it with `Part.Close`,
  which runs the decoder over it and stops quietly at the first error.
  What the decoder's 4096-byte bufio.Reader had not taken stays in the
  stream, and the next `nextPart` refuses it ("unexpected line"). The
  decoder has always taken the failing line whole and at most 4096 bytes
  from its start, so Rust (`QuotedSkip`) refuses the form when the part
  goes on past the failing line's start plus 4096 bytes and keeps it when
  the failing line ends the part (also for a line that fills the 4096
  bytes exactly with no line end: the reader has then taken all of it).
  Between those two, how much Go's reader had taken depends on the reads
  that fed it, and Rust keeps the form there. Go-produced vectors for both
  clear sides (`qp_no_name_*` in `uploads/multipart.rs`) and `forms.mjs`
  `ticketQuoted.noNameLong` / `noNameLongLastLine` (a part over 8 KiB
  whose first or last line fails) check it.

  **The middle zone, measured (wave 13).** The zone is: the part goes on
  after the line the decoder failed on, but ends no more than 4096 bytes
  after that line's start. Go's answer there is not a property of the
  form, even for a request written in one piece. The decoder's first
  fill is `partReader.Read` (`mime/multipart/multipart.go:206-239`), which
  hands over only what `mr.bufReader` (`multipart.go:134`, 4096 bytes)
  already holds before the boundary. That buffer is filled from the body,
  and the body's first bytes come out of the connection's own 4096-byte
  `bufio.Reader` after the request head (net/http `server.go:2059` and
  `:897-906`, `bufio.NewReader`; `bufio.Reader.Read` returns only what is
  buffered). So the split depends on the length of the request head,
  on the fields before the part, and on how the bytes arrived. The probe
  `C:/Users/PARS/Desktop/PROJELER/HiChat/.deps/scratch-backup/misc/qp-zone-probe.mjs`
  (a scratch file, not in the repository; copy it next to `harness.mjs`
  to run it; its outputs `qp-go.json` and `qp-rs.json` are beside it)
  sends a feedback ticket whose form starts with a
  nameless quoted-printable part of N body bytes and a failing 5-byte
  first line (`==\x01\r\n`), to hichat-go.exe and to Rust, on a raw
  socket. Go's answers (201 = kept, 400 = refused); Rust gave 201 in
  every cell:

  | N | one write | + 1500-byte header | + 3000-byte header | + 2000-byte field first | 512-byte writes | head, 60 bytes, rest |
  |---|---|---|---|---|---|---|
  | 200 | 201 | 201 | 201 | 201 | 201 | 201 |
  | 2000 | 201 | 201 | 400 | 400 | 400 | 201 |
  | 3500 | 201 | 400 | 400 | 400 | 400 | 201 |
  | 4000 | 400 | 400 | 400 | 400 | 400 | 201 |
  | 4096 | 400 | 400 | 400 | 400 | 400 | 400 |

  The same body flips between 201 and 400 with nothing but a longer
  header, so a rule computed from the multipart body alone cannot match
  Go, and Rust does not see the request head's byte length (hyper parses
  it away). Not ported; the difference is this zone. In practice: a
  client that sends a nameless quoted-printable part (browsers never do)
  with an undecodable line, a part no longer than 4096 bytes past that
  line. A part of exactly 4096 bytes from the failing line's start was
  refused in every way it was sent to Go. Go keeps it only when the one
  read that brought the failing line's end also brought the rest of the
  part, which needs `mr.bufReader`'s 4096-byte window to line up with the
  part exactly (`scanUntilBoundary`, `multipart.go:251-293`, may hand over
  everything it holds when no boundary is in view). That is possible, so
  it belongs to the zone too, and Rust keeps it.
- **A handler that is no longer waited for.** Every handler runs in its own
  task now (`web::detached`, `parity-notes/w6-conn.md`), so a client that
  goes away no longer drops a handler between the file and its row. In Go
  the insert then fails on the cancelled context and the file is removed;
  in Rust the insert succeeds and the file stays with its row. Either way
  there is no file without a row and no row without a file.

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
