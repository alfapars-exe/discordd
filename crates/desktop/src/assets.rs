//! Answers `app://hichat/<path>` from the client build on disk.
use std::path::Path;

use crate::asset_path;

/// From `setupCSP` in electron/main.ts, unchanged. Tauri's IPC goes to
/// `https://ipc.localhost`, which `connect-src https:` already allows, so
/// nothing is loosened for it.
const CSP: &str = "default-src 'self' app: file:; \
     script-src 'self' 'wasm-unsafe-eval' app: file: blob:; \
     style-src 'self' 'unsafe-inline' app: file:; \
     img-src 'self' data: blob: app: file: https:; \
     font-src 'self' data: app: file:; \
     media-src 'self' blob: app: file:; \
     connect-src 'self' app: file: ws: wss: https:; \
     worker-src 'self' blob:; \
     frame-ancestors 'none'; \
     frame-src 'none'; \
     object-src 'none'; \
     base-uri 'self'";

/// On every response, relayed ones included.
pub const SECURITY_HEADERS: &[(&str, &str)] = &[
    ("content-security-policy", CSP),
    ("x-content-type-options", "nosniff"),
    ("x-frame-options", "DENY"),
    ("referrer-policy", "strict-origin-when-cross-origin"),
];

pub struct Asset {
    pub status: u16,
    pub reason: &'static str,
    pub content_type: &'static str,
    pub body: Vec<u8>,
}

impl Asset {
    fn error(status: u16, reason: &'static str) -> Self {
        Self {
            status,
            reason,
            content_type: "text/plain; charset=utf-8",
            body: reason.as_bytes().to_vec(),
        }
    }
}

/// `nosniff` is on, so a wrong type here breaks the page.
fn content_type(path: &Path) -> &'static str {
    let extension = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match extension.as_str() {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json",
        "webmanifest" => "application/manifest+json",
        "txt" | "md" => "text/plain; charset=utf-8",
        "wasm" => "application/wasm",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "ico" => "image/x-icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "mp3" => "audio/mpeg",
        "ogg" | "opus" => "audio/ogg",
        "wav" => "audio/wav",
        "m4a" => "audio/mp4",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        _ => "application/octet-stream",
    }
}

/// `document` is true for a page load. Only that may fall back to index.html,
/// and only for a route: a missing script must stay a 404, or the page would
/// receive HTML in its place.
pub fn respond(url: &str, method: &str, document: bool, root: &Path) -> Asset {
    if !matches!(method, "GET" | "HEAD") {
        return Asset::error(405, "Method Not Allowed");
    }
    let path = match asset_path::resolve(url, root) {
        Ok(path) => path,
        Err(reason) => {
            eprintln!("[assets] refused a request: {reason:?}");
            return Asset::error(404, "Not Found");
        }
    };
    let mut asset = if let Some(body) = read_inside(&path, root) {
        Asset {
            status: 200,
            reason: "OK",
            content_type: content_type(&path),
            body,
        }
    } else if document && path.extension().is_none() {
        match read_inside(&root.join("index.html"), root) {
            Some(index) => Asset {
                status: 200,
                reason: "OK",
                content_type: "text/html; charset=utf-8",
                body: with_root_base(index),
            },
            None => Asset::error(404, "Not Found"),
        }
    } else {
        Asset::error(404, "Not Found")
    };
    if method == "HEAD" {
        asset.body.clear();
    }
    asset
}

/// Refuses a link or junction that leads out of the build.
fn read_inside(path: &Path, root: &Path) -> Option<Vec<u8>> {
    let real = path.canonicalize().ok()?;
    let inside = real.is_file() && real.starts_with(root.canonicalize().ok()?);
    inside.then(|| std::fs::read(real).ok()).flatten()
}

/// The build refers to its files as `./assets/…`; under a deep route those
/// would be looked up next to the route.
fn with_root_base(index: Vec<u8>) -> Vec<u8> {
    match String::from_utf8(index) {
        Ok(text) => text
            .replacen("<head>", "<head><base href=\"/\">", 1)
            .into_bytes(),
        Err(error) => error.into_bytes(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::test_dir;
    use std::fs;

    #[test]
    fn files_routes_and_missing_assets() {
        let dir = test_dir("assets");
        let root = dir.join("dist");
        fs::create_dir_all(root.join("assets")).expect("dir");
        fs::write(root.join("index.html"), "<html><head></head></html>").expect("write");
        fs::write(root.join("assets/main.js"), "1").expect("write");
        fs::write(dir.join("secret.txt"), "secret").expect("write");
        let get = |url: &str, document| respond(url, "GET", document, &root);

        let index = get("app://hichat/", true);
        assert_eq!(
            (index.status, index.content_type),
            (200, "text/html; charset=utf-8")
        );
        assert!(!String::from_utf8_lossy(&index.body).contains("<base"));
        let script = get("app://hichat/assets/main.js", false);
        assert_eq!(
            (script.status, script.content_type),
            (200, "text/javascript; charset=utf-8")
        );

        let route = get("app://hichat/channels/1/2", true);
        assert_eq!(route.status, 200);
        assert!(String::from_utf8_lossy(&route.body).contains("<head><base href=\"/\">"));

        for (url, document) in [
            ("app://hichat/assets/gone.js", false),
            ("app://hichat/assets/gone.js", true),
            ("app://hichat/channels/1", false),
            ("app://hichat/assets", false),
            ("app://hichat/foo%2f..%2f..%2fsecret.txt", true),
            ("app://hichat/..%5csecret.txt", true),
            ("app://evil/index.html", true),
        ] {
            assert_eq!(get(url, document).status, 404, "{url}");
        }
        assert_eq!(respond("app://hichat/", "POST", false, &root).status, 405);
        assert!(
            respond("app://hichat/", "HEAD", false, &root)
                .body
                .is_empty()
        );
        fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn the_policy_has_no_unsafe_script_source() {
        let scripts = CSP
            .split(';')
            .find(|part| part.trim().starts_with("script-src"))
            .expect("script-src");
        assert!(!scripts.contains("unsafe-inline") && !scripts.contains("'unsafe-eval'"));
        assert!(!scripts.contains("https:"));
    }
}
