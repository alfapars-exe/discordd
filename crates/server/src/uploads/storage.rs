//! The reusable attachment storage for multipart message sends: the file
//! half of services/upload_service.go (UploadService.Upload) and the form
//! limits of pkg.LimitedParseMultipartFormN. The caller owns the database
//! row (attachments, dm_attachments, group_dm_attachments) and the
//! transaction; this module only checks, names, sniffs and writes the file,
//! and removes it again when the caller's insert fails.
//!
//! Usage, as the Go send handlers run it:
//!
//! ```ignore
//! let form = uploads::multipart::parse_limited_n(&mut ctx, max_size, n).await?; // 400 on Err
//! for part in form.files.get("files").into_iter().flatten() {
//!     let stored = uploads::storage::store(&app.uploads.upload_dir, part, max_size, encrypted)?;
//!     // INSERT the row from stored.{filename, file_url, file_size, mime_type};
//!     // on failure: uploads::storage::discard(&app.uploads.upload_dir, &stored);
//! }
//! ```

use super::multipart::FilePart;
use super::sniff;
use crate::goresp::{GoError, Sentinel};

/// cfg.Upload.MaxSize: UPLOAD_MAX_SIZE (strconv.ParseInt) else 25 MiB;
/// Err with the value when Go would refuse to start.
pub fn max_size_from_env() -> Result<i64, String> {
    match std::env::var_os("UPLOAD_MAX_SIZE") {
        None => Ok(26_214_400),
        Some(v) => {
            let raw = v.to_string_lossy().into_owned();
            let digits = raw.strip_prefix(['+', '-']).unwrap_or(&raw);
            if digits.is_empty() || !digits.bytes().all(|c| c.is_ascii_digit()) {
                return Err(raw);
            }
            raw.parse::<i64>().map_err(|_| raw)
        }
    }
}

/// The stored file, ready for its attachment row.
#[derive(Debug, Clone)]
pub struct Stored {
    /// models.Attachment.Filename: pkg.SanitizeFilename of the part's name.
    pub filename: String,
    /// "/api/uploads/{16 hex}_{filename}".
    pub file_url: String,
    /// FileHeader.Size.
    pub file_size: i64,
    /// The sniffed and refined type, or the claimed one for encrypted files.
    pub mime_type: String,
}

/// The claimed type: the part's Content-Type before any ';', trimmed, or
/// application/octet-stream.
fn claimed_type(part: &FilePart) -> String {
    let claimed = part.header_get("Content-Type");
    let claimed = if claimed.is_empty() {
        "application/octet-stream"
    } else {
        claimed
    };
    claimed.split(';').next().unwrap_or("").trim().to_string()
}

/// UploadService.Upload without the row: the size cap, the recorded type,
/// the disk name and the write. Errors are Go's: a bad request for the cap,
/// internal for the disk.
pub fn store(
    upload_dir: &str,
    part: &FilePart,
    max_size: i64,
    encrypted: bool,
) -> Result<Stored, GoError> {
    if part.size() > max_size {
        return Err(GoError::new(
            Sentinel::BadRequest,
            format!("file too large (max {}MB)", max_size / (1024 * 1024)),
        ));
    }
    let mime_type = if encrypted {
        claimed_type(part)
    } else {
        let sniffed = sniff::normalize_mime(sniff::detect_content_type(&part.data));
        sniff::refine_mime(&sniffed, &part.filename)
    };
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
    let Some(dest) = super::safe_join(upload_dir, &disk) else {
        return Err(GoError::new(
            Sentinel::BadRequest,
            "invalid upload destination",
        ));
    };
    if let Err(e) = std::fs::write(&dest, &part.data) {
        let _ = std::fs::remove_file(&dest);
        return Err(GoError::chain(
            Sentinel::Internal,
            format!("failed to save file: {e}"),
        ));
    }
    Ok(Stored {
        filename,
        file_url: format!("/api/uploads/{disk}"),
        file_size: part.size(),
        mime_type,
    })
}

/// The file of a stored upload whose row was never written.
pub fn discard(upload_dir: &str, stored: &Stored) {
    super::remove_files_by_url(upload_dir, std::slice::from_ref(&stored.file_url));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stores_and_discards() {
        let dir = std::env::temp_dir().join(format!("hichat-storage-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let base = dir.to_string_lossy().into_owned();
        let part = FilePart {
            filename: "../ka\u{202e}t.png".into(),
            header: vec![("Content-Type".into(), "Image/PNG; x=1".into())],
            data: b"\x89PNG\r\n\x1a\nrest".to_vec(),
        };
        let s = store(&base, &part, 1 << 20, false).unwrap();
        assert_eq!(
            (s.filename.as_str(), s.mime_type.as_str()),
            ("kat.png", "image/png")
        );
        assert!(s.file_url.starts_with("/api/uploads/") && s.file_url.ends_with("_kat.png"));
        let enc = store(&base, &part, 1 << 20, true).unwrap();
        assert_eq!(enc.mime_type, "Image/PNG");
        let big = store(&base, &part, 4, false).unwrap_err();
        assert_eq!(big.message(), "bad request: file too large (max 0MB)");
        discard(&base, &s);
        discard(&base, &enc);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        let _ = std::fs::remove_dir(&dir);
    }
}
