# Deeply nested JSON

encoding/json follows 10,000 open containers and refuses the next one, and
Go's stacks grow, so a deep body is an answer there and never the end of
the process. Here a thread's stack is fixed. Rule since wave 13: nothing
uses a stack frame per level of a value whose depth comes from outside, so
no stack size and no build profile matters.

## Go

The module's Go 1.27.5 builds encoding/json from the `v2_*.go` files over
`encoding/json/jsontext` (the old `scanner.go` is not compiled):

- the limit: `jsontext/state.go:53` (`maxNestingDepth = 10000`), checked
  where a container opens (`state.go:308`, `:343`; `decode.go:990`,
  `:1085`). 10,000 are read, the 10,001st is a syntax error whatever
  follows it, closed or not;
- the same limit when a `json.RawMessage` is written inside other
  containers (`encode.go:720`, `:831`): its depth plus those around it.
  Marshalling a decoded `any` has no such limit;
- `pkg.JSON` (`server/pkg/response.go:47-58`) answers 500 `internal server
  error` when that fails.

`tools/gojson-depth-vectors.go` prints 176 answers of Go itself
(`tests/gojson_depth_go_vectors.txt`): seven shapes at eight depths as a
whole document, as an unknown field of a login and as one between other
fields, through Decoder, Unmarshal into `any` and Unmarshal into a map, and
24 marshals of a RawMessage inside 0 to 3 maps.

## What a value costs

Go steps over a field its struct does not have and over a container where
the struct wants a scalar: neither takes memory. `gojson` built a tree of
the whole body for both, about 140 bytes for a level of 2 bytes, so one
login of 8 MiB, which needs no session, took 600 MiB. Now:

- `Parser::skip` is the only reader of the grammar and builds nothing. It
  decides whether the text is a value; `decode`, `decode_single`,
  `scan_first` and `object_spans` need no more than that, their fields being
  scalars or byte ranges.
- `first_value` and `parse_document` keep a copy of the text. A container
  (`Nested`) reads its own members from it when a caller first uses it as a
  `Vec`, or one by one for a caller that takes it apart, and members that
  are containers wait in turn.
- Every sixteenth level has its end written down (`Document::marks`), so a
  walk down n levels does not read the text n times.

584,638 inputs (every prefix of the 96 Go vectors and of one more document,
and 6,000 random corruptions of each) gave the same value, error, spans,
fields and scan result as the reader before. That comparison needed the old
code and is not in the tests.

A field that is a list of structs is still built, as Go builds it.

## What recursed, and what was done

Line numbers of the code before (f60307d4). "Frame": bytes per level in an
optimized / unoptimized Windows build (Linux unoptimized in brackets),
measured by finding the smallest stack that survives 9,900 levels. An
operation's own figure cannot be told from the drop's where they are equal.

| Where | What | Thread | Depth | Frame | Now |
| --- | --- | --- | --- | --- | --- |
| `gojson.rs:69` Value | drop | every one below | 10,000 | 339 / 1,087 (836) | list of what is left |
| same | clone | worker | 10,000 | 339 / 1,167 (1,041) | over `Value::steps` |
| same | `==` | worker | 10,000 | 339 / 1,087 (836) | over `Value::steps` |
| same | Debug | none in production | 10,000 | - | over `Value::steps` |
| `users/prefs.rs:32` Any::from | stored document, patch | worker | 10,000 | 564 / 2,623 (2,246) | `Value::into_any` |
| `users/prefs.rs:23,57` Any | drop, write | worker | 10,000 | 339 / 1,087 (836) | type removed, `Value::to_text` |
| `users/prefs.rs:154` merge | patch into stored | worker | patch 4 | 399 / 816 (786) | loop with a list |
| `users/prefs.rs:657` numbers_fit | every number of a document | worker | 10,000 | 339 / 1,087 (836) | over `Value::steps` |
| `users/prefs.rs:546` valid | patch against the known keys | worker | 4 | - | kept, see below |
| `game/wire.rs:26` write | `d` of `game_join_offer`, 32 KiB frame | worker, then the deep-frame thread | 9,999 | 339 / 1,087 (948) | `to_text` |
| `ops/hetzner.rs:550` go_v | error details of Hetzner's API | worker | 10,000 | 399 / 2,371 (1,987) | over `steps` |
| `email/godecode.rs:96` | Resend's answers | blocking | 10,000 | 339 / 1,637 (1,557) | loop with a list |
| `hub/inbound.rs` on_deep_stack | a thread with a 32 MiB stack for a frame deeper than 128 | own | - | - | removed |
| `music/lk/proto.rs:341,403,1432,1519` | LiveKit messages, webhook body | worker, engine | 8 | - | kept, see below |

At 10,000 levels the unoptimized figures are up to 25 MiB on Windows and
21 MiB on Linux. Only the 32 MiB of `gojson::WORKER_STACK` held them. The
old revision's `cargo test --locked`, as CI runs it, ends on Linux with
`has overflowed its stack`.

Already without recursion: gojson's parser, `nesting`, `object_spans`,
`scan_first`, `proto::scan_json`, `uploads/klipy.rs` skip.

Four readers used serde_json, which stops at 128 levels where Go reads
10,000. All use gojson now: `music/repo.rs` `equal_queue_json`
(`server/repository/music_requester_privacy.go:21`), `auth/anonymize.rs`
`strip_music_requester` (same file, `:142`), `jwt.rs` for the header and
claims of access tokens (`server/services/auth_service.go:697`) and
`voice/webhook.rs` for those of LiveKit's (livekit/protocol
`auth/verifier.go`). Only a holder of the key can sign a token that shows
the difference.

## What is still recursive

- `prefs::valid` goes down the table of known keys, not the value: an
  unknown key or a scalar where the table has none ends it.
- `proto::validate`, `canonical`, `json_message`/`json_field` go down the
  message table. `the_schema_bounds_the_recursion` proves that no message
  contains itself and that the longest chain is at most 8.
- `export/mod.rs` `J::indent` writes a document this server builds; its
  shape is fixed. A stored document in it (preferences, a notification's
  payload) is a string and not JSON, as in Go
  (`server/repository/sqlite_data_export.go:93-98`), and queue tracks are
  decoded field by field.
- `mux.rs` `match_path` goes down one pattern of the route table.
- serde_json has its own limit of 128 and recurses below that. It reads
  `scopes` columns and JSON this server wrote.
- Regular expressions are constants. Neither HTML nor Markdown is parsed
  into a tree.

## Also corrected

- `GET` and `PATCH /api/users/me/preferences`: Go answers 500 for a stored
  document of 9,999 or 10,000 levels, because the response puts two objects
  around it. Rust answered 200. The row is updated all the same, as in Go.
- `GET /api/users/me/notifications`: likewise for a payload whose levels
  and the four around it exceed 10,000. A payload too deep to parse at all
  is `{}` in both.
- A body cut by its size limit right after a backslash, inside `\uXXXX` or
  inside `true`, `false`, `null` was a syntax error (400). Go still reads
  there and answers 413. `input_cut_anywhere_is_incomplete` cuts a document
  at every byte; the same loop over Go's MaxBytesReader gives the same.
- `PATCH /api/users/me/preferences` kept its database connection while
  `game::policy_changed` took another. Forty at once waited for each other
  until the pool's 10 s limit, and every other request with them: 500 or a
  closed connection. Go gives the connection back when its transaction ends
  (`server/repository/postgres_preferences.go:62`), before PolicyChanged
  (`server/services/preferences_service.go:74`). This was
  not a depth problem; the parallel run found it.

Tokens, found while `jwt.rs` was compared with golang-jwt
(`tools/jwt-claims-vectors.go`, 231 lines): Go's claims match without regard
to case and the last one counts; `sub`, `jti` and `aud` have to have their
types; a date may be a number in quotes, loses its fraction before it is
compared, and wraps around past the year 292 billion; a number in the header
has to fit a float64; line breaks in the base64 are skipped and the unused
bits of its last character are not looked at. The last one needs no key: a
token whose last character is changed only in those bits is still valid.

A document only gets that deep through the database: the preferences patch
knows every key, so no request stores a deep value.

Other stored JSON goes into frames and answers as text, with only the
brackets outside strings compacted: `dms/delivery.rs`,
`messages/delivery.rs`, `notifications/push.rs`, the receipts in
`music/handlers.rs`. The server writes these rows itself from typed values
a few levels deep. Go would not send one that is too deep; that case is not
built here.

## Body limits, and where 10,000 levels fit

A closed array costs 2 bytes a level, an object with a one-byte key 6.

| Class | Limit | 10,000 closed arrays | objects |
| --- | --- | --- | --- |
| most JSON routes (login, register, ...) | 8 MiB | yes | yes |
| campaign | 128 KiB | yes | yes |
| preferences | 64 KiB + 1 KiB | yes | yes |
| showcase, music, refresh, webhook | 64 KiB | yes | yes |
| hub frame | 32 KiB | yes | no (5,400) |
| client-log | 16 KiB | no (8,190) | no |
| game-join | 16 KiB | no (8,190) | no |
| logout-all, sessions, MFA, disable/delete | 8 KiB | no (4,090) | no |
| verification | 4 KiB | no (2,040) | no |
| bot games | 1 KiB | no (510) | no |

Unclosed, 10,001 brackets also fit in 16 KiB.

## Stacks

`gojson::WORKER_STACK` and `thread_stack_size` are gone. All threads have
their defaults: 2 MiB for the runtime's workers, its blocking threads and
the threads started with `std::thread` (audio pump and pipeline, yt-dlp
output, backup output, idle-connection reaper), and for the main thread 1 MiB
on Windows and 8 MiB on Linux. The unoptimized server starts and passes the
parity script with these.

The tests do parsing, drop, clone, comparison, debug text, sorting,
writing, merging and the callers on a 256 KiB stack, an eighth of the
smallest of the runtime's threads. A single recursive walk needs 2.5 MiB
even when optimized.

## Checks

- `gojson`: `nesting_ends_where_gos_does` (the vectors),
  `deep_values_need_no_stack` (six shapes at 10,000),
  `any_keeps_the_last_of_equal_keys_and_sorts`,
  `input_cut_anywhere_is_incomplete`. `users::prefs`:
  `deep_documents_need_no_stack`. `ops::hetzner`:
  `deep_go_values_need_no_stack`. `email::godecode`:
  `nesting_ends_where_gos_does`. `music::lk::proto`:
  `deep_text_frames_are_refused`, `the_schema_bounds_the_recursion`.
  `auth::anonymize`: `a_deep_music_queue_is_retired_like_go`. `music::repo`:
  `queues_are_equal_as_gos_any_is`. `hub::inbound`: the deep-frame tests.
- `gojson`: `a_body_costs_no_more_than_its_text` (the most bytes the thread
  holds while each reader reads the heavy bodies, `ops::heap::peak`),
  `a_value_is_what_its_text_says` (300 random trees against a reader that
  builds them at once), `deep_values_are_marked_and_short_ones_not`. `jwt`:
  `reads_claims_like_go`. `voice::webhook`:
  `tokens_are_read_like_livekits`. `users`:
  `preferences_too_deep_to_write_are_an_error`. `notifications`:
  `a_payload_too_deep_to_write_is_an_error`.
- Taken out one at a time, optimized and not, on Linux, and the named tests
  failed each time: the drop, `==`, clone, preferences, wire, Hetzner and
  email walks without recursion (`has overflowed its stack`), the limit
  (10,001 instead), the cut-token fix, the RawMessage limit, gojson in the
  two queue readers; and, after the last change, a tree built in `decode`
  and in `parse_document`, the marks, serde_json for a token's header and
  for its claims, and the counts of `prefs_json` and `page_json`.
- That `update_preferences` gives its connection back first has no unit
  test: it takes a database. `json-depth.mjs` ("parallel") is its only
  guard, and `rust-server.yml` does not run it. Without that line 30 of its
  300 parallel requests got another answer than Go's or none.
- `contract/parity/json-depth.mjs`: 13 request forms in four shapes at
  depths 1, 3,000, 6,000, 9,998 to 10,001 and 100,000, unclosed bodies, an
  8 MiB bodies, hub frames, tokens wrongly and rightly signed, LiveKit's
  webhook with a valid signature, stored preferences and payloads, 300
  requests at once. The same output from Go, from the
  optimized and from the unoptimized server; the process is checked after
  every request.

`cargo test --locked` as `rust-server.yml` runs it (unoptimized; here
rust:1.99.1-bookworm instead of ubuntu-latest) passes for the whole crate.
`music::lk::pump::tests::real_stream_through_the_pump_thread` failed once
on its timing (1.57 s where at most 1.56 s is allowed) with other builds
running and passed every time after; it has nothing to do with this change
but can fail on a slow CI machine. `music::metadata`
`look_path_and_run_errors_follow_go` failed once in a review: it wrote a
script and ran it, and a child that another test starts in between holds the
script open for writing until its exec. Held open on purpose, the run ends
in `text file busy`, which fits, but that one failure was not recorded in
detail. A child process writes the script now.

When the server is gone, `json-depth.mjs` says on stderr how it ended and
prints the end of its log (tried by killing it). A reviewer saw it gone once in
26 runs, without a log. The cause is not proven; the database's log had ten
sessions ended by an administrator's command in that minute, after which Go
and Rust both stop.

## Memory

Windows, optimized, three runs, MiB. Load: 10 rounds of 200 requests at
once, values of 6,000 to 10,001 levels in arrays and objects, two fifths of
them reading and writing a stored document of 9,998 levels.

| | idle private / working set / threads / reserved | peak private | 15 s after |
| --- | --- | --- | --- |
| Go | 63-64 / 35-36 / 16-17 / 5,415 | 600-742 | 276-300 |
| before | 6 / 17 / 40-41 / 5,350-5,380 | 164-191 | 133-191 |
| now | 6 / 17-30 / 39-43 / 4,300 | 68-70 | 21-24 |

"Before" could not finish this load (the connection fault above), so its
last two columns are not a measure of the stacks. Linux without the stored
document, two runs each, from `/proc/PID/status`:

| | idle VmRSS / VmSize / VmData / Threads | loaded VmRSS |
| --- | --- | --- |
| before | 21 / 3,198 / 1,062 / 34 | 67-108 |
| now | 21 / 2,274-2,340 / 75-77 / 35-36 | 59-106 |

So the large stacks cost address space, about 1 GiB of it, and no idle
memory: a page of a stack counts once it is touched. The loaded figures
vary with the allocator more than between the two versions.

That load had small bodies. With bodies of 8 MiB, Windows, optimized, a
fresh server each time, peak working set in MiB for one request / four at
once (idle: Go 35, Rust 17):

| Body | Go | before | now |
| --- | --- | --- | --- |
| login, 418 deep arrays in an unknown field | 53 / 106 | 602 / 2308 | 26 / 51 |
| login, `[1]` repeated there | 52 / 92 | 476 / 1849 | 34 / 59 |
| login, `[]` repeated there | 51 / 89 | 154 / 427 | 33 / 58 |
| login, the deep arrays as `username` | 54 / 99 | 603 / 2354 | 26 / 50 |
| login, the deep arrays alone | 53 / 106 | 602 / 2060 | 26 / 50 |
| server order, deep arrays in an unknown field | 53 / 105 | 602 / 2342 | 37 / 73 |
| server order, deep arrays as `items` | 54 / 90 | 602 / 2338 | 36 / 75 |
| device, deep arrays in an unknown field | 53 / 101 | 602 / 2329 | 36 / 64 |
| server order, `[1]` as `items` | 306 / 832 | 426 / 1630 | 146 / 494 |
| server order, `[]` as `items` | 407 / 1296 | 335 / 1188 | 257 / 555 |
| server order, `{}` as `items` | 399 / 1181 | 335 / 1098 | 258 / 570 |
| server order, `1` as `items` | 556 / 1782 | 412 / 1406 | 258 / 917 |
| device, `[]` as `one_time_prekeys` | 280 / 692 | 239 / 829 | 161 / 471 |
| device, `{}` as `one_time_prekeys` | 341 / 830 | 239 / 836 | 162 / 347 |

The first rows are what anyone can send. The rest need a session and fill a
field the server knows, where Go builds a list too. Rust gives the memory
back at once; how far four at once overlap varies between runs.

## Not covered

- The close frame of an oversized hub frame. With 200,000 bytes sent, Go's
  client saw the connection end without one three times of three and
  Rust's saw 1009 three times of three. The likely cause is the reset that
  unread bytes bring about in Go's close. The script compares only that the
  connection ended. Older than this change.
- The object grants of a LiveKit token (video, sip, agent, ...): Go refuses
  one of the wrong type, this server does not look at them. LiveKit signs a
  webhook with `sha256` alone.
- A syntax error before the 10,001st bracket of a hub frame, or of a
  LiveKit text frame, has its own text in Go's log and the depth text here
  (`w9-p2p.md`). No answer to a client differs.
