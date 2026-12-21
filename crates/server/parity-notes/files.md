# File serving (streaming ServeContent): parity notes

Branch `server/w4-files`.

## What changed

- **One shared port of net/http's serveContent.** `crates/server/src/servecontent.rs` holds Go 1.27 `net/http/fs.go`'s serveContent with its helpers: setLastModified, checkPreconditions (If-Match, If-Unmodified-Since, If-None-Match, If-Modified-Since, If-Range), parseRange, http.ParseTime and serveError.
  - It streams the file from disk: `tokio::fs::File`, a seek per range, and 64 KiB reads into a stream body.
  - Content-Length is set explicitly, as Go sets it, so hyper sends a fixed-length body, not a chunked one.
  - Multipart/byteranges bodies are produced part by part: the part header, then a seek and a copy of the range, then the closing boundary. The length is computed up front, as `rangesMIMESize` does.
  - A read error, or a file shorter than its size, ends the body with an error, so the connection closes short of its Content-Length, as Go's does.
  - When the handler set no Content-Type, the type comes from the extension the caller passes (mime.TypeByExtension), else from DetectContentType on the first 512 bytes. It is set after the preconditions, as Go sets it, so a 412 from http.FileServer carries no Content-Type.
  - `Req` carries the request's method, headers, query and request id. `&Ctx` is not Sync, so it cannot be held across an await.
- **`uploads::serve` (UploadDownload.Serve)** now opens the file and stats the handle. It reads at most 512 bytes to sniff and rewinds, then hands the open file to `serve_content`. Before this change it read the whole file into memory.
  - A read or rewind failure answers 500 `failed to read file` / `failed to rewind file` with code INTERNAL, as `pkg.ErrorCtx` does. Before, it answered 404.
  - Every header the Go handler sets is unchanged: Cache-Control, X-Content-Type-Options, Content-Type, Content-Disposition, and the CSP `sandbox`.
- **`landing` (landingHandler's http.FileServer)** now opens the file with tokio and stats the handle (Dir.Open + f.Stat), then streams it through `serve_content`. Before, it read the whole file. The redirects, the directory listing and the Dir.Open name rules are unchanged.
- **Bodyless HEAD answers.** For HEAD, Go sends a 304 or a 412 without a Content-Length. axum added `Content-Length: 0` to these, because the empty body has a known size. They now get an empty body of unknown size, and hyper sends neither a length nor chunking: `servecontent::no_body`.
  - The same applies to the landing directory listing's own If-Modified-Since 304.
  - GET answers are unchanged: a 412 keeps `Content-Length: 0` and a 304 has none, as in Go.
- **Other file paths.**
  - `DataExport.DownloadAttachments` already streamed, and Go uses `io.Copy` there (not ServeContent: no ranges), so it is unchanged.
  - Go's third FileServer, the embedded SPA in `serveFrontend`, has no Rust counterpart. Go serves it for paths outside `/api/` and `/static/` when a frontend is embedded in the binary (`main.go`, `initFrontendFS`). The same Go handler answers crawlers on invite links (`serveInviteOG`). With `HICHAT_PPROF=1` Go also serves pprof under `/debug/`. Rust has none of the three.
  - No other Rust path serves a file body.
- **`Cargo.toml`.** tokio gains the `fs` and `io-util` features. No new crates, and the lock file is unchanged.

## path-ids.mjs

The script built its handler set with `"[A-Z][A-Za-z]*\.[A-Za-z]+"`. That missed two kinds of name:
- names with a lower-case receiver or more than one dot (`d.botHandler.*`);
- names with a digit (`DM.ToggleE2EE`, `E2EE.*`).

It now takes every name passed to `map.insert(`. That covers 229 routes with path wildcards, up from 210; the 19 new ones are the bot, application, E2EE group-session and DM E2EE routes. They answer identically in Go and Rust, so no Rust change was needed.

## Parity results (Go on 9520/9524/9530, Rust on 9521/9525/9531)

| Script | Result |
|---|---|
| `contract/parity/ranges.mjs` (new) | identical |
| `contract/parity/landing.mjs` | identical |
| `contract/parity/uploads-serve.mjs` | identical |
| `contract/parity/uploads-expressions.mjs` | identical |
| `contract/parity/uploads-cleanup.mjs` | identical |
| `contract/parity/media-uploads.mjs` | identical |
| `contract/parity/export.mjs` | identical |
| `contract/parity/uploads-avatar.mjs` | on this branch, only the wallpaper stale-cache file listing (see uploads.md); the identity cache closed it later (perf.md) |
| `contract/parity/path-ids.mjs` | only the known Windows 30-vs-31-second cooldown text (2 lines) |

`ranges.mjs` covers four targets:
- a 200 KB landing file with no extension type (sniffed), and a 150 KB `.mp4` landing file;
- a 180 KB public avatar (inline PNG), and a 200 KB channel attachment (octet-stream, attachment + sandbox) read with a member's Bearer token.

Each target gets:
- GET and HEAD;
- single ranges: `0-9`, `-5`, `5-`, one across the 64 KiB chunk edge, one near the end, `-0`, an oversized suffix, and an end past the size;
- multi-ranges: small, large, HEAD, overlapping, and a sum larger than the file;
- unsatisfiable single and multi ranges, and invalid ranges (also on HEAD);
- If-Range with the matching date, a stale date, an etag, and garbage;
- If-None-Match with `*` (also on HEAD), with a tag, and with a list;
- If-Modified-Since: same date, later, older, the RFC 850 and ANSI C forms, with a range, and on HEAD;
- If-Match `*` and with a tag (also on HEAD), and If-Unmodified-Since old and same.

It also covers the empty landing and upload files with ranges, a sniffed HTML landing file with a multi-range, the landing directory listing's 304 (GET and HEAD), and the attachment's 401 without credentials.

Compared fields: status, Content-Type, Content-Length, Transfer-Encoding, Content-Range, Accept-Ranges, Last-Modified, Cache-Control, Content-Disposition, X-Content-Type-Options, CSP, Content-Encoding and ETag. Bodies are compared verbatim, or by length and sha256 when long, with the part headers shown. Multipart boundaries are masked as `B` in the header and the body; their length is still compared.

## Known differences

None found in file serving.
