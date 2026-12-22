//! The multipart half of the feedback and report handlers: the form
//! fields as `r.FormValue` reads them, and the image files as
//! services/feedback_upload_service.go and report_upload_service.go store
//! them (sniffImageUpload, the disk name, writeUploadFile). The caller
//! owns the attachment row and removes the file when its insert fails.

use crate::goresp::{GoError, Sentinel};
use crate::uploads::multipart::{FilePart, Form};
use crate::uploads::sniff;
use crate::web::Ctx;
use std::path::PathBuf;

/// The form's file-count ceiling in all four handlers.
pub(super) const MAX_FILES: usize = 5;

/// allowedFeedbackMimeTypes and allowedReportMimeTypes.
const ALLOWED: [&str; 4] = ["image/jpeg", "image/png", "image/gif", "image/webp"];

/// A form field as Go's string holds it: the bytes as sent.
pub(super) struct Field(Vec<u8>);

impl Field {
    pub(super) fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    /// The value for a comparison, a length or a query. A Rust String
    /// cannot hold bytes that are not UTF-8, so each of them is a NUL
    /// (`mux::bytes_with_nul`): the byte length, the rune count and the
    /// trimming Go sees are kept, and PostgreSQL refuses the value as it
    /// refuses Go's.
    pub(super) fn text(&self) -> String {
        crate::mux::bytes_with_nul(&self.0)
    }

    /// The value as Go's JSON encoder prints it inside an error text: a
    /// byte that is not UTF-8 as U+FFFD.
    pub(super) fn shown(&self) -> String {
        crate::gojson::go_lossy(&self.0)
    }
}

/// r.FormValue(key) after ParseMultipartForm: the URL query's first value,
/// then the form's.
pub(super) fn form_value(ctx: &Ctx, form: &Form, key: &str) -> Field {
    let from_query = crate::auth::handlers::query_all(ctx.request.uri().query(), key);
    Field(match from_query.into_iter().next() {
        Some(v) => v,
        None => form.value_bytes(key).to_vec(),
    })
}

/// The image on disk, ready for its attachment row.
#[derive(Debug)]
pub(super) struct StoredImage {
    /// pkg.SanitizeFilename of the part's name.
    pub filename: String,
    /// "/api/uploads/{16 hex}_{filename}".
    pub file_url: String,
    /// FileHeader.Size.
    pub file_size: i64,
    /// The sniffed type: one of the four allowed image types.
    pub mime_type: String,
    file: FileGuard,
}

impl StoredImage {
    /// The attachment row is written: the file stays.
    pub(super) fn keep(mut self) {
        self.file.0 = None;
    }
}

/// Removes the file unless the row was written. Go removes it when the
/// insert fails, which is also what a request cancelled before the insert
/// ends in (its context fails the insert).
#[derive(Debug)]
struct FileGuard(Option<PathBuf>);

impl Drop for FileGuard {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// An os.PathError as Go prints it: "open {path}: {errno text}". Rust adds
/// " (os error N)" and, outside Windows, prints libc's capitalised text.
fn path_error(op: &str, path: &std::path::Path, e: &std::io::Error) -> String {
    let mut text = e.to_string();
    if let Some(code) = e.raw_os_error() {
        if let Some(t) = text.strip_suffix(&format!(" (os error {code})")) {
            text = t.to_string();
        }
        if !cfg!(windows) {
            let mut chars = text.chars();
            if let Some(first) = chars.next() {
                text = first.to_lowercase().chain(chars).collect();
            }
        }
    }
    format!("{op} {}: {text}", path.display())
}

/// FeedbackUploadService.Upload and ReportUploadService.Upload up to the
/// row: the size cap, the sniffed type against the image list (the claimed
/// Content-Type is never read), the random disk name and the write.
/// `reject` is each service's own refusal text.
pub(super) async fn store_image(
    upload_dir: &str,
    part: &FilePart,
    max_size: i64,
    reject: &str,
) -> Result<StoredImage, GoError> {
    if part.size() > max_size {
        return Err(GoError::new(
            Sentinel::BadRequest,
            format!("file too large (max {}MB)", max_size / (1024 * 1024)),
        ));
    }
    let sniffed = sniff::normalize_mime(sniff::detect_content_type(&part.data));
    if !ALLOWED.contains(&sniffed.as_str()) {
        return Err(GoError::new(
            Sentinel::BadRequest,
            format!("{reject} (got: {sniffed})"),
        ));
    }
    let mut raw = [0u8; 8];
    getrandom::fill(&mut raw).map_err(|e| {
        GoError::chain(
            Sentinel::Internal,
            format!("failed to generate random filename: {e}"),
        )
    })?;
    let prefix: String = raw.iter().map(|b| format!("{b:02x}")).collect();
    let filename = sniff::sanitize_filename(&part.filename);
    let disk = format!("{prefix}_{filename}");
    let Some(dest) = crate::uploads::safe_join(upload_dir, &disk) else {
        return Err(GoError::new(
            Sentinel::BadRequest,
            "invalid upload destination",
        ));
    };
    // writeUploadFile: os.Create, io.Copy, Close; the file is removed when
    // the copy or the close fails.
    let (path, data) = (dest.clone(), part.data.clone());
    let written = tokio::task::spawn_blocking(move || {
        use std::io::Write;
        let mut file = std::fs::File::create(&path)
            .map_err(|e| format!("failed to create file: {}", path_error("open", &path, &e)))?;
        // A failed close is Go's "failed to finalize file"; dropping a
        // std File reports none.
        let copied = file.write_all(&data);
        drop(file);
        match copied {
            Ok(()) => Ok(()),
            Err(e) => {
                let _ = std::fs::remove_file(&path);
                Err(format!(
                    "failed to save file: {}",
                    path_error("write", &path, &e)
                ))
            }
        }
    })
    .await
    .unwrap_or_else(|e| Err(format!("failed to save file: {e}")));
    if let Err(text) = written {
        return Err(GoError::chain(Sentinel::Internal, text));
    }
    Ok(StoredImage {
        filename,
        file_url: format!("/api/uploads/{disk}"),
        file_size: part.size(),
        mime_type: sniffed,
        file: FileGuard(Some(dest)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n0123";

    fn part(name: &str, data: &[u8]) -> FilePart {
        FilePart {
            filename: name.into(),
            // The claimed type is never trusted.
            header: vec![("Content-Type".into(), "text/plain".into())],
            data: data.to_vec(),
        }
    }

    fn temp_dir(tag: &str) -> (std::path::PathBuf, String) {
        let dir = std::env::temp_dir().join(format!("hichat-forms-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let base = dir.to_string_lossy().into_owned();
        (dir, base)
    }

    #[tokio::test]
    async fn stores_only_sniffed_images() {
        let (dir, base) = temp_dir("store");
        let s = store_image(&base, &part("..\\x/ka\u{202e}t.png", PNG), 1 << 20, "no")
            .await
            .unwrap();
        assert_eq!(
            (s.filename.as_str(), s.mime_type.as_str(), s.file_size),
            ("kat.png", "image/png", PNG.len() as i64)
        );
        let disk = s
            .file_url
            .strip_prefix("/api/uploads/")
            .unwrap()
            .to_string();
        assert_eq!(disk.len(), 16 + 1 + "kat.png".len());
        assert!(disk[..16].bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(std::fs::read(dir.join(&disk)).unwrap(), PNG);
        s.keep();
        assert!(dir.join(&disk).exists());

        // Dropped without its row: the file goes.
        let s = store_image(&base, &part("a.gif", b"GIF89a..."), 1 << 20, "no")
            .await
            .unwrap();
        let disk2 = s
            .file_url
            .strip_prefix("/api/uploads/")
            .unwrap()
            .to_string();
        assert_eq!(s.mime_type, "image/gif");
        drop(s);
        assert!(!dir.join(&disk2).exists());

        let e = store_image(&base, &part("a.png", PNG), 4, "no")
            .await
            .unwrap_err();
        assert_eq!(e.message(), "bad request: file too large (max 0MB)");
        let e = store_image(&base, &part("a.png", PNG), 3 << 20, "no")
            .await
            .map(|_| ());
        assert!(e.is_ok());
        let e = store_image(&base, &part("a.png", b"hello"), 1 << 20, "only images")
            .await
            .unwrap_err();
        assert_eq!(e.message(), "bad request: only images (got: text/plain)");
        let e = store_image(&base, &part("a.png", b""), 1 << 20, "only images")
            .await
            .unwrap_err();
        assert_eq!(e.message(), "bad request: only images (got: text/plain)");
        // SVG and HTML never pass, whatever the name or the claimed type.
        let e = store_image(&base, &part("a.png", b"<svg></svg>"), 1 << 20, "x")
            .await
            .unwrap_err();
        assert_eq!(e.message(), "bad request: x (got: text/plain)");
        let e = store_image(&base, &part("a.png", b"<html>"), 1 << 20, "x")
            .await
            .unwrap_err();
        assert_eq!(e.message(), "bad request: x (got: text/html)");
        // The size cap is checked before the type.
        let e = store_image(&base, &part("a.txt", b"hello"), 2, "x")
            .await
            .unwrap_err();
        assert_eq!(e.message(), "bad request: file too large (max 0MB)");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn names_and_create_failures() {
        let (dir, base) = temp_dir("names");
        let s = store_image(&base, &part("..", PNG), 1 << 20, "x")
            .await
            .unwrap();
        assert_eq!(s.filename, "unnamed");
        drop(s);
        // A missing upload dir is os.Create's error, with Go's text shape.
        let missing = dir.join("nope").to_string_lossy().into_owned();
        let e = store_image(&missing, &part("a.png", PNG), 1 << 20, "x")
            .await
            .unwrap_err();
        let text = e.message();
        assert!(
            text.starts_with("failed to create file: open ") && !text.contains("os error"),
            "{text}"
        );
        assert_eq!(e.sentinel, Sentinel::Internal);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn path_error_text() {
        let e = std::io::Error::from_raw_os_error(2);
        let text = path_error("open", std::path::Path::new("x"), &e);
        if cfg!(windows) {
            // The system's own text, in the system's language.
            assert!(
                text.starts_with("open x: ") && text.len() > 8 && !text.contains("os error"),
                "{text}"
            );
        } else {
            assert_eq!(text, "open x: no such file or directory");
        }
    }

    #[test]
    fn field_forms() {
        let f = Field(b"a\xffb".to_vec());
        assert_eq!(f.text(), "a\0b");
        assert_eq!(f.shown(), "a\u{fffd}b");
        assert_eq!(f.as_bytes().len(), 3);
    }
}
