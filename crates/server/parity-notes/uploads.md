# Uploads domain: parity notes

Branch `server/p2-uploads`. Code is in `crates/server/src/uploads/`.

**Force-add new files.** The root `.gitignore` has an `uploads/` line that also matches this source directory, so new files there need `git add -f`.

## Ported (Go handler names)

| Group | Handlers | Module |
|---|---|---|
| Serving | `UploadDownload.Serve` (`/api/uploads/...`) | `serve.rs`, `access.rs` |
| Avatars | `Avatar.UploadUserAvatar`, `UploadUserBanner`, `DeleteUserBanner`, `UploadUserWallpaper`, `DeleteUserWallpaper`, `UploadServerIcon` | `avatar.rs` |
| Emojis | `Emoji.List`, `ListMine`, `Create`, `Update`, `Delete` | `expressions.rs` |
| Stickers | `Sticker.List`, `ListMine`, `Create`, `Update`, `Delete` | `expressions.rs` |
| Cloning | `ExpressionClone.CloneEmoji`, `CloneSticker` | `expressions.rs` |
| GIFs | `Gif.Trending`, `Gif.Search` | `gif.rs` (see "Left at 501") |
| Background job | the account asset cleanup job, reported as `checks.account_asset_cleanup` in `/api/health` | `cleanup.rs` |

Shared pieces:
- `multipart.rs`: Go's mime/multipart `ReadForm` limits and `pkg.LimitedParseMultipartForm(N)`.
- `sniff.rs`: `http.DetectContentType`, `NormalizeMIME`, `RefineMIME` and `SanitizeFilename`.
- `image.rs`: the image pipeline of `handlers/image_resize.go` and the expression image code.
- `storage.rs`: the reusable attachment storage, described below.

## Parity scripts

Each script runs against both servers (Go on 9170, Rust on 9171) on a fresh database.

| Script | Covers | Result |
|---|---|---|
| `contract/parity/uploads-serve.mjs` | path rules, content types, the access rules per table, cookie auth, conditional requests, ranges | identical |
| `contract/parity/uploads-expressions.mjs` | emoji and sticker create, update, delete and clone; caps; licence rules; stored image probes; the limiter | identical |
| `contract/parity/uploads-avatar.mjs` | avatar, banner, wallpaper and icon; profile rows; notifications; stored image probes; the limiter | identical since the identity cache (`perf.md`); on this branch, one difference (item 3 below) |
| `contract/parity/uploads-cleanup.mjs` | queue outcomes, rows, files, the health check | identical |

`contract/parity/uploads-images.mjs` holds the PNG and GIF builders and the probe that reads a stored file's format, size, frames, delays and loop count.

## Known differences

1. **Re-encoded image bytes differ.** Go uses `image/*` and `x/image/draw`. Rust uses the `image` crate: CatmullRom and Triangle filters, its own JPEG and PNG encoders, and its own GIF encoder and quantizer.
   - The format, the dimensions (Go's integer formulas), the PNG-vs-JPEG choice by alpha, frame counts, frame delays and loop count all match. The scripts compare those, not bytes.
   - GIF disposal in the output and the palettes differ.
   - `image.Decode` of a GIF is its first frame with the frame's own bounds. Rust crops to that rectangle to match.
2. **New crate: `image`.** Cargo.toml now has `image = { version = "0.25", default-features = false, features = ["png", "jpeg", "gif", "webp"] }`.
   - It was already in the offline cache and builds offline.
   - Decoding and re-encoding images has no other source in the tree.
3. **Wallpaper: stale-user cache.** Closed. It was the one difference in `uploads-avatar.mjs` on this branch.
   - Go's auth middleware caches the user for 30 s. `UploadUserWallpaper` and `DeleteUserWallpaper` delete the old file named by that cached copy, so Go often leaves the previous wallpaper file on disk.
   - Rust now has the same 30 s cache, and the wallpaper write does not invalidate it on either server (`perf.md`). So Rust leaves the same file.
   - The `entrance/` and `soundboard/` directories that Go creates at startup are created by Rust too (`media/mod.rs`).
4. **Times.** The `last_checked_at` and `last_success_at` fields of the cleanup status, and the expression `created_at`, print in UTC. Go uses the process's local zone.
5. **Cleanup timeout.** A pass that hits its 30 s bound reports an empty `last_result` in Rust. Go reports the partial counts. Both count it as a failure.
6. **Cross-domain: the auth gate.** Closed (`w2-misc.md`). On this branch an unauthenticated multipart POST with a body of a few KB got its connection reset by the Rust auth gate, where Go answers 401.
   - `web::finish_unread` now discards the unread body as net/http does, and `gate-body.mjs` compares the cases.
   - `uploads-avatar.mjs` still sends a tiny body for that case.

## Left at 501

- **`Gif.Trending` / `Gif.Search` with `KLIPY_API_KEY` set.** These would need an HTTP client to Klipy's fixed host, and Go has no switch to point it at a local fake.
  - Without a key: 503 "GIF service not configured".
  - With a key, `Gif.Search` with an empty `q` gives 400 as in Go.
  - Everything else gives 501.
- **Media requests authenticated with an `hb_` bot token in the `Authorization` header** (`UploadDownload.Serve`). The same token in the cookie is treated as no auth, as in Go.

## Hub events

Done (`hub-rest.md`). On this branch the hub was a no-op and these were comments; they are sent now:

| Location | Event | Payload | Audience |
|---|---|---|---|
| `src/uploads/expressions.rs` | `server_emoji_create` / `server_sticker_create` | the new row | server |
| `src/uploads/expressions.rs` | `server_emoji_update` / `server_sticker_update` | the updated row | server |
| `src/uploads/expressions.rs` | `server_emoji_delete` / `server_sticker_delete` | `{"id","server_id"}` | server |
| `src/uploads/avatar.rs` | `server_update` | the server JSON | server |

The avatar and banner profile events (`member_update`, `profile_audience_invalidated`, `notification_create`) go through `users::Users::update_profile`, which already calls the hub seam.

## Reusable multipart / attachment storage (`uploads::storage`)

This is for the multipart channel, DM and group sends: `UploadService.Upload` without the database row.

```rust
// pkg.LimitedParseMultipartFormN: per-file cap, at most n files.
// On Err: 400 "failed to parse multipart form" (or the handler's text).
let form = uploads::multipart::parse_limited_n(&mut ctx, max_size, n).await?;
let max = media::limits::upload_max_size(); // UPLOAD_MAX_SIZE, else 25 MiB
for part in form.files.get("files").into_iter().flatten() {
    let stored = uploads::storage::store(&app.uploads.upload_dir, part, max, encrypted).await?;
    // INSERT the attachments / dm_attachments / group_dm_attachments row from
    // stored.filename, stored.file_url, stored.file_size, stored.mime_type.
    // If the insert fails:
    uploads::storage::discard(&app.uploads.upload_dir, &stored).await;
}
```

The limit is read once at startup by `media::limits::load`, which refuses a
value that does not parse, as Go does (`voice-gaps.md`).

What `store` does, as Go does it:
- **Size cap.** A part larger than `max` fails with `GoError` BadRequest "file too large (max {max/1MiB}MB)".
- **Recorded type.**
  - Encrypted files: the claimed `Content-Type`, cut at `;` and trimmed; `application/octet-stream` when absent.
  - Everything else: `DetectContentType` of the first 512 bytes, normalised, then refined by the file name (`RefineMIME`).
- **Disk name.** `{16 hex}_{SanitizeFilename(name)}` in the flat upload directory. A name that `safe_join` refuses gives BadRequest "invalid upload destination". A write error gives an internal "failed to save file: ...".
- **File URL.** `/api/uploads/{disk name}`.

Form access:
- `Form::value(key)` is the first value or "" (`FormValue`).
- `Form::file(key)` is the first file (`FormFile`).
- `form.files[key]` is every part for that key.
- `FilePart` has `filename` (Windows `filepath.Base` of the parameter), `header_get` and `data`.

`ParseError::TooManyFiles(n)` comes from `parse_limited_n`. Go's handlers answer it with their own text.

## Shared-file changes

Each is additive:
- `src/uploads.rs` became `src/uploads/mod.rs`. Its existing functions are kept, and it gains `Uploads` (`upload_dir`, `klipy_api_key`, `cleanup`) and `create_upload_dir`.
- `web.rs`: one `uploads` field in `App` and `Domains`.
- `main.rs`:
  - `create_upload_dir` (fatal on failure), as Go does;
  - `uploads::Uploads::new(..)` in `Domains`;
  - `uploads::cleanup::start(app.clone())`.
- `handlers/mod.rs`: `map.insert` lines for the handlers above.
- `handlers/health.rs`: `checks.account_asset_cleanup` and its degraded rule.
- `users/profile.rs`: `ProfilePatch` gains the upload-only `avatar_animated_url`, `banner_url`, `banner_animated_url` and `clear_banner`. These are not in the PATCH JSON, matching Go's `json:"-"`. `update_profile` applies them, and `shareable()` counts the banner fields, as Go does.
- Widened to `pub(crate)`: `gotime::civil` / `days_from_civil` and `mux::path_clean`.
- `Cargo.toml` / `Cargo.lock`: the `image` crate.
