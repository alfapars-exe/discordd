//! GET /static/landing/ (routes_static.go `landingHandler`): http.StripPrefix,
//! the refusal of any "/" or "\" left in the name, `Cache-Control: public,
//! max-age=86400`, then http.FileServer(http.Dir(<UPLOAD_DIR>/../landing))
//! as Go 1.26 net/http/fs.go serves it:
//!
//! - Dir.Open: path.Clean, filepath.Localize (on Windows ':', '\', NUL and
//!   the reserved device names are refused as 404), mapOpenError;
//! - serveFile: the `/index.html` redirect to `./`, the directory redirect
//!   to `<base>/`, index.html for a directory, the directory listing with
//!   If-Modified-Since, and serveError dropping the cache headers;
//! - serveContent (crate::servecontent, shared with uploads::serve,
//!   streaming from disk): the type from mime.TypeByExtension (the built-in
//!   table, then the Windows registry or the Unix globs2 / mime.types files,
//!   as Go's mime package loads them), else DetectContentType;
//!   Last-Modified, the preconditions, ranges, HEAD.

use crate::goresp;
use crate::servecontent::{Req, http_date, parse_http_time, serve_content};
use crate::web::{App, Ctx, HandlerFuture};
use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, Response, StatusCode, header};
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::UNIX_EPOCH;

const PREFIX: &str = "/static/landing/";
const CACHE: &str = "public, max-age=86400";

/// `cfg.Upload.Dir + "/../landing"` as filepath.Join cleans it.
fn landing_dir(upload_dir: &str) -> PathBuf {
    lexical_join(Path::new(upload_dir), &["..", "landing"])
}

/// filepath.Join: the parts appended, then `.` and `..` folded lexically.
fn lexical_join(base: &Path, parts: &[&str]) -> PathBuf {
    let mut joined = base.to_path_buf();
    for p in parts {
        joined.push(p);
    }
    let mut out = PathBuf::new();
    let mut depth = 0usize; // normal components in `out`
    for c in joined.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if depth > 0 {
                    out.pop();
                    depth -= 1;
                } else if !out.has_root() {
                    out.push("..");
                }
            }
            Component::Normal(n) => {
                out.push(n);
                depth += 1;
            }
            other => out.push(other.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        out.push(".");
    }
    out
}

fn with_cache(mut res: Response<Body>) -> Response<Body> {
    res.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static(CACHE));
    res
}

/// http.NotFound / http.Error text.
fn not_found() -> Response<Body> {
    goresp::http_error(StatusCode::NOT_FOUND, "404 page not found")
}

/// serveError: Cache-Control (and the validators) go, then http.Error.
fn serve_error(text: &str, status: StatusCode) -> Response<Body> {
    goresp::http_error(status, text)
}

/// localRedirect: 301 with a relative Location and the raw query kept.
fn local_redirect(req: Req, new_path: &str) -> Response<Body> {
    let mut location = new_path.to_string();
    if let Some(q) = req.query
        && !q.is_empty()
    {
        location.push('?');
        location.push_str(q);
    }
    let mut res = Response::new(Body::empty());
    *res.status_mut() = StatusCode::MOVED_PERMANENTLY;
    if let Ok(v) = HeaderValue::from_str(&location) {
        res.headers_mut().insert(header::LOCATION, v);
    }
    with_cache(res)
}

/// GET /static/landing/{name}.
pub fn serve(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let decoded = crate::mux::path_unescape(ctx.request.uri().path());
        let Some(name) = decoded.strip_prefix(PREFIX) else {
            return not_found();
        };
        if name.contains('/') || name.contains('\\') {
            return not_found();
        }
        let dir = landing_dir(&app.uploads.upload_dir);
        // http.FileServer: r.URL.Path gains its leading slash.
        let upath = format!("/{name}");
        let clean = crate::mux::path_clean(&upath);
        serve_file(Req::of(&ctx), &dir, &upath, &clean).await
    })
}

enum OpenError {
    NotExist,
    Permission,
    Other,
}

impl OpenError {
    fn response(&self) -> Response<Body> {
        match self {
            OpenError::NotExist => serve_error("404 page not found", StatusCode::NOT_FOUND),
            OpenError::Permission => serve_error("403 Forbidden", StatusCode::FORBIDDEN),
            OpenError::Other => serve_error(
                "500 Internal Server Error",
                StatusCode::INTERNAL_SERVER_ERROR,
            ),
        }
    }
}

/// dir_open_blocking on the blocking pool.
async fn dir_open(dir: &Path, name: &str) -> Result<(PathBuf, std::fs::Metadata), OpenError> {
    let (dir, name) = (dir.to_path_buf(), name.to_string());
    tokio::task::spawn_blocking(move || dir_open_blocking(&dir, &name))
        .await
        .unwrap_or(Err(OpenError::Other))
}

/// map_open_error on the blocking pool (it stats each path prefix).
async fn map_open_error_async(e: std::io::Error, full: &Path) -> OpenError {
    let full = full.to_path_buf();
    tokio::task::spawn_blocking(move || map_open_error(&e, &full))
        .await
        .unwrap_or(OpenError::Other)
}

/// http.Dir.Open's name checks and join: the full path, or the error.
fn dir_open_blocking(dir: &Path, name: &str) -> Result<(PathBuf, std::fs::Metadata), OpenError> {
    let cleaned = crate::mux::path_clean(&format!("/{name}"));
    let mut rel = cleaned[1..].to_string();
    if rel.is_empty() {
        rel = ".".into();
    }
    if !localize_ok(&rel) {
        // errInvalidUnsafePath maps to 404.
        return Err(OpenError::NotExist);
    }
    let parts: Vec<&str> = rel.split('/').collect();
    let full = lexical_join(dir, &parts);
    match std::fs::metadata(&full) {
        Ok(m) => Ok((full, m)),
        Err(e) => Err(map_open_error(&e, &full)),
    }
}

/// mapOpenError and toHTTPError's classes.
fn map_open_error(e: &std::io::Error, full: &Path) -> OpenError {
    use std::io::ErrorKind;
    match e.kind() {
        ErrorKind::NotFound => return OpenError::NotExist,
        ErrorKind::PermissionDenied => return OpenError::Permission,
        _ => {}
    }
    // Any other error: a path prefix that is a file means "not exist".
    let mut prefix = PathBuf::new();
    for c in full.components() {
        prefix.push(c.as_os_str());
        if matches!(c, Component::Prefix(_) | Component::RootDir) {
            continue;
        }
        match std::fs::metadata(&prefix) {
            Err(_) => return OpenError::Other,
            Ok(m) if !m.is_dir() => return OpenError::NotExist,
            Ok(_) => {}
        }
    }
    OpenError::Other
}

/// filepath.Localize on a cleaned, slash-separated relative path.
fn localize_ok(path: &str) -> bool {
    if cfg!(windows) {
        if path.contains([':', '\\', '\0']) {
            return false;
        }
        !path.split('/').any(is_reserved_name)
    } else {
        !path.contains('\0')
    }
}

/// filepathlite.isReservedName (Windows, Go 1.27): a device name, alone or
/// followed by trailing spaces, a colon or an extension. With something
/// after the base name Go asks ntdll whether this Windows still reserves
/// it (since Windows 11 "nul.txt" is an ordinary file name).
pub(crate) fn is_reserved_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    let mut base = bytes;
    if let Some(i) = base.iter().position(|c| *c == b':' || *c == b'.') {
        base = &base[..i];
    }
    while let [rest @ .., b' '] = base {
        base = rest;
    }
    if !is_reserved_base_name(base) {
        return false;
    }
    if base.len() == bytes.len() {
        return true;
    }
    is_dos_device_name(name)
}

/// filepathlite.isReservedBaseName.
fn is_reserved_base_name(base: &[u8]) -> bool {
    let upper = |b: &[u8]| -> Vec<u8> { b.iter().map(u8::to_ascii_uppercase).collect() };
    if base.len() == 3 && matches!(upper(base).as_slice(), b"CON" | b"PRN" | b"AUX" | b"NUL") {
        return true;
    }
    if base.len() >= 4 && matches!(upper(&base[..3]).as_slice(), b"COM" | b"LPT") {
        if base.len() == 4 && (b'1'..=b'9').contains(&base[3]) {
            return true;
        }
        return matches!(&base[3..], [0xC2, 0xB2 | 0xB3 | 0xB9]);
    }
    upper(base) == b"CONIN$" || upper(base) == b"CONOUT$"
}

/// windows.RtlIsDosDeviceName_U(name) > 0; a name with a NUL is not asked
/// (syscall.UTF16PtrFromString fails on it).
#[cfg(windows)]
fn is_dos_device_name(name: &str) -> bool {
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn RtlIsDosDeviceName_U(name: *const u16) -> u32;
    }
    if name.contains('\0') {
        return false;
    }
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: wide is NUL-terminated and outlives the call, which only
    // reads it.
    unsafe { RtlIsDosDeviceName_U(wide.as_ptr()) > 0 }
}

/// Only Windows has device names; elsewhere Go never calls this.
#[cfg(not(windows))]
fn is_dos_device_name(_name: &str) -> bool {
    false
}

fn mod_secs(meta: &std::fs::Metadata) -> Option<i64> {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
}

fn header_get<'a>(req: Req<'a>, name: &str) -> &'a str {
    req.headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
}

/// path.Base.
pub(crate) fn path_base(p: &str) -> String {
    if p.is_empty() {
        return ".".into();
    }
    let trimmed = p.trim_end_matches('/');
    if trimmed.is_empty() {
        return "/".into();
    }
    trimmed.rsplit('/').next().unwrap_or(trimmed).to_string()
}

/// serveFile(w, r, fs, path.Clean(upath), redirect=true).
async fn serve_file(req: Req<'_>, dir: &Path, url: &str, name: &str) -> Response<Body> {
    if url.ends_with("/index.html") {
        return local_redirect(req, "./");
    }
    let (mut full, mut meta) = match dir_open(dir, name).await {
        Ok(x) => x,
        Err(e) => return e.response(),
    };
    if meta.is_dir() {
        if !url.ends_with('/') {
            return local_redirect(req, &format!("{}/", path_base(url)));
        }
    } else if url.ends_with('/') {
        let mut base = path_base(url);
        if base == "/" || base == "." {
            base.clear();
        }
        return local_redirect(req, &format!("../{base}"));
    }
    if meta.is_dir() {
        let index = format!("{}/index.html", name.trim_end_matches('/'));
        if let Ok((f, m)) = dir_open(dir, &index).await {
            full = f;
            meta = m;
        }
    }
    if meta.is_dir() {
        let modtime = mod_secs(&meta).filter(|s| *s != 0);
        if let Some(m) = modtime
            && matches!(req.method, "GET" | "HEAD")
            && let Some(t) = parse_http_time(header_get(req, "if-modified-since"))
            && m <= t
        {
            // writeNotModified.
            let mut res = Response::new(crate::servecontent::no_body(req.method));
            *res.status_mut() = StatusCode::NOT_MODIFIED;
            return with_cache(res);
        }
        return dir_list(req, &full, modtime).await;
    }
    // Dir.Open, then f.Stat on the open file.
    let file = match tokio::fs::File::open(&full).await {
        Ok(f) => f,
        Err(e) => return map_open_error_async(e, &full).await.response(),
    };
    let meta = match file.metadata().await {
        Ok(m) => m,
        Err(e) => return map_open_error_async(e, &full).await.response(),
    };
    // d.Name(): the base name of the opened file.
    let file_name = full
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut headers = HeaderMap::new();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(CACHE));
    let ext_type = type_by_extension(ext(&file_name));
    serve_content(req, headers, &ext_type, mod_secs(&meta), file, meta.len()).await
}

/// filepath.Ext.
pub(crate) fn ext(name: &str) -> &str {
    for (i, c) in name.char_indices().rev() {
        if c == '.' {
            return &name[i..];
        }
        if c == '/' || (cfg!(windows) && (c == '\\' || c == ':')) {
            break;
        }
    }
    ""
}

/// net/http htmlReplacer.
pub(crate) fn html_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&#34;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

/// url.URL{Path: name}.String(): the path escaped as encodePath does, with
/// "./" before a first segment holding a colon.
pub(crate) fn url_path_string(name: &str) -> String {
    let mut out = String::new();
    for b in name.bytes() {
        let keep = b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'-' | b'_'
                    | b'.'
                    | b'~'
                    | b'$'
                    | b'&'
                    | b'+'
                    | b','
                    | b'/'
                    | b':'
                    | b';'
                    | b'='
                    | b'@'
            );
        if keep {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    let first = out.split('/').next().unwrap_or("");
    if first.contains(':') {
        out.insert_str(0, "./");
    }
    out
}

/// dirList, with the Last-Modified setLastModified wrote first.
async fn dir_list(req: Req<'_>, dir: &Path, modtime: Option<i64>) -> Response<Body> {
    let path = dir.to_path_buf();
    // The names and directory flags, read on the blocking pool.
    let entries = tokio::task::spawn_blocking(move || {
        std::fs::read_dir(&path)?
            .map(|e| {
                e.map(|e| {
                    let is_dir = e.file_type().map(|t| t.is_dir()).unwrap_or(false);
                    (e.file_name().to_string_lossy().into_owned(), is_dir)
                })
            })
            .collect::<Result<Vec<_>, _>>()
    })
    .await
    .unwrap_or_else(|e| Err(std::io::Error::other(e)));
    let mut headers = HeaderMap::new();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(CACHE));
    if let Some(m) = modtime
        && let Ok(v) = HeaderValue::from_str(&http_date(m))
    {
        headers.insert(header::LAST_MODIFIED, v);
    }
    let entries = match entries {
        Ok(e) => e,
        Err(e) => {
            crate::logx::stdlog(&format!("http: error reading directory: {e}"));
            let mut res =
                goresp::http_error(StatusCode::INTERNAL_SERVER_ERROR, "Error reading directory");
            for (k, v) in &headers {
                res.headers_mut().insert(k, v.clone());
            }
            return res;
        }
    };
    let mut items: Vec<(String, bool)> = entries;
    items.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
    let mut body = String::from(
        "<!doctype html>\n<meta name=\"viewport\" content=\"width=device-width\">\n<pre>\n",
    );
    for (name, is_dir) in items {
        let name = if is_dir { format!("{name}/") } else { name };
        body.push_str(&format!(
            "<a href=\"{}\">{}</a>\n",
            url_path_string(&name),
            html_escape(&name)
        ));
    }
    body.push_str("</pre>\n");
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    // net/http knows the length only of a body that fits its 2048-byte
    // buffer; a longer listing goes out chunked.
    let len = body.len();
    let head = req.method == "HEAD";
    if head {
        crate::logx::handler_wrote(len);
    }
    let mut res = if len <= 2048 {
        if let Ok(v) = HeaderValue::from_str(&len.to_string()) {
            headers.insert(header::CONTENT_LENGTH, v);
        }
        Response::new(if head {
            Body::empty()
        } else {
            Body::from(body)
        })
    } else {
        // A HEAD answer carries neither the length nor the body.
        let chunk: Result<_, std::io::Error> = Ok(axum::body::Bytes::from(body));
        Response::new(Body::from_stream(futures_stream_once(chunk)))
    };
    *res.headers_mut() = headers;
    res
}

/// A one-item stream, so the body has no known length.
fn futures_stream_once<T>(item: T) -> impl futures_util::Stream<Item = T> {
    futures_util::stream::once(async move { item })
}

// ---------------------------------------------------------------- mime

/// mime's two maps: exact extensions and lower-cased ones.
struct MimeTable {
    exact: HashMap<String, String>,
    lower: HashMap<String, String>,
}

/// mime.builtinTypesLower (Go 1.26).
const BUILTIN: &[(&str, &str)] = &[
    (".ai", "application/postscript"),
    (".apk", "application/vnd.android.package-archive"),
    (".apng", "image/apng"),
    (".avif", "image/avif"),
    (".bin", "application/octet-stream"),
    (".bmp", "image/bmp"),
    (".com", "application/octet-stream"),
    (".css", "text/css; charset=utf-8"),
    (".csv", "text/csv; charset=utf-8"),
    (".doc", "application/msword"),
    (
        ".docx",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
    ),
    (".ehtml", "text/html; charset=utf-8"),
    (".eml", "message/rfc822"),
    (".eps", "application/postscript"),
    (".exe", "application/octet-stream"),
    (".flac", "audio/flac"),
    (".gif", "image/gif"),
    (".gz", "application/gzip"),
    (".htm", "text/html; charset=utf-8"),
    (".html", "text/html; charset=utf-8"),
    (".ico", "image/vnd.microsoft.icon"),
    (".ics", "text/calendar; charset=utf-8"),
    (".jfif", "image/jpeg"),
    (".jpeg", "image/jpeg"),
    (".jpg", "image/jpeg"),
    (".js", "text/javascript; charset=utf-8"),
    (".json", "application/json"),
    (".m4a", "audio/mp4"),
    (".mjs", "text/javascript; charset=utf-8"),
    (".mp3", "audio/mpeg"),
    (".mp4", "video/mp4"),
    (".oga", "audio/ogg"),
    (".ogg", "audio/ogg"),
    (".ogv", "video/ogg"),
    (".opus", "audio/ogg"),
    (".pdf", "application/pdf"),
    (".pjp", "image/jpeg"),
    (".pjpeg", "image/jpeg"),
    (".png", "image/png"),
    (".ppt", "application/vnd.ms-powerpoint"),
    (
        ".pptx",
        "application/vnd.openxmlformats-officedocument.presentationml.presentation",
    ),
    (".ps", "application/postscript"),
    (".rdf", "application/rdf+xml"),
    (".rtf", "application/rtf"),
    (".shtml", "text/html; charset=utf-8"),
    (".svg", "image/svg+xml"),
    (".text", "text/plain; charset=utf-8"),
    (".tif", "image/tiff"),
    (".tiff", "image/tiff"),
    (".txt", "text/plain; charset=utf-8"),
    (".vtt", "text/vtt; charset=utf-8"),
    (".wasm", "application/wasm"),
    (".wav", "audio/wav"),
    (".weba", "audio/webm"),
    (".webm", "video/webm"),
    (".webp", "image/webp"),
    (".xbl", "text/xml; charset=utf-8"),
    (".xbm", "image/x-xbitmap"),
    (".xht", "application/xhtml+xml"),
    (".xhtml", "application/xhtml+xml"),
    (".xls", "application/vnd.ms-excel"),
    (
        ".xlsx",
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
    ),
    (".xml", "text/xml; charset=utf-8"),
    (".xsl", "text/xml; charset=utf-8"),
    (".zip", "application/zip"),
];

fn is_token_char(c: char) -> bool {
    c.is_ascii() && c > ' ' && c != '\x7f' && !"()<>@,;:\\\"/[]?=".contains(c)
}

fn is_token(s: &str) -> bool {
    !s.is_empty() && s.chars().all(is_token_char)
}

/// mime.ParseMediaType, reduced to what setExtensionType needs: whether it
/// parses, and whether a charset parameter is present.
fn parse_media_type(v: &str) -> Option<bool> {
    let mut parts = v.split(';');
    let base = parts.next()?.trim();
    let (major, sub) = match base.split_once('/') {
        Some((m, s)) => (m.trim_end(), Some(s.trim_start())),
        None => (base, None),
    };
    if !is_token(major) || sub.is_some_and(|s| !is_token(s)) {
        return None;
    }
    let mut charset = false;
    for p in parts {
        let p = p.trim();
        if p.is_empty() {
            continue;
        }
        let (k, val) = p.split_once('=')?;
        let k = k.trim();
        if !is_token(k) {
            return None;
        }
        if k.eq_ignore_ascii_case("charset") && !val.trim().is_empty() {
            charset = true;
        }
    }
    Some(charset)
}

impl MimeTable {
    fn builtin() -> Self {
        let mut t = MimeTable {
            exact: HashMap::new(),
            lower: HashMap::new(),
        };
        for (k, v) in BUILTIN {
            t.exact.insert((*k).into(), (*v).into());
            t.lower.insert((*k).into(), (*v).into());
        }
        t
    }

    /// setExtensionType.
    fn set(&mut self, ext: &str, mime_type: &str) {
        let Some(has_charset) = parse_media_type(mime_type) else {
            return;
        };
        let mut value = mime_type.to_string();
        if mime_type.starts_with("text/") && !has_charset {
            // FormatMediaType(mimeType, {charset: utf-8}): a type that is
            // not a bare token/token formats to "".
            value = match mime_type.split_once('/') {
                Some((m, s)) if is_token(m) && is_token(s) => format!(
                    "{}/{}; charset=utf-8",
                    m.to_ascii_lowercase(),
                    s.to_ascii_lowercase()
                ),
                _ => String::new(),
            };
        }
        self.exact.insert(ext.to_string(), value.clone());
        self.lower.insert(ext.to_lowercase(), value);
    }
}

#[cfg(windows)]
fn load_os_types(t: &mut MimeTable) {
    for (name, value) in registry::content_types() {
        if name == ".js" && (value == "text/plain" || value == "text/plain; charset=utf-8") {
            continue;
        }
        t.set(&name, &value);
    }
}

#[cfg(not(windows))]
fn load_os_types(t: &mut MimeTable) {
    for globs in ["/usr/local/share/mime/globs2", "/usr/share/mime/globs2"] {
        // A file that opens ends the search, as in initMimeUnix, whatever
        // its bytes are.
        if let Ok(bytes) = std::fs::read(globs) {
            let text = String::from_utf8_lossy(&bytes);
            for line in text.lines() {
                let fields: Vec<&str> = line.split(':').collect();
                if fields.len() < 3 || fields[0].is_empty() || fields[2].len() < 3 {
                    continue;
                }
                let glob = fields[2].as_bytes();
                if fields[0].starts_with('#') || glob[0] != b'*' || glob[1] != b'.' {
                    continue;
                }
                let ext = &fields[2][1..];
                if ext.contains(['?', '*', '[']) || t.exact.contains_key(ext) {
                    continue;
                }
                t.set(ext, fields[1]);
            }
            return;
        }
    }
    for file in [
        "/etc/mime.types",
        "/etc/apache2/mime.types",
        "/etc/apache/mime.types",
        "/etc/httpd/conf/mime.types",
    ] {
        load_mime_file(std::path::Path::new(file), t);
    }
}

/// loadMimeFile: a mime.types file that opens is read whatever its bytes
/// are (bufio.Scanner and strings.Fields do not check UTF-8); a byte that
/// is not UTF-8 spoils only the field it is in.
#[cfg_attr(windows, allow(dead_code))]
fn load_mime_file(file: &std::path::Path, t: &mut MimeTable) {
    let Ok(bytes) = std::fs::read(file) else {
        return;
    };
    let text = String::from_utf8_lossy(&bytes);
    for line in text.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() <= 1 || fields[0].starts_with('#') {
            continue;
        }
        for e in &fields[1..] {
            if e.starts_with('#') {
                break;
            }
            t.set(&format!(".{e}"), fields[0]);
        }
    }
}

/// mime.TypeByExtension.
pub(crate) fn type_by_extension(ext: &str) -> String {
    static TABLE: OnceLock<MimeTable> = OnceLock::new();
    let t = TABLE.get_or_init(|| {
        let mut t = MimeTable::builtin();
        load_os_types(&mut t);
        t
    });
    if let Some(v) = t.exact.get(ext) {
        return v.clone();
    }
    t.lower
        .get(&ext.to_lowercase())
        .cloned()
        .unwrap_or_default()
}

#[cfg(windows)]
mod registry {
    //! HKEY_CLASSES_ROOT\.<ext>\Content Type, as mime.initMimeWindows reads it.
    type Hkey = isize;
    const HKEY_CLASSES_ROOT: Hkey = 0x8000_0000_u32 as i32 as isize;
    const KEY_READ: u32 = 0x20019;
    const ERROR_SUCCESS: i32 = 0;
    const ERROR_MORE_DATA: i32 = 234;
    const REG_SZ: u32 = 1;
    const REG_EXPAND_SZ: u32 = 2;

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn RegEnumKeyExW(
            key: Hkey,
            index: u32,
            name: *mut u16,
            name_len: *mut u32,
            reserved: *mut u32,
            class: *mut u16,
            class_len: *mut u32,
            last_write: *mut u64,
        ) -> i32;
        fn RegOpenKeyExW(
            key: Hkey,
            sub_key: *const u16,
            options: u32,
            sam: u32,
            result: *mut Hkey,
        ) -> i32;
        fn RegQueryValueExW(
            key: Hkey,
            value_name: *const u16,
            reserved: *mut u32,
            kind: *mut u32,
            data: *mut u8,
            data_len: *mut u32,
        ) -> i32;
        fn RegCloseKey(key: Hkey) -> i32;
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// UTF16ToString: up to the first NUL.
    fn from_wide(w: &[u16]) -> String {
        let end = w.iter().position(|c| *c == 0).unwrap_or(w.len());
        String::from_utf16_lossy(&w[..end])
    }

    fn sub_key_names() -> Vec<String> {
        let mut names = Vec::new();
        let mut buf = vec![0u16; 1024];
        let mut index = 0u32;
        loop {
            let mut len = buf.len() as u32;
            // SAFETY: buf outlives the call and len is its length in u16s;
            // the other out-pointers are optional and passed as null.
            let rc = unsafe {
                RegEnumKeyExW(
                    HKEY_CLASSES_ROOT,
                    index,
                    buf.as_mut_ptr(),
                    &mut len,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            };
            if rc == ERROR_MORE_DATA {
                buf.resize(buf.len() * 2, 0);
                continue;
            }
            if rc != ERROR_SUCCESS {
                break;
            }
            names.push(String::from_utf16_lossy(&buf[..len as usize]));
            index += 1;
        }
        names
    }

    fn content_type(name: &str) -> Option<String> {
        let mut key: Hkey = 0;
        let sub = wide(name);
        // SAFETY: sub is NUL-terminated and key receives the handle.
        if unsafe { RegOpenKeyExW(HKEY_CLASSES_ROOT, sub.as_ptr(), 0, KEY_READ, &mut key) }
            != ERROR_SUCCESS
        {
            return None;
        }
        let value = wide("Content Type");
        let mut buf = vec![0u8; 256];
        let out = loop {
            let mut kind = 0u32;
            let mut len = buf.len() as u32;
            // SAFETY: buf is len bytes long; value is NUL-terminated.
            let rc = unsafe {
                RegQueryValueExW(
                    key,
                    value.as_ptr(),
                    std::ptr::null_mut(),
                    &mut kind,
                    buf.as_mut_ptr(),
                    &mut len,
                )
            };
            if rc == ERROR_MORE_DATA {
                buf.resize((len as usize).max(buf.len() * 2), 0);
                continue;
            }
            if rc != ERROR_SUCCESS || (kind != REG_SZ && kind != REG_EXPAND_SZ) {
                break None;
            }
            let units: Vec<u16> = buf[..len as usize]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_le_bytes(*c))
                .collect();
            break Some(from_wide(&units));
        };
        // SAFETY: key was opened above.
        unsafe { RegCloseKey(key) };
        out
    }

    /// Every ".ext" key with a string "Content Type" value, in key order.
    pub fn content_types() -> Vec<(String, String)> {
        sub_key_names()
            .into_iter()
            .filter(|n| n.len() >= 2 && n.starts_with('.'))
            .filter_map(|n| content_type(&n).map(|v| (n, v)))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // A mime.types file with bytes that are not UTF-8 still loads, as
    // Go's loadMimeFile reads it (fs::read_to_string would refuse the
    // whole file).
    #[test]
    fn a_mime_types_file_with_stray_bytes_loads() {
        let file = std::env::temp_dir().join(format!("w13-mime-{}.types", std::process::id()));
        std::fs::write(
            &file,
            b"# caf\xe9 \xff\xfe\napplication/x-w13a w13a w13b # w13c\nimage/x-w13\xff w13d\n",
        )
        .unwrap();
        let mut t = MimeTable {
            exact: HashMap::new(),
            lower: HashMap::new(),
        };
        load_mime_file(&file, &mut t);
        let _ = std::fs::remove_file(&file);
        assert_eq!(
            t.exact.get(".w13a").map(String::as_str),
            Some("application/x-w13a")
        );
        assert_eq!(
            t.exact.get(".w13b").map(String::as_str),
            Some("application/x-w13a")
        );
        assert_eq!(t.exact.get(".w13c"), None);
    }

    #[test]
    fn names_and_paths() {
        assert!(is_reserved_name("CON"));
        // With an extension the answer is ntdll's (Windows 11 frees them).
        assert!(is_reserved_base_name(b"con"));
        assert!(is_reserved_base_name(b"COM1"));
        assert!(!is_reserved_name("contxt"));
        assert!(is_reserved_name("lpt\u{b9}"));
        assert!(is_reserved_name("CONIN$"));
        assert_eq!(is_reserved_name("nul "), cfg!(windows));
        assert!(!is_reserved_name("COM0"));
        assert!(!is_reserved_name("console"));
        assert_eq!(url_path_string("100%(x)!.txt"), "100%25%28x%29%21.txt");
        assert_eq!(url_path_string("a b&c'd.txt"), "a%20b&c%27d.txt");
        assert_eq!(url_path_string("#hash;x=1.txt"), "%23hash;x=1.txt");
        assert_eq!(url_path_string("a:b"), "./a:b");
        assert_eq!(url_path_string("\u{e7}ok.txt"), "%C3%A7ok.txt");
        assert_eq!(html_escape("a&b'<\">"), "a&amp;b&#39;&lt;&#34;&gt;");
        assert_eq!(path_base("/.."), "..");
        assert_eq!(path_base("/sub"), "sub");
        assert_eq!(ext("notes.txt."), ".");
        assert_eq!(ext("noext"), "");
        assert_eq!(
            lexical_join(Path::new("data/uploads"), &["..", "landing"]),
            PathBuf::from("data").join("landing")
        );
        assert_eq!(
            lexical_join(Path::new("."), &["..", "landing"]),
            PathBuf::from("..").join("landing")
        );
    }

    #[test]
    fn mime_rules() {
        let mut t = MimeTable::builtin();
        t.set(".TXT2", "text/plain");
        assert_eq!(t.lower[".txt2"], "text/plain; charset=utf-8");
        t.set(".odd", "text/plain; format=flowed");
        assert_eq!(t.exact[".odd"], "");
        t.set(".bad", "a b/c");
        assert!(!t.exact.contains_key(".bad"));
        assert_eq!(
            type_by_extension(".PNG").is_empty(),
            type_by_extension(".png").is_empty()
        );
    }
}
