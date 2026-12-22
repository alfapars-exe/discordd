//! What main.go's finalHandler answers outside `/api/` and `/static/` when
//! the binary has a web client: the invite page for crawlers
//! (invite_og.go serveInviteOG) and the client itself (routes_static.go
//! serveFrontend).
//!
//! Go embeds the client at compile time (`//go:embed all:dist` in
//! server/static). This crate has no way to embed a directory without a new
//! dependency, so the client is a directory named by `HICHAT_FRONTEND_DIR`,
//! read once at startup into the same shape as Go's embed.FS:
//!
//! - the set of files and directories is fixed at startup and looked up by
//!   exact, case-sensitive name, like the embedded tree (a server restart
//!   picks up a new build, as a new Go binary does);
//! - what `all:dist` leaves out is left out (cmd/go load.resolveEmbed):
//!   anything that is not a regular file, directories named `.git`, `.hg`,
//!   `.svn` or `.bzr`, directories holding a `go.mod`, names
//!   module.CheckFilePath refuses, and directories with nothing embeddable
//!   in them;
//! - files have no modification time (embed's ModTime is the zero time), so
//!   no Last-Modified is sent and the date preconditions never apply.
//!
//! The file bytes are streamed from disk on each request through
//! crate::servecontent, the port of net/http's serveContent that the other
//! file servers use. Without the variable, or without a non-empty
//! index.html in the directory, there is no client and every request goes
//! to the API mux, as in a Go binary built without one.
//!
//! http.FileServer over that tree is ported as Go 1.27 net/http/fs.go has
//! it: the `/index.html` redirect, the directory redirects, index.html for
//! a directory, the directory listing, localRedirect's 404 for an escaped
//! slash, and no look at the request method.

use crate::goresp;
use crate::landing::{ext, html_escape, path_base, type_by_extension, url_path_string};
use crate::servecontent::{Req, no_body, serve_content};
use crate::web::App;
use axum::body::{Body, Bytes};
use axum::extract::Request;
use axum::http::{HeaderMap, HeaderValue, Response, StatusCode, header};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const NO_STORE: &str = "no-store";
const NO_CACHE: &str = "no-cache";
const IMMUTABLE: &str = "public, max-age=31536000, immutable";

/// One name in the client tree.
enum Entry {
    /// A regular file, read from this path when it is served.
    File(PathBuf),
    /// A directory: its entries (name, is a directory), sorted by name.
    Dir(Vec<(String, bool)>),
}

/// The client build, as embed.FS holds it: slash-separated names relative
/// to the root, "." for the root itself.
struct Dist {
    entries: HashMap<String, Entry>,
    /// index.html with every `"./` turned into `"/` (main.go step 14): Vite
    /// builds with a relative base for Electron, the web needs absolute.
    index_html_web: Bytes,
}

/// The static side of finalHandler.
pub struct Frontend {
    dist: Option<Dist>,
    /// cfg.Email.AppURL (APP_URL), the prefix of the invite page's links.
    app_url: String,
    /// HICHAT_PPROF=1: `/debug/` goes to the API mux (crate::pprof).
    pub pprof: bool,
}

/// What the startup found, for the boot log.
pub struct Loaded {
    pub frontend: Frontend,
    /// Regular files in the tree; 0 without a client.
    pub files: usize,
    /// Names left out that Go's build would have refused (not skipped).
    pub refused: Vec<String>,
}

impl Frontend {
    /// initFrontendFS and the settings finalHandler reads. An unreadable
    /// HICHAT_FRONTEND_DIR is an error: the operator asked for a client.
    pub fn from_env(env: impl Fn(&str) -> Option<String>) -> Result<Loaded, String> {
        let app_url = env("APP_URL").unwrap_or_default();
        let pprof = env("HICHAT_PPROF").as_deref() == Some("1");
        let dir = env("HICHAT_FRONTEND_DIR").unwrap_or_default();
        let mut loaded = Loaded {
            frontend: Frontend {
                dist: None,
                app_url,
                pprof,
            },
            files: 0,
            refused: Vec::new(),
        };
        if dir.is_empty() {
            return Ok(loaded);
        }
        let (dist, files, refused) =
            load(Path::new(&dir)).map_err(|e| format!("HICHAT_FRONTEND_DIR {dir}: {e}"))?;
        loaded.frontend.dist = dist;
        loaded.files = files;
        loaded.refused = refused;
        Ok(loaded)
    }

    /// hasFrontend.
    pub fn has_client(&self) -> bool {
        self.dist.is_some()
    }
}

// ---------------------------------------------------------------- the tree

/// module.CheckFilePath for one path element, then isBadEmbedName's own
/// names. unicode.IsLetter is approximated by `char::is_alphabetic`, which
/// also takes letter-like marks and numerals (no client build has them).
fn is_bad_embed_name(name: &str) -> bool {
    if name.is_empty() || name.bytes().all(|b| b == b'.') || name.ends_with('.') {
        return true;
    }
    let ok = |c: char| {
        if c.is_ascii() {
            c.is_ascii_alphanumeric() || "!#$%&()+,-.=@[]^_{}~ ".contains(c)
        } else {
            c.is_alphabetic()
        }
    };
    if !name.chars().all(ok) {
        return true;
    }
    let short = name.split('.').next().unwrap_or(name);
    const BAD_WINDOWS: [&str; 22] = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    if BAD_WINDOWS.iter().any(|b| b.eq_ignore_ascii_case(short)) {
        return true;
    }
    matches!(name, ".bzr" | ".hg" | ".git" | ".svn")
}

/// The walk `//go:embed all:dist` does. Returns whether `dir` holds any
/// embeddable file; a directory that holds none does not exist in the tree.
fn walk(
    dir: &Path,
    rel: &str,
    entries: &mut HashMap<String, Entry>,
    files: &mut usize,
    refused: &mut Vec<String>,
) -> std::io::Result<bool> {
    let mut children: Vec<(String, bool)> = Vec::new();
    for item in std::fs::read_dir(dir)? {
        let item = item?;
        let kind = item.file_type()?;
        let child_rel = |name: &str| {
            if rel == "." {
                name.to_string()
            } else {
                format!("{rel}/{name}")
            }
        };
        let Ok(name) = item.file_name().into_string() else {
            // Not UTF-8: CheckFilePath refuses it.
            refused.push(child_rel(&item.file_name().to_string_lossy()));
            continue;
        };
        let child = child_rel(&name);
        if is_bad_embed_name(&name) {
            // Go skips such a directory and fails the build on such a
            // file, unless the file is hidden, which it skips too.
            if !kind.is_dir() && !name.starts_with(['.', '_']) {
                refused.push(child);
            }
            continue;
        }
        if kind.is_dir() {
            // A nested module is not part of the package.
            if std::fs::metadata(item.path().join("go.mod")).is_ok() {
                continue;
            }
            if walk(&item.path(), &child, entries, files, refused)? {
                children.push((name, true));
            }
        } else if kind.is_file() {
            entries.insert(child, Entry::File(item.path()));
            *files += 1;
            children.push((name, false));
        }
        // Anything else (a symlink, a device) is not embedded.
    }
    let any = !children.is_empty();
    if any || rel == "." {
        children.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
        entries.insert(rel.to_string(), Entry::Dir(children));
    }
    Ok(any)
}

/// strings.ReplaceAll(index, `"./`, `"/`) on the raw bytes.
fn rewrite_index(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        if raw[i..].starts_with(b"\"./") {
            out.extend_from_slice(b"\"/");
            i += 3;
        } else {
            out.push(raw[i]);
            i += 1;
        }
    }
    out
}

type LoadedDist = (Option<Dist>, usize, Vec<String>);

/// The tree under `root`, or no client when index.html is missing or empty
/// (initFrontendFS's hasFrontend).
fn load(root: &Path) -> std::io::Result<LoadedDist> {
    let mut entries = HashMap::new();
    let mut files = 0;
    let mut refused = Vec::new();
    walk(root, ".", &mut entries, &mut files, &mut refused)?;
    let index = match entries.get("index.html") {
        Some(Entry::File(p)) => std::fs::read(p)?,
        _ => Vec::new(),
    };
    if index.is_empty() {
        return Ok((None, 0, refused));
    }
    let dist = Dist {
        entries,
        index_html_web: Bytes::from(rewrite_index(&index)),
    };
    Ok((Some(dist), files, refused))
}

// ---------------------------------------------------------------- paths

/// io/fs.ValidPath.
fn valid_path(name: &str) -> bool {
    name == "." || name.split('/').all(|e| !matches!(e, "" | "." | ".."))
}

/// path/filepath.IsLocal for a name fs.ValidPath accepted. On Windows a
/// colon or a reserved device name makes the path non-local; elsewhere
/// every valid name is local.
fn is_local(name: &str) -> bool {
    if name.is_empty() || name.starts_with('/') {
        return false;
    }
    if cfg!(windows) {
        if name.starts_with('\\') || name.contains(':') {
            return false;
        }
        if name
            .split(['/', '\\'])
            .any(crate::landing::is_reserved_name)
        {
            return false;
        }
    }
    // Clean, then no leading "..": only reachable with dot elements.
    let mut depth = 0i32;
    let sep: &[char] = if cfg!(windows) { &['/', '\\'] } else { &['/'] };
    for part in name.split(sep) {
        match part {
            "" | "." => {}
            ".." => {
                depth -= 1;
                if depth < 0 {
                    return false;
                }
            }
            _ => depth += 1,
        }
    }
    true
}

/// net/url validEncoded(s, encodePath): no byte that escaping would change.
fn valid_encoded_path(raw: &str) -> bool {
    raw.bytes().all(|c| {
        c.is_ascii_alphanumeric()
            || matches!(
                c,
                b'!' | b'$'
                    | b'&'
                    | b'\''
                    | b'('
                    | b')'
                    | b'*'
                    | b'+'
                    | b','
                    | b';'
                    | b'='
                    | b':'
                    | b'@'
                    | b'['
                    | b']'
                    | b'%'
                    | b'-'
                    | b'_'
                    | b'.'
                    | b'~'
                    | b'/'
            )
    })
}

/// Whether r.URL.EscapedPath() holds an escaped slash. It is the path as
/// sent when that is a valid encoding; otherwise Go re-escapes the decoded
/// path, which never yields `%2F`.
fn escaped_slash(raw_path: &str) -> bool {
    (raw_path.contains("%2f") || raw_path.contains("%2F")) && valid_encoded_path(raw_path)
}

// ---------------------------------------------------------------- bodies

/// net/http's bufferBeforeChunkingSize.
const WRITE_BUFFER: usize = 2048;

/// bufio.Writer over net/http's chunk writer: the flushes these Writes
/// cause before the handler returns, and what is still buffered then. A
/// write that does not fit fills the buffer and flushes it; on an empty
/// buffer it goes straight through, whole.
fn buffer_writes(writes: &[&[u8]]) -> (Vec<Bytes>, Vec<u8>) {
    let mut chunks: Vec<Bytes> = Vec::new();
    let mut buf: Vec<u8> = Vec::new();
    for w in writes {
        let mut p: &[u8] = w;
        while p.len() > WRITE_BUFFER - buf.len() {
            if buf.is_empty() {
                chunks.push(Bytes::copy_from_slice(p));
                p = &[];
            } else {
                let n = WRITE_BUFFER - buf.len();
                buf.extend_from_slice(&p[..n]);
                p = &p[n..];
                chunks.push(Bytes::from(std::mem::take(&mut buf)));
            }
        }
        buf.extend_from_slice(p);
    }
    (chunks, buf)
}

/// The answer net/http gives for a handler that sets `headers` and then
/// makes these Writes, without a Content-Length of its own: what fits the
/// 2048-byte buffer is sent with its length, anything longer goes out
/// chunked, one chunk per flush. A HEAD gets the length only when it fits
/// (and is not empty), and never a body.
pub(crate) fn go_writes(
    method: &str,
    status: StatusCode,
    mut headers: HeaderMap,
    writes: &[&[u8]],
) -> Response<Body> {
    let (mut chunks, buf) = buffer_writes(writes);
    let head = method == "HEAD";
    let body = if chunks.is_empty() {
        if !head || !buf.is_empty() {
            headers.insert(header::CONTENT_LENGTH, HeaderValue::from(buf.len()));
        }
        if head {
            // The length, when known, is in the header already.
            if buf.is_empty() {
                no_body(method)
            } else {
                Body::empty()
            }
        } else {
            Body::from(buf)
        }
    } else if head {
        no_body(method)
    } else {
        if !buf.is_empty() {
            chunks.push(Bytes::from(buf));
        }
        Body::from_stream(futures_util::stream::iter(
            chunks.into_iter().map(Ok::<_, std::io::Error>),
        ))
    };
    let mut res = Response::new(body);
    *res.status_mut() = status;
    *res.headers_mut() = headers;
    res
}

fn cache(value: &'static str) -> HeaderMap {
    let mut h = HeaderMap::new();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static(value));
    h
}

/// http.NotFound after the handler set Cache-Control (http.Error keeps it).
fn not_found(cache_control: Option<&'static str>) -> Response<Body> {
    let mut res = goresp::http_error(StatusCode::NOT_FOUND, "404 page not found");
    if let Some(v) = cache_control {
        res.headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static(v));
    }
    res
}

// ---------------------------------------------------------------- crawlers

const CRAWLERS: [&str; 10] = [
    "whatsapp",
    "telegrambot",
    "twitterbot",
    "facebookexternalhit",
    "facebot",
    "linkedinbot",
    "slackbot",
    "discordbot",
    "googlebot",
    "bingbot",
];

/// strings.ToLower: unicode.ToLower rune by rune. Rust lowers U+0130 to two
/// chars where Go's table gives a plain "i".
fn go_to_lower(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c == '\u{130}' {
            out.push('i');
        } else {
            out.extend(c.to_lowercase());
        }
    }
    out
}

/// invite_og.go isCrawler on r.UserAgent() (the first User-Agent header).
fn is_crawler(headers: &HeaderMap) -> bool {
    let ua = headers
        .get(header::USER_AGENT)
        .map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned())
        .unwrap_or_default();
    let lower = go_to_lower(&ua);
    CRAWLERS.iter().any(|p| lower.contains(p))
}

/// invitePathRe: `^/invite/([a-f0-9]{16})$`.
fn invite_code(path: &str) -> Option<&str> {
    let code = path.strip_prefix("/invite/")?;
    (code.len() == 16 && code.bytes().all(|b| matches!(b, b'a'..=b'f' | b'0'..=b'9')))
        .then_some(code)
}

/// html.EscapeString.
fn escape(s: &str) -> String {
    html_escape(s)
}

/// What inviteSvc.GetPreview returned.
struct Preview {
    server_name: String,
    icon_url: Option<String>,
    member_count: i64,
}

const INVALID_INVITE: &str = "<!DOCTYPE html><html><head>\n\
<meta property=\"og:title\" content=\"HiChat! \u{2014} Davet\">\n\
<meta property=\"og:description\" content=\"Bu davet ge\u{e7}ersiz veya s\u{fc}resi dolmu\u{15f}\">\n\
<meta property=\"og:site_name\" content=\"HiChat!\">\n\
</head><body></body></html>";

/// The writes serveInviteOG makes, in its order (each Fprintf is one).
fn invite_page(preview: Option<&Preview>, app_url: &str, path: &str) -> Vec<Vec<u8>> {
    let Some(p) = preview else {
        return vec![INVALID_INVITE.as_bytes().to_vec()];
    };
    let title = escape(&p.server_name);
    let description = format!("{} members", p.member_count);
    let image_url = match p.icon_url.as_deref() {
        Some(icon) if !icon.is_empty() => format!("{app_url}{icon}"),
        _ if !app_url.is_empty() => format!("{app_url}/hlogo.png"),
        _ => String::new(),
    };
    let invite_url = format!("{app_url}{path}");
    let mut writes = vec![
        format!(
            "<!DOCTYPE html>\n<html>\n<head>\n<meta charset=\"utf-8\">\n\
<meta property=\"og:type\" content=\"website\">\n\
<meta property=\"og:site_name\" content=\"HiChat!\">\n\
<meta property=\"og:title\" content=\"{title}\">\n\
<meta property=\"og:description\" content=\"{description}\">\n\
<meta property=\"og:url\" content=\"{}\">",
            escape(&invite_url)
        )
        .into_bytes(),
    ];
    if !image_url.is_empty() {
        writes.push(
            format!(
                "\n<meta property=\"og:image\" content=\"{}\">",
                escape(&image_url)
            )
            .into_bytes(),
        );
    }
    writes.push(
        format!(
            "\n<meta name=\"twitter:card\" content=\"summary\">\n\
<meta name=\"twitter:title\" content=\"{title}\">\n\
<meta name=\"twitter:description\" content=\"{description}\">"
        )
        .into_bytes(),
    );
    if !image_url.is_empty() {
        writes.push(
            format!(
                "\n<meta name=\"twitter:image\" content=\"{}\">",
                escape(&image_url)
            )
            .into_bytes(),
        );
    }
    writes.push(b"\n</head>\n<body></body>\n</html>".to_vec());
    writes
}

/// serveInviteOG for a path that matched: the preview's page, or the
/// "invalid invite" page for any lookup failure. Always 200.
async fn invite_og(app: &Arc<App>, method: &str, path: &str, code: &str) -> Response<Body> {
    // The JSON the public preview route answers with; parsed back here so
    // the lookup stays the one servers::invites has.
    // Go drops GetPreview's error here, so a failed lookup is not printed.
    let preview = app
        .servers
        .invite_preview_unlogged(code)
        .await
        .and_then(|json| serde_json::from_str::<serde_json::Value>(&json).ok())
        .map(|v| Preview {
            server_name: v["server_name"].as_str().unwrap_or_default().to_string(),
            icon_url: v["server_icon_url"].as_str().map(str::to_string),
            member_count: v["member_count"].as_i64().unwrap_or_default(),
        });
    let writes = invite_page(preview.as_ref(), &app.frontend.app_url, path);
    let parts: Vec<&[u8]> = writes.iter().map(Vec::as_slice).collect();
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    go_writes(method, StatusCode::OK, headers, &parts)
}

// ---------------------------------------------------------------- serving

/// setStaticCacheHeaders.
fn static_cache(name: &str) -> &'static str {
    if name.starts_with("assets/") {
        IMMUTABLE
    } else {
        NO_CACHE
    }
}

/// localRedirect: 301 to a relative Location with the raw query kept, or
/// 404 when the request path has an escaped slash.
fn local_redirect(
    req: Req<'_>,
    raw_path: &str,
    cache_control: &'static str,
    new_path: &str,
) -> Response<Body> {
    if escaped_slash(raw_path) {
        return not_found(Some(cache_control));
    }
    let mut location = new_path.to_string();
    if let Some(q) = req.query
        && !q.is_empty()
    {
        location.push('?');
        location.push_str(q);
    }
    let mut headers = cache(cache_control);
    if let Ok(v) = HeaderValue::from_str(&location) {
        headers.insert(header::LOCATION, v);
    }
    // WriteHeader alone: a GET gets `Content-Length: 0`, a HEAD no length.
    let mut res = Response::new(no_body(req.method));
    *res.status_mut() = StatusCode::MOVED_PERMANENTLY;
    *res.headers_mut() = headers;
    res
}

/// dirList for a directory of the tree. It has no modification time, so
/// there is no Last-Modified and no 304.
fn dir_list(
    req: Req<'_>,
    cache_control: &'static str,
    children: &[(String, bool)],
) -> Response<Body> {
    let mut writes: Vec<Vec<u8>> = vec![
        b"<!doctype html>\n".to_vec(),
        b"<meta name=\"viewport\" content=\"width=device-width\">\n".to_vec(),
        b"<pre>\n".to_vec(),
    ];
    for (name, is_dir) in children {
        let name = if *is_dir {
            format!("{name}/")
        } else {
            name.clone()
        };
        writes.push(
            format!(
                "<a href=\"{}\">{}</a>\n",
                url_path_string(&name),
                html_escape(&name)
            )
            .into_bytes(),
        );
    }
    writes.push(b"</pre>\n".to_vec());
    let parts: Vec<&[u8]> = writes.iter().map(Vec::as_slice).collect();
    let mut headers = cache(cache_control);
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    go_writes(req.method, StatusCode::OK, headers, &parts)
}

/// toHTTPError for a file of the tree that can no longer be opened;
/// serveError drops the Cache-Control the handler set.
fn open_error(e: &std::io::Error) -> Response<Body> {
    use std::io::ErrorKind;
    match e.kind() {
        ErrorKind::NotFound => goresp::http_error(StatusCode::NOT_FOUND, "404 page not found"),
        ErrorKind::PermissionDenied => goresp::http_error(StatusCode::FORBIDDEN, "403 Forbidden"),
        _ => goresp::http_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "500 Internal Server Error",
        ),
    }
}

/// http.FileServer(http.FS(frontendFS)).ServeHTTP: serveFile(w, r, fs,
/// path.Clean(r.URL.Path), redirect=true). `url` is r.URL.Path, `raw_path`
/// the path as sent.
async fn file_server(
    dist: &Dist,
    req: Req<'_>,
    url: &str,
    raw_path: &str,
    cache_control: &'static str,
) -> Response<Body> {
    if url.ends_with("/index.html") {
        return local_redirect(req, raw_path, cache_control, "./");
    }
    let clean = crate::mux::path_clean(url);
    // ioFS.Open: "/" is the root, any other name loses its leading slash.
    let name = if clean == "/" { "." } else { &clean[1..] };
    let Some(mut entry) = dist.entries.get(name) else {
        // mapOpenError to 404; serveError drops Cache-Control.
        return goresp::http_error(StatusCode::NOT_FOUND, "404 page not found");
    };
    let mut file_name = path_base(name);
    match entry {
        Entry::Dir(_) => {
            if !url.ends_with('/') {
                return local_redirect(
                    req,
                    raw_path,
                    cache_control,
                    &format!("{}/", path_base(url)),
                );
            }
        }
        Entry::File(_) => {
            if url.ends_with('/') {
                let base = path_base(url);
                if base == "/" || base == "." {
                    return goresp::http_error(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "http: attempting to traverse a non-directory",
                    );
                }
                return local_redirect(req, raw_path, cache_control, &format!("../{base}"));
            }
        }
    }
    if matches!(entry, Entry::Dir(_)) {
        // index.html stands in for its directory.
        let index = if name == "." {
            "index.html".to_string()
        } else {
            format!("{name}/index.html")
        };
        if let Some(found) = dist.entries.get(&index) {
            entry = found;
            file_name = "index.html".to_string();
        }
    }
    let disk = match entry {
        Entry::Dir(children) => return dir_list(req, cache_control, children),
        Entry::File(disk) => disk,
    };
    let file = match tokio::fs::File::open(disk).await {
        Ok(f) => f,
        Err(e) => return open_error(&e),
    };
    let size = match file.metadata().await {
        Ok(m) if m.is_file() => m.len(),
        Ok(_) => {
            return goresp::http_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "500 Internal Server Error",
            );
        }
        Err(e) => return open_error(&e),
    };
    let ext_type = type_by_extension(ext(&file_name));
    serve_content(req, cache(cache_control), &ext_type, None, file, size).await
}

/// routes_static.go serveFrontend. `url` is r.URL.Path.
async fn serve_frontend(dist: &Dist, req: Req<'_>, url: &str, raw_path: &str) -> Response<Body> {
    let mut name = url.strip_prefix('/').unwrap_or(url);
    if name.is_empty() {
        name = "index.html";
    }
    // A trailing slash is client navigation; only that one is removed.
    let name = name.strip_suffix('/').unwrap_or(name);
    if !valid_path(name) || !is_local(name) || name.contains(['\\', '\0']) {
        return not_found(Some(NO_STORE));
    }
    if dist.entries.contains_key(name) {
        return file_server(dist, req, url, raw_path, static_cache(name)).await;
    }
    // A stale hashed bundle must fail as a resource, not load the page.
    if name.starts_with("assets/") {
        return not_found(Some(NO_STORE));
    }
    if dist.index_html_web.is_empty() {
        return not_found(None);
    }
    let mut headers = cache(NO_CACHE);
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    go_writes(req.method, StatusCode::OK, headers, &[&dist.index_html_web])
}

/// finalHandler's choice: whether the request is answered here (the invite
/// page or the client, without CORS) and not by the API mux. Never without
/// a client; with one, everything outside the WebSocket paths, `/api/`,
/// `/static/` and (with pprof on) `/debug/`, judged on r.URL.Path.
pub fn handles(app: &App, request: &Request) -> bool {
    let fe = &app.frontend;
    if fe.dist.is_none() {
        return false;
    }
    let url = crate::mux::path_unescape(request.uri().path());
    !(is_api_path(&url) || (fe.pprof && url.starts_with("/debug/")))
}

fn is_api_path(url: &str) -> bool {
    matches!(
        url,
        "/ws" | "/api/internal/music-worker/control" | "/api/internal/music-worker/job"
    ) || url.starts_with("/api/")
        || url.starts_with("/static/")
}

/// The answer for a request `handles` took: serveInviteOG for a crawler on
/// an invite path, serveFrontend for everything else.
pub async fn serve(app: &Arc<App>, request: Request, request_id: &str) -> Response<Body> {
    let Some(dist) = &app.frontend.dist else {
        return not_found(None);
    };
    let raw_path = request.uri().path().to_string();
    // r.URL.Path.
    let url = crate::mux::path_unescape(&raw_path);
    let (parts, body) = request.into_parts();
    let method = parts.method.as_str().to_string();
    let query = parts.uri.query().map(str::to_string);
    let req = Req {
        method: &method,
        headers: &parts.headers,
        query: query.as_deref(),
        request_id,
    };
    let res = match invite_code(&url) {
        Some(code) if is_crawler(&parts.headers) => invite_og(app, &method, &url, code).await,
        _ => serve_frontend(dist, req, &url, &raw_path).await,
    };
    // Neither handler reads the request body.
    let mut request = Request::from_parts(parts, body);
    crate::web::finish_unread(&mut request, res).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(res: &Response<Body>, name: &str) -> String {
        res.headers()
            .get(name)
            .map(|v| v.to_str().unwrap().to_string())
            .unwrap_or_default()
    }

    async fn body(res: Response<Body>) -> Vec<u8> {
        axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec()
    }

    fn temp_tree(name: &str, files: &[(&str, &[u8])]) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "hichat-frontend-test-{name}-{}",
            uuid::Uuid::new_v4()
        ));
        for (rel, data) in files {
            let p = root.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, data).unwrap();
        }
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    fn req<'a>(method: &'a str, headers: &'a HeaderMap, query: Option<&'a str>) -> Req<'a> {
        Req {
            method,
            headers,
            query,
            request_id: "",
        }
    }

    #[test]
    fn embed_names() {
        for ok in [
            "index.html",
            ".hidden",
            "_under",
            ".well-known",
            "a b#c%25d&e.txt",
            "(p) [b] {c}.txt",
            "t\u{fc}rk\u{e7}e.json",
            "plus+eq=at@.txt",
            "nul2",
            "COM10.js",
        ] {
            assert!(!is_bad_embed_name(ok), "{ok}");
        }
        for bad in [
            "",
            ".",
            "..",
            "...",
            "trailing.",
            "semi;colon",
            "quo'te",
            "st*r",
            "back`tick",
            "emoji\u{1F600}",
            "digit\u{0661}",
            "NUL",
            "nul.txt",
            "Com1.tar.gz",
            "lpt9",
            ".git",
            ".svn",
            ".hg",
            ".bzr",
        ] {
            assert!(is_bad_embed_name(bad), "{bad}");
        }
    }

    #[test]
    fn api_paths() {
        for api in [
            "/ws",
            "/api/",
            "/api/x",
            "/static/",
            "/static/landing/a.css",
            "/api/internal/music-worker/job",
        ] {
            assert!(is_api_path(api), "{api}");
        }
        // The prefixes need their slash: these are client routes.
        for client in [
            "/",
            "/api",
            "/static",
            "/wsx",
            "/ws/",
            "/apix/y",
            "/debug/pprof/",
            "/x/api/y",
        ] {
            assert!(!is_api_path(client), "{client}");
        }
    }

    #[test]
    fn index_rewrite() {
        assert_eq!(
            rewrite_index(b"<a href=\"./x\" src='./y' data=\"../z\" q=\"./\">\"./\"./"),
            b"<a href=\"/x\" src='./y' data=\"../z\" q=\"/\">\"/\"/".to_vec()
        );
        assert_eq!(rewrite_index(b"\"."), b"\".".to_vec());
        assert_eq!(rewrite_index(b"\xff\"./\xfe"), b"\xff\"/\xfe".to_vec());
    }

    #[test]
    fn path_rules() {
        for ok in [".", "a", "a/b", "...", "a b", ".hidden/x", "assets/x.js"] {
            assert!(valid_path(ok) && is_local(ok), "{ok}");
        }
        for bad in [
            "", "/", "a/", "/a", "a//b", "./a", "a/.", "..", "a/../b", "a/..",
        ] {
            assert!(!valid_path(bad), "{bad}");
        }
        assert!(!is_local(""));
        assert!(!is_local("/abs"));
        assert!(!is_local(".."));
        assert!(!is_local("a/../../b"));
        assert!(is_local("a/../b"));
        assert_eq!(is_local("a:b"), !cfg!(windows));
        assert_eq!(is_local("C:"), !cfg!(windows));
        assert_eq!(is_local("NUL"), !cfg!(windows));
        assert_eq!(is_local("x/com1/y"), !cfg!(windows));
        assert_eq!(is_local("conin$"), !cfg!(windows));
        assert!(is_local("console"));
        assert!(is_local("COM0"));

        assert!(escaped_slash("/robots.txt%2f"));
        assert!(escaped_slash("/a%2Fb/"));
        assert!(!escaped_slash("/a/b/"));
        // Not a valid encoding as sent: Go re-escapes the decoded path.
        assert!(!escaped_slash("/a b%2f"));
        assert!(!escaped_slash("/a{b}%2F"));
        assert!(!escaped_slash("/a\\b%2f"));
        assert!(escaped_slash("/a[b]!$&'()*+,;=:@~%2f"));
    }

    #[test]
    fn crawler_agents() {
        let with = |ua: &'static [u8]| {
            let mut h = HeaderMap::new();
            h.insert(header::USER_AGENT, HeaderValue::from_bytes(ua).unwrap());
            is_crawler(&h)
        };
        assert!(with(b"WhatsApp/2.23"));
        assert!(with(b"Mozilla/5.0 (compatible; Googlebot/2.1)"));
        assert!(with(b"xXbInGbOtXx"));
        assert!(with(b"TelegramBot (like TwitterBot)"));
        assert!(with(b"facebookexternalhit/1.1"));
        assert!(with(b"Facebot"));
        assert!(with(b"LinkedInBot/1.0"));
        assert!(with(b"Slackbot-LinkExpanding 1.0"));
        assert!(with(b"Discordbot/2.0"));
        // unicode.ToLower: the Kelvin sign and the dotted capital I.
        assert!(with("Slac\u{212A}bot".as_bytes()));
        assert!(with("TW\u{130}TTERBOT".as_bytes()));
        assert!(with(b"\xff\xfeTwitterbot\xff"));
        assert!(!with(b"Mozilla/5.0 Chrome/131.0 Safari/537.36"));
        assert!(!with(b"curl/8.5.0"));
        assert!(!with(b"whats app"));
        assert!(!with(b""));
        assert!(!is_crawler(&HeaderMap::new()));
        // r.UserAgent() is the first header only.
        let mut two = HeaderMap::new();
        two.append(header::USER_AGENT, HeaderValue::from_static("Mozilla/5.0"));
        two.append(header::USER_AGENT, HeaderValue::from_static("Googlebot"));
        assert!(!is_crawler(&two));
    }

    #[test]
    fn invite_paths() {
        assert_eq!(
            invite_code("/invite/0123456789abcdef"),
            Some("0123456789abcdef")
        );
        for bad in [
            "/invite/0123456789abcde",
            "/invite/0123456789abcdef0",
            "/invite/0123456789ABCDEF",
            "/invite/0123456789abcdeg",
            "/invite/0123456789abcdef/",
            "/invite/0123456789abcdef\n",
            "/x/invite/0123456789abcdef",
            "/invites/0123456789abcdef",
            "/invite/",
            "/invite",
            "invite/0123456789abcdef",
            "/invite/01234567\u{e9}9abcdef",
        ] {
            assert_eq!(invite_code(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn invite_pages() {
        let page = |p: Option<&Preview>, app: &str, path: &str| {
            String::from_utf8(invite_page(p, app, path).concat()).unwrap()
        };
        assert_eq!(
            page(None, "https://x", "/invite/0123456789abcdef"),
            "<!DOCTYPE html><html><head>\n<meta property=\"og:title\" content=\"HiChat! \u{2014} Davet\">\n<meta property=\"og:description\" content=\"Bu davet ge\u{e7}ersiz veya s\u{fc}resi dolmu\u{15f}\">\n<meta property=\"og:site_name\" content=\"HiChat!\">\n</head><body></body></html>"
        );
        let with_icon = Preview {
            server_name: "A <b>\"x\"</b> & 'y'".into(),
            icon_url: Some("/api/uploads/i \"1\".png".into()),
            member_count: 3,
        };
        assert_eq!(
            page(
                Some(&with_icon),
                "https://app.example",
                "/invite/0123456789abcdef"
            ),
            "<!DOCTYPE html>\n<html>\n<head>\n<meta charset=\"utf-8\">\n<meta property=\"og:type\" content=\"website\">\n<meta property=\"og:site_name\" content=\"HiChat!\">\n<meta property=\"og:title\" content=\"A &lt;b&gt;&#34;x&#34;&lt;/b&gt; &amp; &#39;y&#39;\">\n<meta property=\"og:description\" content=\"3 members\">\n<meta property=\"og:url\" content=\"https://app.example/invite/0123456789abcdef\">\n<meta property=\"og:image\" content=\"https://app.example/api/uploads/i &#34;1&#34;.png\">\n<meta name=\"twitter:card\" content=\"summary\">\n<meta name=\"twitter:title\" content=\"A &lt;b&gt;&#34;x&#34;&lt;/b&gt; &amp; &#39;y&#39;\">\n<meta name=\"twitter:description\" content=\"3 members\">\n<meta name=\"twitter:image\" content=\"https://app.example/api/uploads/i &#34;1&#34;.png\">\n</head>\n<body></body>\n</html>"
        );
        let plain = Preview {
            server_name: "Plain".into(),
            icon_url: None,
            member_count: 0,
        };
        // No icon: the app's logo with an APP_URL, no image without one.
        assert!(page(Some(&plain), "https://app.example", "/invite/x").contains(
            "<meta property=\"og:image\" content=\"https://app.example/hlogo.png\">\n<meta name=\"twitter:card\""
        ));
        let bare = page(Some(&plain), "", "/invite/x");
        assert!(!bare.contains("image"));
        assert!(bare.contains(
            "<meta property=\"og:url\" content=\"/invite/x\">\n<meta name=\"twitter:card\""
        ));
        // An empty icon counts as none; an icon without APP_URL stays relative.
        let empty = Preview {
            icon_url: Some(String::new()),
            ..plain
        };
        assert!(!page(Some(&empty), "", "/invite/x").contains("image"));
        assert!(
            page(Some(&with_icon), "", "/invite/x")
                .contains("og:image\" content=\"/api/uploads/i &#34;1&#34;.png\"")
        );
        assert_eq!(invite_page(Some(&with_icon), "", "/p").len(), 5);
        assert_eq!(invite_page(Some(&empty), "", "/p").len(), 3);
    }

    #[tokio::test]
    async fn write_buffering() {
        let h = HeaderMap::new;
        // What fits the buffer has a length; a HEAD too, unless it is empty.
        let res = go_writes("GET", StatusCode::OK, h(), &[b"ab", b"cd"]);
        assert_eq!(text(&res, "content-length"), "4");
        assert_eq!(body(res).await, b"abcd");
        let res = go_writes("HEAD", StatusCode::OK, h(), &[b"ab", b"cd"]);
        assert_eq!(text(&res, "content-length"), "4");
        assert!(body(res).await.is_empty());
        let res = go_writes("HEAD", StatusCode::OK, h(), &[]);
        assert_eq!(text(&res, "content-length"), "");
        let res = go_writes("GET", StatusCode::OK, h(), &[]);
        assert_eq!(text(&res, "content-length"), "0");
        let exact = vec![b'x'; WRITE_BUFFER];
        let res = go_writes("GET", StatusCode::OK, h(), &[&exact]);
        assert_eq!(text(&res, "content-length"), "2048");
        // One byte more is chunked: no length, on GET and on HEAD.
        let over = vec![b'x'; WRITE_BUFFER + 1];
        let res = go_writes("GET", StatusCode::OK, h(), &[&over]);
        assert_eq!(text(&res, "content-length"), "");
        assert_eq!(body(res).await.len(), 2049);
        let res = go_writes("HEAD", StatusCode::OK, h(), &[&over]);
        assert_eq!(text(&res, "content-length"), "");
        assert!(body(res).await.is_empty());
        let res = go_writes("GET", StatusCode::OK, h(), &[&exact, b"y"]);
        assert_eq!(text(&res, "content-length"), "");
        assert_eq!(body(res).await.len(), 2049);
    }

    #[test]
    fn chunk_boundaries_follow_bufio() {
        let sizes = |writes: &[usize]| -> (Vec<usize>, usize) {
            let data: Vec<Vec<u8>> = writes.iter().map(|n| vec![7u8; *n]).collect();
            let parts: Vec<&[u8]> = data.iter().map(Vec::as_slice).collect();
            let (chunks, rest) = buffer_writes(&parts);
            (chunks.iter().map(Bytes::len).collect(), rest.len())
        };
        assert_eq!(sizes(&[2048]), (vec![], 2048));
        assert_eq!(sizes(&[2810]), (vec![2810], 0));
        assert_eq!(sizes(&[1000, 1000, 1000]), (vec![2048], 952));
        assert_eq!(sizes(&[10, 5000]), (vec![2048, 2962], 0));
        assert_eq!(sizes(&[10, 4000]), (vec![2048], 1962));
        assert_eq!(sizes(&[2048, 1]), (vec![2048], 1));
        assert_eq!(sizes(&[0, 5, 0]), (vec![], 5));
    }

    #[tokio::test]
    async fn tree_and_serving() {
        let root = temp_tree(
            "serve",
            &[
                ("index.html", b"<script src=\"./assets/a.js\"></script>"),
                ("assets/a.js", b"export {};\n"),
                ("assets/UP.js", b"up\n"),
                ("sub/index.html", b"sub"),
                ("only/x.txt", b"x"),
                ("only/a&b.txt", b"y"),
                (".git/config", b"vcs"),
                ("mod/go.mod", b"module x\n"),
                ("mod/file.txt", b"nested"),
                ("bad;dir/in.txt", b"z"),
                ("bad;file.txt", b"z"),
                ("_bad;hidden", b"z"),
                ("robots.txt", b"User-agent: *\n"),
            ],
        );
        std::fs::create_dir_all(root.join("empty/inner")).unwrap();
        let (dist, files, refused) = load(&root).unwrap();
        let dist = dist.unwrap();
        assert_eq!(files, 7);
        assert_eq!(refused, vec!["bad;file.txt".to_string()]);
        for gone in [
            ".git",
            ".git/config",
            "mod",
            "mod/file.txt",
            "bad;dir",
            "empty",
            "empty/inner",
            "bad;file.txt",
            "_bad;hidden",
            "assets/up.js",
        ] {
            assert!(!dist.entries.contains_key(gone), "{gone}");
        }
        assert_eq!(
            &dist.index_html_web[..],
            b"<script src=\"/assets/a.js\"></script>"
        );
        match &dist.entries["."] {
            Entry::Dir(c) => assert_eq!(
                c.iter().map(|(n, d)| (n.as_str(), *d)).collect::<Vec<_>>(),
                vec![
                    ("assets", true),
                    ("index.html", false),
                    ("only", true),
                    ("robots.txt", false),
                    ("sub", true)
                ]
            ),
            Entry::File(_) => panic!("root is a file"),
        }

        let none = HeaderMap::new();
        let get = |url: &'static str| {
            let dist = &dist;
            let none = &none;
            async move { serve_frontend(dist, req("GET", none, None), url, url).await }
        };
        // "/" serves the index as built; navigation gets the rewritten one.
        let res = get("/").await;
        assert_eq!(
            (res.status(), text(&res, "cache-control")),
            (StatusCode::OK, NO_CACHE.to_string())
        );
        assert_eq!(text(&res, "last-modified"), "");
        assert_eq!(body(res).await, b"<script src=\"./assets/a.js\"></script>");
        let res = get("/channels/a/b/").await;
        assert_eq!(text(&res, "content-type"), "text/html; charset=utf-8");
        assert_eq!(text(&res, "cache-control"), NO_CACHE);
        assert_eq!(text(&res, "content-length"), "36");
        assert_eq!(body(res).await, b"<script src=\"/assets/a.js\"></script>");
        // Assets are immutable; a missing one is a 404 that is not stored.
        let res = get("/assets/a.js").await;
        assert_eq!(text(&res, "cache-control"), IMMUTABLE);
        assert_eq!(text(&res, "accept-ranges"), "bytes");
        assert_eq!(body(res).await, b"export {};\n");
        for missing in ["/assets/old.js", "/assets/up.js", "/assets/a.js/x"] {
            let res = get(missing).await;
            assert_eq!(
                (res.status(), text(&res, "cache-control")),
                (StatusCode::NOT_FOUND, NO_STORE.to_string()),
                "{missing}"
            );
            assert_eq!(text(&res, "content-type"), "text/plain; charset=utf-8");
        }
        // Unsafe paths never reach the tree.
        for bad in [
            "/../private",
            "/assets/../../private",
            "//private",
            "/assets//a.js",
            "/assets/bad\0.js",
            "/assets\\a.js",
            "/./index.html",
        ] {
            let res = get(bad).await;
            assert_eq!(
                (res.status(), text(&res, "cache-control")),
                (StatusCode::NOT_FOUND, NO_STORE.to_string()),
                "{bad}"
            );
        }
        // What go:embed leaves out is client navigation.
        for nav in [
            "/.git/config",
            "/mod/file.txt",
            "/bad;dir/in.txt",
            "/empty/",
            "/login",
        ] {
            let res = get(nav).await;
            assert_eq!(res.status(), StatusCode::OK, "{nav}");
            assert_eq!(text(&res, "content-type"), "text/html; charset=utf-8");
        }
        // http.FileServer's redirects.
        for (url, to) in [
            ("/index.html", "./"),
            ("/sub/index.html", "./"),
            ("/sub", "sub/"),
            ("/assets", "assets/"),
            ("/robots.txt/", "../robots.txt"),
            ("/.", "./"),
        ] {
            let res = get(url).await;
            assert_eq!(
                (res.status(), text(&res, "location")),
                (StatusCode::MOVED_PERMANENTLY, to.to_string()),
                "{url}"
            );
            assert_eq!(text(&res, "cache-control"), NO_CACHE);
        }
        let res = serve_frontend(&dist, req("GET", &none, Some("a=1&b")), "/sub", "/sub").await;
        assert_eq!(text(&res, "location"), "sub/?a=1&b");
        // An escaped slash cannot be redirected: 404, Cache-Control kept.
        let res = serve_frontend(
            &dist,
            req("GET", &none, None),
            "/robots.txt/",
            "/robots.txt%2F",
        )
        .await;
        assert_eq!(
            (res.status(), text(&res, "cache-control")),
            (StatusCode::NOT_FOUND, NO_CACHE.to_string())
        );
        // A directory's index.html, else its listing.
        let res = get("/sub/").await;
        assert_eq!(text(&res, "content-type"), "text/html; charset=utf-8");
        assert_eq!(body(res).await, b"sub");
        let res = get("/only/").await;
        assert_eq!(text(&res, "accept-ranges"), "");
        assert_eq!(
            String::from_utf8(body(res).await).unwrap(),
            "<!doctype html>\n<meta name=\"viewport\" content=\"width=device-width\">\n<pre>\n<a href=\"a&b.txt\">a&amp;b.txt</a>\n<a href=\"x.txt\">x.txt</a>\n</pre>\n"
        );
        // The method is not looked at; a HEAD has the headers only.
        let res = serve_frontend(
            &dist,
            req("POST", &none, None),
            "/robots.txt",
            "/robots.txt",
        )
        .await;
        assert_eq!(body(res).await, b"User-agent: *\n");
        let res = serve_frontend(
            &dist,
            req("HEAD", &none, None),
            "/robots.txt",
            "/robots.txt",
        )
        .await;
        assert_eq!(text(&res, "content-length"), "14");
        assert!(body(res).await.is_empty());
        // No modification time: the date conditions do not apply.
        let mut cond = HeaderMap::new();
        cond.insert(
            "if-modified-since",
            HeaderValue::from_static("Fri, 01 Jan 2100 00:00:00 GMT"),
        );
        let res =
            serve_frontend(&dist, req("GET", &cond, None), "/robots.txt", "/robots.txt").await;
        assert_eq!(res.status(), StatusCode::OK);
        let mut range = HeaderMap::new();
        range.insert("range", HeaderValue::from_static("bytes=0-3"));
        let res = serve_frontend(
            &dist,
            req("GET", &range, None),
            "/robots.txt",
            "/robots.txt",
        )
        .await;
        assert_eq!(
            (res.status(), text(&res, "content-range")),
            (StatusCode::PARTIAL_CONTENT, "bytes 0-3/14".to_string())
        );
        assert_eq!(body(res).await, b"User");
        // A file removed after startup: serveError's 404, without the cache header.
        std::fs::remove_file(root.join("robots.txt")).unwrap();
        let res = get("/robots.txt").await;
        assert_eq!(
            (res.status(), text(&res, "cache-control")),
            (StatusCode::NOT_FOUND, String::new())
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn no_index_means_no_client() {
        let root = temp_tree("noindex", &[("assets/a.js", b"x")]);
        assert!(load(&root).unwrap().0.is_none());
        std::fs::write(root.join("index.html"), b"").unwrap();
        assert!(load(&root).unwrap().0.is_none());
        std::fs::write(root.join("index.html"), b"x").unwrap();
        assert!(load(&root).unwrap().0.is_some());
        std::fs::remove_dir_all(&root).unwrap();
        assert!(load(&root).is_err());
        let env = |k: &str| match k {
            "HICHAT_PPROF" => Some("1".to_string()),
            "APP_URL" => Some("https://a".to_string()),
            _ => None,
        };
        let loaded = Frontend::from_env(env).unwrap();
        assert!(loaded.frontend.pprof && !loaded.frontend.has_client());
        assert_eq!(loaded.frontend.app_url, "https://a");
        assert!(
            !Frontend::from_env(|k| (k == "HICHAT_PPROF").then(|| "true".to_string()))
                .unwrap()
                .frontend
                .pprof
        );
        assert!(
            Frontend::from_env(
                |k| (k == "HICHAT_FRONTEND_DIR").then(|| root.to_string_lossy().into_owned())
            )
            .is_err()
        );
    }
}
