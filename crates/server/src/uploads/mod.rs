//! The upload directory's shared rules: pkg.SafeJoin (server/pkg/safepath.go)
//! and removeUploadFilesByURL (services/upload_cleanup.go), which deletes the
//! files of `/api/uploads/...` URLs once their rows are gone.

use std::path::{MAIN_SEPARATOR, PathBuf};

pub mod access;
pub mod avatar;
pub mod cleanup;
pub mod expressions;
pub mod gif;
pub mod httpproxy;
pub mod image;
pub mod klipy;
pub mod multipart;
pub mod serve;
pub mod sniff;
// The multipart channel/DM/group sends will call it (parity-notes/uploads.md).
#[allow(dead_code)]
pub mod storage;

/// The uploads domain: the directory every upload handler writes under.
pub struct Uploads {
    pub upload_dir: String,
    /// cfg.Klipy.APIKey: KLIPY_API_KEY as set, else "".
    pub klipy_api_key: String,
    /// The account asset cleanup job's status, for /api/health.
    pub cleanup: std::sync::Arc<cleanup::Cleanup>,
}

/// os.MkdirAll(dir, 0o750): an empty path is an error.
pub fn create_upload_dir(dir: &str) -> std::io::Result<()> {
    if dir.is_empty() {
        return Err(std::io::Error::from(std::io::ErrorKind::NotFound));
    }
    crate::gofs::mkdir_all(std::path::Path::new(dir), 0o750)
}

impl Uploads {
    pub fn new(upload_dir: String) -> Self {
        Uploads {
            upload_dir,
            klipy_api_key: std::env::var_os("KLIPY_API_KEY")
                .map(|v| v.to_string_lossy().into_owned())
                .unwrap_or_default(),
            cleanup: Default::default(),
        }
    }
}

const UPLOAD_URL_PREFIX: &str = "/api/uploads/";

/// cfg.Upload.Dir: UPLOAD_DIR as set (even empty, which turns cleanup off),
/// else ./data/uploads.
pub fn upload_dir_from_env() -> String {
    match std::env::var_os("UPLOAD_DIR") {
        Some(v) => v.to_string_lossy().into_owned(),
        None => "./data/uploads".to_string(),
    }
}

fn is_sep(c: char) -> bool {
    c == '/' || (cfg!(windows) && c == '\\')
}

/// filepath.Clean for an absolute path: one separator between elements, no
/// "." elements, ".." resolved lexically (and dropped at the root).
fn clean_absolute(path: &str) -> String {
    // The volume ("C:" or "\\server\share") stays as it is on Windows.
    let (volume, rest) = split_volume(path);
    let mut parts: Vec<&str> = Vec::new();
    for part in rest.split(is_sep) {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            p => parts.push(p),
        }
    }
    let sep = MAIN_SEPARATOR.to_string();
    let volume = if cfg!(windows) {
        volume.replace('/', "\\")
    } else {
        volume.to_string()
    };
    format!("{volume}{sep}{}", parts.join(&sep))
}

fn split_volume(path: &str) -> (&str, &str) {
    if !cfg!(windows) {
        return ("", path);
    }
    let b = path.as_bytes();
    if b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic() {
        return path.split_at(2);
    }
    // UNC: \\server\share
    if b.len() > 2 && is_sep(b[0] as char) && is_sep(b[1] as char) {
        let mut seps = path
            .char_indices()
            .skip(2)
            .filter(|(_, c)| is_sep(*c))
            .map(|(i, _)| i);
        if let (Some(_), Some(end)) = (seps.next(), seps.next()) {
            return path.split_at(end);
        }
        return (path, "");
    }
    ("", path)
}

/// pkg.SafeJoin: `child` under `base`, or None when it would leave it.
pub fn safe_join(base: &str, child: &str) -> Option<PathBuf> {
    if child.contains('\0') {
        return None;
    }
    let abs = std::path::absolute(base).ok()?;
    let abs_base = clean_absolute(&abs.to_string_lossy());
    let cleaned = clean_absolute(&format!("{abs_base}{MAIN_SEPARATOR}{child}"));
    // As in Go, a base at the root admits nothing but itself: "/" plus the
    // separator is "//", which no cleaned path starts with.
    let inside = cleaned.starts_with(&format!("{abs_base}{MAIN_SEPARATOR}")) || cleaned == abs_base;
    inside.then(|| PathBuf::from(cleaned))
}

/// removeUploadFilesByURL: best effort, never past the traversal guard.
pub async fn remove_files_by_url(upload_dir: &str, file_urls: &[String]) {
    if upload_dir.is_empty() || file_urls.is_empty() {
        return;
    }
    let (dir, urls) = (upload_dir.to_string(), file_urls.to_vec());
    let _ = tokio::task::spawn_blocking(move || remove_files_by_url_blocking(&dir, &urls)).await;
}

fn remove_files_by_url_blocking(upload_dir: &str, file_urls: &[String]) {
    if upload_dir.is_empty() {
        return;
    }
    for url in file_urls {
        let Some(rel) = url.strip_prefix(UPLOAD_URL_PREFIX) else {
            eprintln!("WARN service.upload_cleanup skipping non-upload file_url url={url}");
            crate::logx::Rec::warn("service.upload_cleanup", "skipping non-upload file_url")
                .str("url", url)
                .forward();
            continue;
        };
        if rel.is_empty() {
            eprintln!(
                "WARN service.upload_cleanup skipping empty file_url after prefix strip url={url}"
            );
            crate::logx::Rec::warn(
                "service.upload_cleanup",
                "skipping empty file_url after prefix strip",
            )
            .str("url", url)
            .forward();
            continue;
        }
        let Some(full) = safe_join(upload_dir, rel) else {
            eprintln!(
                "WARN service.upload_cleanup refusing to remove file outside upload dir url={url}"
            );
            crate::logx::Rec::warn(
                "service.upload_cleanup",
                "refusing to remove file outside upload dir",
            )
            .str("url", url)
            .err("err", &format!("safejoin: {rel:?} escapes {upload_dir:?}"))
            .forward();
            continue;
        };
        // os.Remove: a file, else an (empty) directory.
        if let Err(e) = std::fs::remove_file(&full) {
            if e.kind() == std::io::ErrorKind::NotFound {
                continue;
            }
            if std::fs::remove_dir(&full).is_err() {
                eprintln!(
                    "WARN service.upload_cleanup failed to remove upload file url={url} err={e}"
                );
                crate::logx::Rec::warn("service.upload_cleanup", "failed to remove upload file")
                    .str("url", url)
                    .err("err", &format!("remove {}: {e}", full.display()))
                    .forward();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joins_inside_the_base_only() {
        let base = std::env::temp_dir().join("hichat-safejoin");
        let base = base.to_string_lossy().into_owned();
        let abs = clean_absolute(&base);
        let sep = MAIN_SEPARATOR;
        assert_eq!(
            safe_join(&base, "a/b.png").unwrap(),
            PathBuf::from(format!("{abs}{sep}a{sep}b.png"))
        );
        assert_eq!(
            safe_join(&base, "a/../c.png").unwrap(),
            PathBuf::from(format!("{abs}{sep}c.png"))
        );
        assert_eq!(safe_join(&base, ".").unwrap(), PathBuf::from(&abs));
        assert!(safe_join(&base, "../x").is_none());
        assert!(safe_join(&base, "a/../../x").is_none());
        assert!(safe_join(&base, "a\0b").is_none());
        assert_eq!(
            safe_join(&base, "//a///b").unwrap(),
            PathBuf::from(format!("{abs}{sep}a{sep}b"))
        );
        if cfg!(windows) {
            assert!(safe_join(&base, "..\\x").is_none());
        }
    }
}
