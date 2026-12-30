# Wave 3: application registry, game grants, landing files (branch server/w3-bots)

## Ported

With these 15 handlers, every handler that answered 501 now has a port.

**Application registry** (`src/bots/apps.rs`; Go: `handlers/application_registry.go`, `services/bot_service.go`, `repository/application_registry.go`):
- `d.botHandler.PutManifest`, `ListManifests`, `Install`, `ListInstallations`, `ListAvailableActions`, `RevokeInstallation`, `InvokeAction`, `InvokeTest`, `CompleteInvocation` and `GetInvocation`.
- The manifest and install bodies use a nested strict decoder with the same behaviour as encoding/json:
  - unknown keys are refused at both levels;
  - keys match case-insensitively;
  - `position` must be an integer;
  - a repeated key decodes onto the slice that is already there, element by element, as Go does.
- Limits count bytes, after trimming: description 500, label 64, at most 10 actions, action and error-code names `^[a-z0-9_]{1,32}$`. Scopes are trimmed, checked for duplicates and sorted.
- Install adds a `server_members` row and calls `hub::publish::add_client_server_id`. Revoke deletes the row and calls `remove_client_server_id`. `bots-apps.mjs` shows that the bot receives a `member_leave` while the app is installed and does not receive one after it is revoked.
- An invocation sends `application_action_invocation` to the bot with `publish::to_user`:
  - an action invocation carries the frame's `server_id`, and `message_content` only when the installation has the `read_message` scope;
  - a test invocation carries no `server_id`.
- `InvokeAction` checks channel permissions with `permcache::channel` (the 30 s cache of `perf.md`; on this branch it called `servers::overrides::resolve_channel` directly). A missing channel gives 404 "failed to get channel for permission resolution: not found". A channel the actor cannot read gives 403.
- Go passes a missing row (`sql.ErrNoRows`) straight to `pkg.Error`. So these answer 500, as in Go: an unknown action, message, revoked installation, invocation, another user's invocation, and a test target that is not owned or not in test mode. Only the statements that count affected rows answer 404: manifest put, install, and revoke.
- **CompleteInvocation always fails on PostgreSQL, in Go and now in Rust.** Go's statement ends with `(? IS NULL OR allow_response=1)`. PostgreSQL cannot determine that parameter's type, so it refuses to prepare the statement (42P18). Every completion that passes validation therefore answers 500 and changes nothing.
  - Rust sends the same statement with that parameter untyped (OID 0), so PostgreSQL refuses it in the same way.
  - `bots-apps.mjs` checks the server log for "could not determine data type of parameter" on both servers.
  - The validation before the statement is ported: 403 for a human caller, then 400 for a body over 8 KiB, an unknown status, `result_text` over 2000 bytes, or a bad `error_code`.
- Background jobs: none exist in Go. Nothing expires invocations in the database. `GetInvocation` reports a pending invocation past `expires_at` as `expired` in the response only. An invocation expires two minutes after it is created; the time is stored truncated to microseconds, as pgx stores it.

**Game grants** (`src/bots/games.rs`; Go: `handlers/application_game_grants.go`, `repository/application_game_grants.go`):
- `RegisterGameIdentity`. The body may be empty (even 1000 spaces), `{}` or `null`. Anything else is 400, as is a body over 1024 bytes. The statement is an idempotent upsert, and 404 means the caller does not own the bot.
- `ListGameGrants` returns `[]` when empty, and omits deleted bots.
- `PutGameGrant` and `RevokeGameGrant`:
  - the strict 2 KiB body;
  - the nil rules;
  - `expected<0`, or a revoke with `expected==0`, gives 400;
  - the identity lock, then the eligibility check (a human user; a live bot that is not banned), else 404;
  - creating at revision 0 or updating at the expected revision, else 409 `conflict`;
  - a revoke sets `revoked_at` and turns messaging off; a later put clears `revoked_at`.

**Landing files** (`src/landing.rs`; Go: `routes_static.go` `landingHandler` and the Go 1.26 `net/http/fs.go`):
- StripPrefix, then the "/" and "\" refusal (404 without Cache-Control), then `Cache-Control: public, max-age=86400`, then http.FileServer on `<UPLOAD_DIR>/../landing`, joined lexically as filepath.Join does.
- `Dir.Open`:
  - path.Clean;
  - filepath.Localize, which on Windows refuses ':', '\', NUL and the reserved device names (CON, NUL, COM1.log, LPT¹, CONIN$, …) as 404;
  - mapOpenError, so a not-found or not-a-directory error gives 404, a permission error 403, and any other error 500. Examples of 500: `a<b`, `a|b`, `a*b`, a control character, and a 300-character name.
- serveFile:
  - `/index.html` gets a 301 to `./`, with the query kept;
  - a directory without a trailing slash gets a 301 to `<base>/`, so `%2e%2e` redirects to `../` and `...` to `.../`;
  - a directory with an index.html serves that file;
  - otherwise a directory gets the listing. The listing honours If-Modified-Since (304 without Last-Modified). Names are sorted by bytes; links are escaped as `url.URL{Path}` escapes them, and text with htmlReplacer. A listing over 2048 bytes goes out chunked, as net/http sends it.
  - serveError drops Cache-Control.
- serveContent is `crate::servecontent::serve_content`, shared with `uploads::serve` (it moved there in `files.md`). Content-Type comes from mime.TypeByExtension, else DetectContentType on the first 512 bytes. A 412 carries no Content-Type, because Go sets it only after the preconditions.
- mime.TypeByExtension is Go's built-in table plus the OS types, as the mime package loads them:
  - on Windows, `HKEY_CLASSES_ROOT\.<ext>\Content Type`, read through advapi32 FFI (no new crate), including the `.js` text/plain exception;
  - on Unix, globs2, then the mime.types files;
  - `text/*` types get `; charset=utf-8`;
  - the lookup tries the exact extension, then the lower-cased one.

## Parity scripts

All were run against Go on port 9250 and Rust on port 9251. Each gives the SAME result on both.

| Script | What it covers |
| --- | --- |
| `contract/parity/bots-apps.mjs` (new) | manifests, installs, actions, invocations, test invocations, completion, revocation, bot-gateway frames per step, invalid-UTF-8 path ids |
| `contract/parity/game-grants.mjs` (new) | identity registration, grants, revisions and conflicts, revoke and re-enable, banned and deleted bots, invalid-UTF-8 path ids |
| `contract/parity/landing.mjs` (new) | 119 checks: types by extension and by sniffing, 29 extension probes, ranges, conditional requests, HEAD, redirects, the listing (short, and chunked past 2048 bytes), Windows-refused names, the mux redirects and 405 |

These existing scripts were re-run:
- `bots.mjs` and `uploads-serve.mjs` give SAME.
- `path-ids.mjs` keeps only its two known clock-tick lines ("too many group actions" and "too many replies": Go says 31 seconds, Rust says 30). They come from earlier branches and are outside this scope. On this branch its route filter did not pick up the `d.botHandler.*` names (it does since `files.md`), so `bots-apps.mjs` and `game-grants.mjs` cover invalid-UTF-8 path ids for these routes themselves; every such id answers 500 on both servers.

## Known differences

- Landing:
  - On this branch the whole file was read into memory before it was sent. It is streamed from disk now, as in Go (`files.md`).
  - An invalid UTF-8 name is decoded lossily, as elsewhere in the mux. On Linux, Go could open a file whose name has those raw bytes.
- mime: `ParseMediaType` is reduced to what setExtensionType needs: the type/subtype tokens, `key=value` parameters, and whether a charset is present. A registry value with unusual quoting could be accepted or refused differently.
- `CompleteInvocation` mirrors the Go defect described above, deliberately. If Go fixes the SQL, both the fix and the Rust port need to change.

## HUB TODOs

- None. Frames and the server index go through `crate::hub::publish`: `to_user`, `add_client_server_id`, `remove_client_server_id`.

## Still 501

- None in this scope.

## Changes to shared files

All of these are additive.
- `main.rs`: `mod landing;`.
- `handlers/mod.rs`: `map.insert` for `landingHandler` and the 14 new `d.botHandler.*` names.
- `uploads/serve.rs`: `serve_content` was widened to `pub(crate)`.
- `bots/mod.rs` (owned by this branch): `pub mod apps; pub mod games;`, and an updated module doc.
