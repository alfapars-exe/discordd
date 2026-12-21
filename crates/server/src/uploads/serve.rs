//! GET /api/uploads/... (handlers/upload_download.go UploadDownloadHandler):
//! the path rules, the access decision (access.rs), the sniffed type and
//! headers, then the bytes streamed from disk by crate::servecontent (Go's
//! http.ServeContent).

use super::access::{self, Decision};
use crate::goresp;
use crate::servecontent::Req;
use crate::web::{App, Ctx, HandlerFuture};
use axum::body::Body;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Response, StatusCode};
use std::sync::Arc;
use std::time::UNIX_EPOCH;
use tokio::io::AsyncSeekExt;

const PREFIX: &str = "/api/uploads/";

/// inlineMimes: the sniffed types the browser may render in place.
const INLINE: [&str; 14] = [
    "image/jpeg",
    "image/png",
    "image/gif",
    "image/webp",
    "image/bmp",
    "image/avif",
    "image/x-icon",
    "video/mp4",
    "video/webm",
    "audio/mpeg",
    "audio/ogg",
    "application/ogg",
    "audio/wave",
    "application/pdf",
];

fn not_found() -> Response<Body> {
    goresp::http_error(StatusCode::NOT_FOUND, "404 page not found")
}

/// UploadDownloadHandler.Serve.
pub fn serve(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        // r.URL.Path is the unescaped path.
        let path = crate::mux::path_unescape(ctx.request.uri().path());
        let name = path.strip_prefix(PREFIX).unwrap_or(&path).to_string();
        if name.is_empty() || name.contains("..") || name.contains('\\') {
            return not_found();
        }
        let rooted = format!("/{name}");
        if crate::mux::path_clean(&rooted) != rooted {
            return not_found();
        }
        let file_url = format!("{PREFIX}{name}");
        let creds = access::Creds::of(&ctx);
        let decision = match access::authorize(&app, &creds, &file_url).await {
            Ok(d) => d,
            Err(access::Failure::BotToken) => {
                return goresp::error_message(
                    StatusCode::NOT_IMPLEMENTED,
                    "not implemented in the Rust server yet: bot token authentication",
                );
            }
            Err(access::Failure::Db(e)) => {
                eprintln!(
                    "ERROR media access lookup failed request_id={} err={e}",
                    ctx.request_id
                );
                crate::logx::diagnostic_error(
                    500,
                    "HTTP_INTERNAL",
                    "internal",
                    &crate::logx::err_text(&e),
                );
                return goresp::write_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "media access lookup failed",
                    "INTERNAL",
                    &ctx.request_id,
                );
            }
        };
        match decision {
            Decision::RequiresAuth => {
                goresp::error_message(StatusCode::UNAUTHORIZED, "authentication required")
            }
            Decision::Forbidden => {
                goresp::error_message(StatusCode::FORBIDDEN, "no access to this resource")
            }
            Decision::NotFound => not_found(),
            Decision::Public | Decision::Allowed => {
                serve_file(&app.uploads.upload_dir, Req::of(&ctx), &name).await
            }
        }
    })
}

/// downloadName: the on-disk name without its "{16 hex}_" prefix.
fn download_name(name: &str) -> String {
    let base = match name.rfind('/') {
        Some(i) => &name[i + 1..],
        None => name,
    };
    let b = base.as_bytes();
    let stripped = if b.len() > 16
        && b[16] == b'_'
        && b[..16]
            .iter()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(c))
    {
        &base[17..]
    } else {
        base
    };
    if stripped.is_empty() || stripped == "." {
        "download".into()
    } else {
        stripped.into()
    }
}

fn rfc5987(s: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::new();
    for &c in s.as_bytes() {
        if c.is_ascii_alphanumeric() || b"!#$&+-.^_`|~".contains(&c) {
            out.push(c as char);
        } else {
            out.push('%');
            out.push(HEX[(c >> 4) as usize] as char);
            out.push(HEX[(c & 15) as usize] as char);
        }
    }
    out
}

/// contentDisposition: the ASCII fallback and the RFC 5987 form.
pub fn content_disposition(disp: &str, filename: &str) -> String {
    let mut clean: String = filename
        .chars()
        .filter(|&c| !((c as u32) < 0x20 || c as u32 == 0x7f))
        .collect();
    if clean.is_empty() {
        clean = "download".into();
    }
    let mut ascii = String::new();
    for c in clean.chars() {
        match c {
            '"' | '\\' => {
                ascii.push('\\');
                ascii.push(c);
            }
            c if c as u32 > 0x7e => ascii.push('_'),
            c => ascii.push(c),
        }
    }
    format!(
        "{disp}; filename=\"{ascii}\"; filename*=UTF-8''{}",
        rfc5987(&clean)
    )
}

fn set(headers: &mut HeaderMap, name: &'static str, value: &str) {
    if let Ok(v) = HeaderValue::from_str(value) {
        headers.insert(HeaderName::from_static(name), v);
    }
}

/// serveFile.
async fn serve_file(upload_dir: &str, req: Req<'_>, name: &str) -> Response<Body> {
    let Some(full) = super::safe_join(upload_dir, name) else {
        return not_found();
    };
    let Ok(mut file) = tokio::fs::File::open(&full).await else {
        return not_found();
    };
    let meta = match file.metadata().await {
        Ok(m) if !m.is_dir() => m,
        _ => return not_found(),
    };
    let read_failed = |msg: &str, e: std::io::Error| {
        eprintln!("ERROR {msg} request_id={} err={e}", req.request_id);
        goresp::write_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            msg,
            "INTERNAL",
            req.request_id,
        )
    };
    let head = match crate::servecontent::read_sniff(&mut file).await {
        Ok(h) => h,
        Err(e) => return read_failed("failed to read file", e),
    };
    if let Err(e) = file.seek(std::io::SeekFrom::Start(0)).await {
        return read_failed("failed to rewind file", e);
    }
    let sniffed = super::sniff::detect_content_type(&head);
    let mime = super::sniff::refine_mime(&super::sniff::normalize_mime(sniffed), name);
    let mut headers = HeaderMap::new();
    set(&mut headers, "cache-control", "private, max-age=3600");
    set(&mut headers, "x-content-type-options", "nosniff");
    let fname = download_name(name);
    if INLINE.contains(&mime.as_str()) {
        set(&mut headers, "content-type", &mime);
        set(
            &mut headers,
            "content-disposition",
            &content_disposition("inline", &fname),
        );
    } else {
        set(&mut headers, "content-type", "application/octet-stream");
        set(
            &mut headers,
            "content-disposition",
            &content_disposition("attachment", &fname),
        );
        set(&mut headers, "content-security-policy", "sandbox");
    }
    // Go's ModTime keeps nanoseconds; Last-Modified and the date checks use
    // whole seconds.
    let mod_secs = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64);
    // The type is set, so the empty name's extension is never consulted.
    crate::servecontent::serve_content(req, headers, "", mod_secs, file, meta.len()).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(download_name("0123456789abcdef_cat.png"), "cat.png");
        assert_eq!(download_name("soundboard/0123456789abcdef_"), "download");
        assert_eq!(
            content_disposition("inline", "a\"b\u{e7}.png"),
            "inline; filename=\"a\\\"b_.png\"; filename*=UTF-8''a%22b%C3%A7.png"
        );
    }
}
