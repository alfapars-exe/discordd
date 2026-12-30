//! What main.go's finalHandler answers outside `/api/` and `/static/` when
//! the binary has a web client: the invite page for crawlers
//! (invite_og.go serveInviteOG) and the client itself (routes_static.go
//! serveFrontend).
//!
//! Go embeds the client at compile time (`//go:embed all:dist` in
//! server/static). Here the client comes from one of two places, and is in
//! both cases held in the shape of Go's embed.FS:
//!
//! - `HICHAT_EMBED_FRONTEND_DIR` at build time: build.rs embeds the client
//!   build directory in the binary (`include_bytes!` per file), as Go does.
//!   The file bytes are served from memory.
//! - `HICHAT_FRONTEND_DIR` at run time: a directory read once at startup.
//!   It takes the place of an embedded client when both exist. The file
//!   bytes are streamed from disk on each request.
//!
//! With neither, or without a non-empty index.html, there is no client and
//! every request goes to the API mux, as in a Go binary built without one.
//!
//! Both go through the same walk (frontend_tree.rs) and the same tree
//! builder, so a directory gives the same answers either way:
//!
//! - the set of files and directories is fixed and looked up by exact,
//!   case-sensitive name, like the embedded tree (a server restart picks up
//!   a new directory build, as a new Go binary does);
//! - what `all:dist` leaves out is left out (cmd/go load.resolveEmbed):
//!   anything that is not a regular file, directories named `.git`, `.hg`,
//!   `.svn` or `.bzr`, directories holding a `go.mod`, names
//!   module.CheckFilePath refuses, and directories with nothing embeddable
//!   in them;
//! - files have no modification time (embed's ModTime is the zero time), so
//!   no Last-Modified is sent and the date preconditions never apply.
//!
//! File bodies go through crate::servecontent, the port of net/http's
//! serveContent that the other file servers use.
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
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[path = "frontend_tree.rs"]
mod tree;

/// `EMBEDDED`, written by build.rs.
mod embedded {
    include!(concat!(env!("OUT_DIR"), "/frontend_embed.rs"));
}

const NO_STORE: &str = "no-store";
const NO_CACHE: &str = "no-cache";
const IMMUTABLE: &str = "public, max-age=31536000, immutable";

/// Where a file's bytes are.
#[derive(Clone)]
enum Source {
    /// On disk, opened when the file is served.
    Disk(PathBuf),
    /// In the binary.
    Embedded(&'static [u8]),
}

/// One name in the client tree.
enum Entry {
    /// A regular file.
    File(Source),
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
    /// Only a directory can have them: build.rs stops on such a name.
    pub refused: Vec<String>,
    /// Where the client came from, as the boot line says it: `dir=<path>`
    /// or `source=binary`. Empty without a client.
    pub source: String,
}

impl Frontend {
    /// initFrontendFS and the settings finalHandler reads: the directory
    /// `HICHAT_FRONTEND_DIR` names, else the client embedded in the binary,
    /// else none. An unreadable HICHAT_FRONTEND_DIR is an error: the
    /// operator asked for that client.
    pub fn from_env(env: impl Fn(&str) -> Option<String>) -> Result<Loaded, String> {
        Self::from_sources(env, embedded::EMBEDDED)
    }

    fn from_sources(
        env: impl Fn(&str) -> Option<String>,
        embedded: Option<&'static [(&'static str, &'static [u8])]>,
    ) -> Result<Loaded, String> {
        let app_url = env("APP_URL").unwrap_or_default();
        let pprof = env("HICHAT_PPROF").as_deref() == Some("1");
        let dir = env("HICHAT_FRONTEND_DIR").unwrap_or_default();
        let (dist, files, refused, source) = if !dir.is_empty() {
            let (dist, files, refused) =
                load(Path::new(&dir)).map_err(|e| format!("HICHAT_FRONTEND_DIR {dir}: {e}"))?;
            (dist, files, refused, format!("dir={dir}"))
        } else if let Some(embedded) = embedded {
            let (dist, files) = load_embedded(embedded);
            (dist, files, Vec::new(), "source=binary".to_string())
        } else {
            (None, 0, Vec::new(), String::new())
        };
        Ok(Loaded {
            source: if dist.is_some() {
                source
            } else {
                String::new()
            },
            frontend: Frontend {
                dist,
                app_url,
                pprof,
            },
            files,
            refused,
        })
    }

    /// hasFrontend.
    pub fn has_client(&self) -> bool {
        self.dist.is_some()
    }
}

// ---------------------------------------------------------------- the tree

/// The tree embed.FS holds for these files (slash-separated names, in any
/// order): each file, and every directory that has a file somewhere below
/// it with its entries sorted by name. The root is "." and always exists.
fn tree_of(files: impl IntoIterator<Item = (String, Source)>) -> HashMap<String, Entry> {
    let mut entries: HashMap<String, Entry> = HashMap::new();
    let mut dirs: HashMap<String, BTreeMap<Vec<u8>, (String, bool)>> = HashMap::new();
    dirs.insert(".".to_string(), BTreeMap::new());
    for (name, source) in files {
        // The file is an entry of its directory, that directory of its
        // parent, up to the root.
        let mut child = name.as_str();
        let mut is_dir = false;
        loop {
            let (parent, base) = match child.rsplit_once('/') {
                Some((parent, base)) => (parent, base),
                None => (".", child),
            };
            dirs.entry(parent.to_string())
                .or_default()
                .insert(base.as_bytes().to_vec(), (base.to_string(), is_dir));
            if parent == "." {
                break;
            }
            child = parent;
            is_dir = true;
        }
        entries.insert(name, Entry::File(source));
    }
    for (name, children) in dirs {
        entries.insert(name, Entry::Dir(children.into_values().collect()));
    }
    entries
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

/// The tree over these files, or no client when index.html is missing or
/// empty (initFrontendFS's hasFrontend). `index` is index.html's bytes.
fn dist_of(entries: HashMap<String, Entry>, index: &[u8]) -> Option<Dist> {
    (!index.is_empty()).then(|| Dist {
        entries,
        index_html_web: Bytes::from(rewrite_index(index)),
    })
}

/// The client in the directory `root`.
fn load(root: &Path) -> std::io::Result<LoadedDist> {
    let tree::Walked { files, refused } = tree::walk(root)?;
    let count = files.len();
    let index = match files.iter().find(|(name, _)| name == "index.html") {
        Some((_, path)) => std::fs::read(path)?,
        None => Vec::new(),
    };
    let entries = tree_of(
        files
            .into_iter()
            .map(|(name, path)| (name, Source::Disk(path))),
    );
    match dist_of(entries, &index) {
        Some(dist) => Ok((Some(dist), count, refused)),
        None => Ok((None, 0, refused)),
    }
}

/// The client build.rs put in the binary. Its files went through the same
/// walk at build time.
fn load_embedded(files: &'static [(&'static str, &'static [u8])]) -> (Option<Dist>, usize) {
    let index: &[u8] = files
        .iter()
        .find(|(name, _)| *name == "index.html")
        .map_or(&[], |(_, bytes)| bytes);
    let entries = tree_of(
        files
            .iter()
            .map(|(name, bytes)| (name.to_string(), Source::Embedded(bytes))),
    );
    match dist_of(entries, index) {
        Some(dist) => (Some(dist), files.len()),
        None => (None, 0),
    }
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
    if head {
        crate::logx::handler_wrote(writes.iter().map(|w| w.len()).sum());
    }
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
        if method == "CONNECT" {
            crate::logx::handler_wrote(writes.iter().map(|w| w.len()).sum());
        }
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
    // Go drops GetPreview's error here, so a failed lookup leaves no record.
    let preview = app
        .servers
        .invite_preview(code)
        .await
        .ok()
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
    // fileHandler.ServeHTTP: a path without its leading slash gets one, in
    // r.URL.Path too. Only the empty path of an authority-form target
    // (`CONNECT host:port`) arrives here that way; it is "/" from here on.
    let slashed;
    let url = if url.starts_with('/') {
        url
    } else {
        slashed = format!("/{url}");
        slashed.as_str()
    };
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
    let source = match entry {
        Entry::Dir(children) => return dir_list(req, cache_control, children),
        Entry::File(source) => source,
    };
    let ext_type = type_by_extension(ext(&file_name));
    let disk = match source {
        Source::Embedded(bytes) => {
            let size = bytes.len() as u64;
            let file = std::io::Cursor::new(*bytes);
            return serve_content(req, cache(cache_control), &ext_type, None, file, size).await;
        }
        Source::Disk(disk) => disk,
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
    let res = if method == "CONNECT" {
        connect_answer(&mut request, res)
    } else {
        res
    };
    crate::web::finish_unread(&mut request, res).await
}

// ---------------------------------------------------------------- CONNECT

/// http.Server.WriteTimeout (main.go): how long the bytes after a tunnel's
/// head may take.
const TUNNEL_WRITE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

/// The answer to a CONNECT as chunkWriter.writeHeader frames it (net/http
/// server.go, `isCONNECT`). serveFrontend and serveInviteOG do not look at
/// the method, so `CONNECT host:port` (whose path is empty: the index) and
/// `CONNECT /robots.txt` are answered like a GET, and then:
///
/// - the connection is never used again ("even if we reject it"): an answer
///   that is not 2xx carries `Connection: close`;
/// - a 2xx is a tunnel ("connection is no longer HTTP"): no Content-Length
///   and no Transfer-Encoding, the body bytes follow the head as they are,
///   and the connection closes after them.
///
/// hyper agrees on the head of a 2xx (it refuses to send one that has a
/// length) and never writes a body after it; it hands the connection over
/// instead. So the body is written to the upgraded connection here.
fn connect_answer(request: &mut Request, mut res: Response<Body>) -> Response<Body> {
    if !res.status().is_success() {
        crate::nethttp::connect_refused(&mut res);
        return res;
    }
    let (mut parts, body) = res.into_parts();
    // A body of unknown length (go_writes) was counted where it was made.
    let length = parts.headers.remove(header::CONTENT_LENGTH);
    let length = length.and_then(|v| v.to_str().ok()?.parse().ok());
    crate::logx::handler_wrote(length.unwrap_or(0));
    parts.headers.remove(header::TRANSFER_ENCODING);
    if let Some(upgrade) = request
        .extensions_mut()
        .remove::<hyper::upgrade::OnUpgrade>()
    {
        tokio::spawn(async move {
            // Resolves once hyper has written the head.
            let Ok(io) = upgrade.await else { return };
            let _ = tokio::time::timeout(TUNNEL_WRITE_TIMEOUT, tunnel_body(io, body)).await;
        });
    }
    Response::from_parts(parts, Body::empty())
}

/// Writes `body` to the connection as it is and closes the connection.
async fn tunnel_body(mut io: hyper::upgrade::Upgraded, body: Body) {
    use futures_util::StreamExt;
    use hyper::rt::Write;
    use std::future::poll_fn;
    use std::pin::Pin;
    let mut frames = body.into_data_stream();
    'body: while let Some(Ok(frame)) = frames.next().await {
        let mut rest: &[u8] = &frame;
        while !rest.is_empty() {
            match poll_fn(|cx| Pin::new(&mut io).poll_write(cx, rest)).await {
                Ok(n) if n > 0 => rest = &rest[n..],
                _ => break 'body,
            }
        }
    }
    let _ = poll_fn(|cx| Pin::new(&mut io).poll_flush(cx)).await;
    let _ = poll_fn(|cx| Pin::new(&mut io).poll_shutdown(cx)).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use tree::is_bad_embed_name;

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

    /// The files of `root` as build.rs embeds them: the same walk, the
    /// bytes in memory.
    fn embedded_files(root: &Path) -> &'static [(&'static str, &'static [u8])] {
        let walked = tree::walk(root).unwrap();
        assert!(walked.refused.is_empty());
        let files: Vec<(&'static str, &'static [u8])> = walked
            .files
            .into_iter()
            .map(|(name, path)| {
                let name: &'static str = name.leak();
                let bytes: &'static [u8] = std::fs::read(path).unwrap().leak();
                (name, bytes)
            })
            .collect();
        files.leak()
    }

    /// A client embedded in the binary answers every request with the same
    /// status, headers and bytes as the same client read from a directory.
    #[tokio::test]
    async fn an_embedded_client_serves_what_the_directory_serves() {
        let big: Vec<u8> = (0..200_000u32).map(|i| (i * 31 % 251) as u8).collect();
        let root = temp_tree(
            "embed",
            &[
                (
                    "index.html",
                    b"<!doctype html><script src=\"./assets/a.js\"></script>",
                ),
                ("assets/a.js", b"export {};\n"),
                ("assets/big.bin", &big),
                ("assets/noext", b"\x89PNG\r\n\x1a\n0000"),
                ("assets/nested/deep.css", b".a{}\n"),
                ("sub/index.html", b"<p>sub</p>"),
                ("only/x.txt", b"x"),
                ("only/a b#c.txt", b"y"),
                ("empty.txt", b""),
                ("robots.txt", b"User-agent: *\n"),
                (".well-known/security.txt", b"Contact: x\n"),
                (".git/config", b"vcs"),
                ("mod/go.mod", b"module x\n"),
                ("mod/file.txt", b"nested"),
                ("bad;dir/in.txt", b"z"),
                ("_bad;hidden", b"z"),
            ],
        );
        std::fs::create_dir_all(root.join("emptydir/inner")).unwrap();
        let (disk, disk_files, refused) = load(&root).unwrap();
        let disk = disk.unwrap();
        assert!(refused.is_empty());
        let (embedded, embedded_files) = load_embedded(embedded_files(&root));
        let embedded = embedded.unwrap();
        assert_eq!(disk_files, 11);
        assert_eq!(embedded_files, disk_files);

        // The same names, of the same kind, with the same entries.
        let shape = |d: &Dist| {
            let mut names: Vec<_> = d
                .entries
                .iter()
                .map(|(name, entry)| match entry {
                    Entry::File(_) => (name.clone(), None),
                    Entry::Dir(children) => (name.clone(), Some(children.clone())),
                })
                .collect();
            names.sort();
            names
        };
        assert_eq!(shape(&disk), shape(&embedded));
        assert_eq!(disk.index_html_web, embedded.index_html_web);
        assert!(
            embedded
                .entries
                .values()
                .all(|e| !matches!(e, Entry::File(Source::Disk(_))))
        );

        let header_sets: Vec<Vec<(&str, &str)>> = vec![
            vec![],
            vec![("range", "bytes=0-9")],
            vec![("range", "bytes=-5")],
            vec![("range", "bytes=65530-65545")],
            vec![("range", "bytes=190000-")],
            vec![("range", "bytes=999999-")],
            vec![("range", "bytes=9-3")],
            vec![("range", "bytes=0-9"), ("if-range", "\"abc\"")],
            vec![
                ("range", "bytes=0-9"),
                ("if-range", "Sun, 21 Dec 2025 10:00:00 GMT"),
            ],
            vec![("if-none-match", "*")],
            vec![("if-match", "\"abc\"")],
            vec![("if-modified-since", "Fri, 01 Jan 2100 00:00:00 GMT")],
            vec![("if-unmodified-since", "Thu, 01 Jan 1970 00:00:01 GMT")],
            vec![("accept-encoding", "gzip, br")],
        ];
        let urls = [
            "",
            "/",
            "/index.html",
            "/robots.txt",
            "/robots.txt/",
            "/empty.txt",
            "/assets/a.js",
            "/assets/big.bin",
            "/assets/noext",
            "/assets/nested/deep.css",
            "/assets",
            "/assets/",
            "/assets/nested/",
            "/assets/missing.js",
            "/assets/A.JS",
            "/sub",
            "/sub/",
            "/sub/index.html",
            "/only/",
            "/only/a b#c.txt",
            "/.well-known/security.txt",
            "/.well-known/",
            "/.git/config",
            "/mod/file.txt",
            "/bad;dir/in.txt",
            "/_bad;hidden",
            "/emptydir/",
            "/login",
            "/channels/a/b",
            "/../private",
            "/assets//a.js",
            "*",
        ];
        let mut compared = 0;
        for method in ["GET", "HEAD", "POST"] {
            for url in urls {
                for set in &header_sets {
                    let mut headers = HeaderMap::new();
                    for (k, v) in set {
                        headers.insert(*k, HeaderValue::from_static(v));
                    }
                    let a =
                        serve_frontend(&disk, req(method, &headers, Some("q=1")), url, url).await;
                    let b = serve_frontend(&embedded, req(method, &headers, Some("q=1")), url, url)
                        .await;
                    let what = format!("{method} {url:?} {set:?}");
                    assert_eq!(a.status(), b.status(), "{what}");
                    assert_eq!(a.headers(), b.headers(), "{what}");
                    assert_eq!(body(a).await, body(b).await, "{what}");
                    compared += 1;
                }
            }
        }
        assert_eq!(compared, 3 * urls.len() * header_sets.len());
        // Several ranges: the boundary is random, the rest is the same.
        let mut multi = HeaderMap::new();
        multi.insert(
            "range",
            HeaderValue::from_static("bytes=0-9,100000-100009,-5"),
        );
        let parts = |res: Response<Body>| async move {
            let boundary = text(&res, "content-type")
                .strip_prefix("multipart/byteranges; boundary=")
                .unwrap()
                .to_string();
            let length = text(&res, "content-length");
            let raw = body(res).await;
            assert_eq!(length, raw.len().to_string());
            let masked = String::from_utf8_lossy(&raw).replace(&boundary, "B");
            (boundary.len(), masked)
        };
        let a = serve_frontend(
            &disk,
            req("GET", &multi, None),
            "/assets/big.bin",
            "/assets/big.bin",
        )
        .await;
        let b = serve_frontend(
            &embedded,
            req("GET", &multi, None),
            "/assets/big.bin",
            "/assets/big.bin",
        )
        .await;
        assert_eq!(a.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(b.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(parts(a).await, parts(b).await);

        // The bytes are in the binary: the directory going away changes
        // nothing for the embedded client.
        std::fs::remove_dir_all(&root).unwrap();
        let none = HeaderMap::new();
        let res = serve_frontend(
            &embedded,
            req("GET", &none, None),
            "/assets/big.bin",
            "/assets/big.bin",
        )
        .await;
        assert_eq!(text(&res, "cache-control"), IMMUTABLE);
        assert_eq!(text(&res, "content-length"), "200000");
        assert_eq!(text(&res, "last-modified"), "");
        assert_eq!(body(res).await, big);
    }

    /// Which client a server has: the directory named at run time, else
    /// the one in the binary, else none.
    #[test]
    fn the_directory_overrides_the_embedded_client() {
        let in_binary: &'static [(&'static str, &'static [u8])] = &[
            ("assets/a.js", b"embedded"),
            ("index.html", b"<p>embedded</p>"),
        ];
        let no_env = |_: &str| None;
        // Neither: no client.
        let loaded = Frontend::from_sources(no_env, None).unwrap();
        assert!(!loaded.frontend.has_client());
        assert_eq!((loaded.files, loaded.source.as_str()), (0, ""));
        // Embedded only.
        let loaded = Frontend::from_sources(no_env, Some(in_binary)).unwrap();
        assert!(loaded.frontend.has_client());
        assert_eq!((loaded.files, loaded.source.as_str()), (2, "source=binary"));
        let dist = loaded.frontend.dist.as_ref().unwrap();
        assert_eq!(&dist.index_html_web[..], b"<p>embedded</p>");
        // An embedded build without a usable index.html has no client, as
        // a Go binary built over an empty dist has none.
        let no_index: &'static [(&'static str, &'static [u8])] =
            &[(".gitkeep", b""), ("index.html", b"")];
        let loaded = Frontend::from_sources(no_env, Some(no_index)).unwrap();
        assert!(!loaded.frontend.has_client());
        assert_eq!((loaded.files, loaded.source.as_str()), (0, ""));
        // The directory wins over the embedded client.
        let root = temp_tree("override", &[("index.html", b"<p>directory</p>")]);
        let dir = root.to_string_lossy().into_owned();
        let with_dir = |k: &str| (k == "HICHAT_FRONTEND_DIR").then(|| dir.clone());
        let loaded = Frontend::from_sources(with_dir, Some(in_binary)).unwrap();
        assert_eq!(
            (loaded.files, loaded.source.clone()),
            (1, format!("dir={dir}"))
        );
        let dist = loaded.frontend.dist.as_ref().unwrap();
        assert_eq!(&dist.index_html_web[..], b"<p>directory</p>");
        assert!(!dist.entries.contains_key("assets/a.js"));
        // Also when it has no client to offer, and when it cannot be read.
        std::fs::remove_file(root.join("index.html")).unwrap();
        let loaded = Frontend::from_sources(with_dir, Some(in_binary)).unwrap();
        assert!(!loaded.frontend.has_client());
        std::fs::remove_dir_all(&root).unwrap();
        assert!(Frontend::from_sources(with_dir, Some(in_binary)).is_err());
        // An empty value is no directory.
        let empty = |k: &str| (k == "HICHAT_FRONTEND_DIR").then(String::new);
        let loaded = Frontend::from_sources(empty, Some(in_binary)).unwrap();
        assert_eq!(loaded.source, "source=binary");
    }

    /// The binary under test carries a client only when it was built with
    /// HICHAT_EMBED_FRONTEND_DIR; then it has to hold what the walk finds.
    #[test]
    fn the_build_script_embeds_the_walk() {
        match (option_env!("HICHAT_EMBED_FRONTEND_DIR"), embedded::EMBEDDED) {
            (None | Some(""), embedded) => assert!(embedded.is_none()),
            (Some(dir), embedded) => {
                let embedded = embedded.expect("an embedded client");
                // Cargo runs build.rs in the package directory.
                let root = Path::new(env!("CARGO_MANIFEST_DIR")).join(dir);
                let walked = tree::walk(&root).unwrap();
                assert_eq!(
                    embedded.iter().map(|(n, _)| *n).collect::<Vec<_>>(),
                    walked
                        .files
                        .iter()
                        .map(|(n, _)| n.as_str())
                        .collect::<Vec<_>>()
                );
                for ((_, bytes), (name, path)) in embedded.iter().zip(&walked.files) {
                    assert_eq!(*bytes, &std::fs::read(path).unwrap()[..], "{name}");
                }
            }
        }
    }

    /// An authority-form target (`CONNECT host:port`) has an empty path:
    /// serveFrontend takes it for index.html and http.FileServer puts the
    /// slash back, so it is the index as built, like "/".
    #[tokio::test]
    async fn an_empty_path_is_the_root() {
        let root = temp_tree(
            "emptypath",
            &[
                ("index.html", b"<a href=\"./x\">x</a>"),
                ("robots.txt", b"r"),
            ],
        );
        let (dist, _, _) = load(&root).unwrap();
        let dist = dist.unwrap();
        let none = HeaderMap::new();
        let at_root = serve_frontend(&dist, req("GET", &none, None), "/", "/").await;
        let empty = serve_frontend(&dist, req("CONNECT", &none, None), "", "").await;
        assert_eq!(empty.status(), StatusCode::OK);
        assert_eq!(empty.headers(), at_root.headers());
        assert_eq!(text(&empty, "cache-control"), NO_CACHE);
        assert_eq!(text(&empty, "accept-ranges"), "bytes");
        // The index as built, not the rewritten one.
        assert_eq!(body(empty).await, b"<a href=\"./x\">x</a>");
        std::fs::remove_dir_all(&root).unwrap();
    }

    // statusRecorder.bytes for what the answer itself does not carry.
    #[tokio::test]
    async fn the_access_log_counts_what_a_handler_wrote() {
        let over = vec![b'x'; 2049];
        for (method, writes, want) in [
            ("HEAD", vec![&b"ab"[..], b"cd"], 4),
            ("HEAD", vec![&over[..]], 2049),
            ("GET", vec![b"ab"], 2),
            ("GET", vec![&over[..]], 2049),
            ("CONNECT", vec![b"ab"], 2),
            ("CONNECT", vec![&over[..]], 2049),
        ] {
            let request = crate::logx::Request::new("rid".into(), method, "/");
            let res = crate::logx::scope(request.clone(), async {
                let mut res = go_writes(method, StatusCode::OK, HeaderMap::new(), &writes);
                if method == "CONNECT" {
                    res = connect_answer(&mut Request::new(Body::empty()), res);
                }
                res
            })
            .await;
            // What the answer carries is counted as it is written
            // (ops/http_stats.rs); the rest is reported by the handler.
            let sent = body(res).await.len() as u64;
            let counted = sent + request.extra_bytes();
            assert_eq!(counted, want, "{method} {}", writes.len());
        }
    }

    /// net/http's framing of an answer to CONNECT.
    #[tokio::test]
    async fn connect_answers() {
        let answer = |status: StatusCode| {
            let mut res = Response::new(Body::from("0123456789"));
            *res.status_mut() = status;
            res.headers_mut()
                .insert(header::CONTENT_LENGTH, HeaderValue::from_static("10"));
            res.headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static(NO_CACHE));
            let mut request = Request::new(Body::empty());
            connect_answer(&mut request, res)
        };
        // Refused: the answer as it is, and the connection closes.
        for status in [
            StatusCode::NOT_FOUND,
            StatusCode::MOVED_PERMANENTLY,
            StatusCode::INTERNAL_SERVER_ERROR,
        ] {
            let res = answer(status);
            assert_eq!(text(&res, "connection"), "close", "{status}");
            assert_eq!(text(&res, "content-length"), "10");
            assert_eq!(body(res).await, b"0123456789");
        }
        // Accepted: a tunnel's head has no length and no Connection header;
        // the bytes go to the connection once hyper hands it over.
        for status in [StatusCode::OK, StatusCode::PARTIAL_CONTENT] {
            let res = answer(status);
            assert_eq!(text(&res, "connection"), "", "{status}");
            assert_eq!(text(&res, "content-length"), "");
            assert_eq!(text(&res, "transfer-encoding"), "");
            assert_eq!(text(&res, "cache-control"), NO_CACHE);
            assert!(body(res).await.is_empty());
        }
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
        // Without an embedded client, whatever this build has.
        let loaded = Frontend::from_sources(env, None).unwrap();
        assert!(loaded.frontend.pprof && !loaded.frontend.has_client());
        assert_eq!(loaded.source, "");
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
