# Media extras (branch `server/p2-media`)

Module: `crates/server/src/media/`.

## Ported

| Go handler group | Rust | Routes |
| --- | --- | --- |
| `MediaLabel.Get/Set/Delete` | `media_label.rs` | `/api/users/me/media-label` |
| `Cosmetic.GetMine/Equip/SetPlainServer/LookupGlobal/ServerCosmetics` | `cosmetics.rs` | `/api/users/me/cosmetics*`, `/api/users/cosmetics`, `/api/servers/{id}/cosmetics` |
| `GameJoin.Targets/Mint/Consume` | `game_join.rs` | `/api/game-join/*` |
| `ClipRecording.Consent/Start/Stop` | `clips.rs` | `/api/servers/{id}/voice/clips/*` |
| `Soundboard.List/Create/Update/Delete/Play` | `soundboard.rs` | `/api/servers/{id}/soundboard/sounds*` |
| `Entrance.ListMine/Upload/Rename/Delete/PutSelection/GetSettings/PatchSettings/SetChannel/ListMutes/Mute/Unmute` | `entrance.rs` | `/api/users/me/entrance-*`, `/api/servers/{id}/entrance-*`, `/api/servers/{id}/channels/{cid}/entrance` |

`DownloadPrompt.Dismiss/DismissWelcome` were already ported in `crate::users`.

Background job: the voice usage delivery worker (`voice_usage.rs`,
`services/voice_usage_delivery.go`, started unconditionally by Go's
main.go). It ticks every second, first after one second. Each tick has a
10 s timeout and applies up to 32 pending `voice_usage_credits` to
`livekit_monthly_usage`, one transaction each (`FOR UPDATE SKIP LOCKED`).

Rate limits:
- Cosmetic equip and plain-server updates use their own 10/min limiter
  with a 30 s cooldown (`Media::cosmetic_limiter`).
- Game join uses a 60/min limiter (`Media::game_join_limiter`).
- Entrance uploads share `app.messages.upload_limiter` (20/min, 30 s
  cooldown), as Go's `limiters.Upload` does.
- All are swept by the 60 s sweeper.

Directories: as in Go, `Media::new` creates `<upload dir>/soundboard`
always, and `<upload dir>/entrance` when the upload dir is non-empty (it
defaults to `./data/uploads`). Failures are
logged as WARN. `UPLOAD_MAX_SIZE` is read with Go's ParseInt rules
(default 26214400); a bad value is fatal at startup, as in Go.

No ffprobe or ffmpeg: Go never shells out here. The soundboard trusts the
client's `duration_ms`, and entrance parses the WAV itself
(`services/entrance_wav.go` → `wav.rs`).

## Parity scripts and results

Both were run against `hichat-go.exe` (port 9186) and the release
`hichat-server.exe` (port 9181), then diffed. Both diffs are empty.

- `contract/parity/media.mjs` covers:
  - media labels: all three source kinds and every refusal;
  - cosmetics: catalogue, grants, equip in both scopes, plain servers,
    public lookups and the equip limiter;
  - game join and clip-recording checks;
  - the voice usage delivery worker: credits applied to their month, an
    already-applied credit left alone.
- `contract/parity/media-uploads.mjs` covers:
  - soundboard:
    - multipart edge cases: wrong or missing content type, a truncated
      body, a missing final boundary, a bad URL query, LF-only lines, a
      preamble, quoted-printable, `filename*`, duplicate parameters;
    - every create refusal, the URL query winning over form values, file
      names with paths, the 50-sound cap;
    - large files at the default limit: 3 MiB and 20 MiB stored, 25 MiB + 1
      refused as too large, and a body over 25 + 1 MiB refused as an invalid
      form; then `UPLOAD_MAX_SIZE=300` after a restart;
    - update, delete (the file is removed from disk), and the play
      precondition;
  - entrance:
    - every upload refusal, including each broken WAV field;
    - the canonical 44-byte header written to disk, the 5-sound cap (the
      rejected file is removed), and the shared upload limiter;
    - rename, delete (file and selections), and selections: clip, preset,
      none, stored presets that no longer decode, duplicate keys;
    - server settings, channel switches, and mutes with the role
      hierarchy;
  - the files on disk and their sizes, and the resulting rows.

The scripts mask what is random or clock-bound:
- the random hex in stored file names;
- live timestamps (only their shape is kept);
- the order of sounds made within the same second (entrance lists by
  `created_at, id`, and `created_at` has whole seconds);
- the limiter's "30" or "31" seconds: Go's clock on Windows is coarse, so
  the same lockout can report either.

## Shared multipart reader (for the uploads unification)

`media/multipart.rs` is a private port of what
`pkg.LimitedParseMultipartForm` plus `r.ParseMultipartForm` accept for
these two routes:
- `mime.ParseMediaType` for the request's Content-Type: it must be
  `multipart/form-data` with a boundary, and duplicate keys with different
  values are refused;
- `multipart.Reader.NextPart`, with Go's preamble rules, the LF-only switch
  on the first boundary, the 4096-byte `bufio` line limit, and
  `scanUntilBoundary`/`matchAfterPrefix`;
- `textproto.ReadMIMEHeader`;
- quoted-printable parts;
- `Part.FormName`/`FileName`, including `filename*` and `filepath.Base`
  for the platform the server runs on;
- `ReadForm`'s 1000-part limit and its skipping of unnamed parts;
- the URL query check of `ParseForm`.

`media/mod.rs` adds the helpers around it:
- `parse_multipart`, with the body capped at the limit + 1 MiB;
- `form_value`: the URL query wins, as in `r.FormValue`;
- `Form::value`: the multipart value only, as in Go's `formField`.

`media/sniff.rs` ports `pkg.SniffContentType`/`DetectContentType`,
`NormalizeMIME`, `RefineMIME` and `SanitizeFilename`. The uploads module
probably has its own copies of these, and the lead can merge them.

## Known differences

- **The body is buffered whole.** A body larger than limit + 1 MiB is
  refused even if its final boundary falls before the cap. Go's
  MaxBytesReader only trips when the multipart reader reads that far,
  which can happen when the extra bytes are only epilogue after the final
  boundary.
- **RFC 2231 continuations** (`boundary*0=`, `filename*0*=`) are not
  joined. Go joins them. A request that relies on them gets "invalid
  multipart form", or no file name.
- **Windows UNC prefixes**: on Windows, the volume a `filepath.Base` of a
  file name strips is only a drive letter (`C:`), not a UNC prefix.
- **Header reading and quoted-printable decoding are simplified.**
  - `textproto` details are reduced to the rules the routes can observe;
    only the cases in the parity script are proven.
  - The quoted-printable decoder is a smaller version of
    `mime/quotedprintable`; only the common case in the parity script is
    proven.
- **Game join, clip recording and soundboard play return Go's answers for
  empty voice or WebSocket state**, not 501. In Rust nobody can be in
  voice and no client can publish a game offer, so Go's in-memory state
  would be empty and its answers are fixed:
  - targets are never joinable;
  - mint finds no offer and returns 404;
  - consume finds no ticket and returns 404;
  - clip consent and start return 403 "recorder is not in this voice
    channel";
  - clip stop returns 404 "recording session not found";
  - play returns 400 "you must be in a voice channel to play sounds".

  These spots are marked `// VOICE:` or `// HUB:` and must change when
  voice or the hub land.
- **Windows file names**: a soundboard file name holding `<` or `>` (after
  sanitizing) fails to save on Windows, with a 500 on both servers. On
  Linux both servers accept it.
- Internal errors are logged with `eprintln!`. Go also stores 5xx log lines
  in `app_logs`, which is a general Rust difference (PARITY.md).

## HUB TODOs (broadcasts Go makes; Rust calls nothing)

| File:line | Event | Audience |
| --- | --- | --- |
| `src/media/media_label.rs:323` | `media_label_changed` (set) | the label's owner (BroadcastToUser) |
| `src/media/media_label.rs:364` | `media_label_changed` (delete) | the label's owner |
| `src/media/cosmetics.rs:734` | `user_cosmetics_update` (equip) | the server, for a server scope; for the global scope, the user and then each of the user's servers |
| `src/media/cosmetics.rs:837` | `user_cosmetics_update` (plain server) | the server |
| `src/media/soundboard.rs:247` | `soundboard_create` | the server |
| `src/media/soundboard.rs:301` | `soundboard_update` | the server |
| `src/media/soundboard.rs:322` | `soundboard_delete` `{id, server_id}` | the server |

These are reads of in-memory hub or voice state, which currently answer
as if empty:
- `src/media/game_join.rs:227` (offers), `:297` (current offer) and `:329`
  (tickets);
- `src/media/clips.rs:41`, `:58` and `:86`;
- `src/media/soundboard.rs:442`. With voice ported, play also broadcasts
  `soundboard_play` to the channel's participants.

## Not ported (left out, not 501: no route depends on them)

- `EntranceService.OnVoiceJoined`: the entrance play broadcast, triggered
  by a voice join. It is part of the voice port.
- The game activity service (`services/game_activity_service.go`): its
  leases and tickers run on WebSocket game-activity messages, so it is
  hub-bound and belongs to the hub port.
- Writing voice usage credits happens in the voice paths. Only the pure-DB
  delivery worker is ported.
- The voice activity writer (`server/voice_activity_writer.go`): a queue
  that the hub's voice callbacks fill (a voice join or a `voice_activity`
  WS op). It stamps `users.last_voice_activity` and
  `servers.last_voice_activity`. It is not a standalone DB job, and with no
  voice or WS nothing would feed it, so it belongs to the voice/hub port.
- The other jobs main.go starts are outside this scope: voice orphan
  cleanup, the AFK checker, auth maintenance, channel and DM delivery, DM
  upload cleanup, and data-export archives.

No route in this scope is left at 501.

## Environment note

Port 9180, which the brief assigns to Go, is held on this machine by a user
process (`lghub_updater.exe`). Go parity was run on 9186 instead.
