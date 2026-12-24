//! The multipart half of the feedback and report handlers: the form
//! fields as `r.FormValue` reads them, and the image files as
//! services/feedback_upload_service.go and report_upload_service.go store
//! them (sniffImageUpload, the disk name, writeUploadFile). The caller
//! owns the attachment row: [`FileGuard::record`] ties the file to it.
//!
//! The forms are parsed with ReadForm's own storage
//! (`multipart::parse_limited_n_spooled`), so a file is in memory or a
//! section of the form's temp file, and is copied from there to the upload
//! directory without a second copy in memory.
use crate::logx::err_text;

use crate::goresp::{GoError, Sentinel};
use crate::uploads::multipart::{Form, SpooledFile};
use crate::uploads::sniff;
use crate::web::Ctx;
use std::future::Future;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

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
pub(super) fn form_value<F>(ctx: &Ctx, form: &Form<F>, key: &str) -> Field {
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
}

/// The stored file until its row exists: dropped, it removes the file.
#[derive(Debug)]
pub(super) struct FileGuard(Option<PathBuf>);

impl FileGuard {
    /// CreateAttachment for the stored file. The row decides at once: once
    /// the insert has succeeded the file stays whatever the caller does
    /// next (Go never removes it after that), and a failed insert, or one
    /// that is abandoned, removes it (`os.Remove(destPath)`).
    pub(super) async fn record<T>(
        mut self,
        insert: impl Future<Output = Result<T, GoError>>,
    ) -> Result<T, GoError> {
        let row = insert.await?;
        self.0 = None;
        Ok(row)
    }
}

impl Drop for FileGuard {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// How storing a part failed.
#[derive(Debug)]
pub(super) enum StoreError {
    /// `fh.Open()` failed, with the error's text: the handler's own case,
    /// before the upload service is called.
    Open(String),
    /// The upload service's error.
    Upload(GoError),
}

/// An os.PathError as Go prints it: "open {path}: {errno text}". Rust adds
/// " (os error N)" and, outside Windows, prints libc's capitalised text.
fn path_error(op: &str, path: &Path, e: &io::Error) -> String {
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

/// The file writeUploadFile writes to. `finalize` stands for
/// `destFile.Close()`, the one place where Go learns that a write which
/// seemed to succeed did not reach the file.
trait Dest: Write {
    fn finalize(self) -> io::Result<()>;
}

impl Dest for std::fs::File {
    /// Dropping a std File throws the close's result away, so the handle is
    /// taken out of it and closed here, as os.File.Close does: close(2), or
    /// CloseHandle on Windows. No flush to the device.
    fn finalize(self) -> io::Result<()> {
        close_file(self)
    }
}

#[cfg(unix)]
fn close_file(file: std::fs::File) -> io::Result<()> {
    use std::os::fd::IntoRawFd;
    unsafe extern "C" {
        fn close(fd: i32) -> i32;
    }
    let fd = file.into_raw_fd();
    // SAFETY: into_raw_fd gave up the File's ownership of fd, so it is
    // closed exactly once, here.
    if unsafe { close(fd) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(windows)]
fn close_file(file: std::fs::File) -> io::Result<()> {
    use std::os::windows::io::IntoRawHandle;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CloseHandle(handle: *mut std::ffi::c_void) -> i32;
    }
    let handle = file.into_raw_handle();
    // SAFETY: into_raw_handle gave up the File's ownership of the handle,
    // so it is closed exactly once, here.
    if unsafe { CloseHandle(handle) } != 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// io.Copy: which side failed.
enum CopyError {
    Read(io::Error),
    Write(io::Error),
}

fn copy(src: &mut dyn Read, dest: &mut dyn Write) -> Result<(), CopyError> {
    let mut buf = vec![0u8; 32 * 1024];
    loop {
        let n = match src.read(&mut buf) {
            Ok(0) => return Ok(()),
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(CopyError::Read(e)),
        };
        dest.write_all(&buf[..n]).map_err(CopyError::Write)?;
    }
}

/// writeUploadFile(destPath, src, "failed to create file", "failed to save
/// file", "failed to finalize file"): os.Create, io.Copy, Close. The guard
/// is armed as soon as the file exists, before the first byte is written,
/// and the file is closed before any error path removes it. `src_path`
/// names the source in a read error, as the temp file's PathError does.
fn write_upload_file<D: Dest>(
    dest: &Path,
    src: &mut dyn Read,
    src_path: Option<&Path>,
    create: impl FnOnce(&Path) -> io::Result<D>,
) -> Result<FileGuard, String> {
    let mut file = create(dest)
        .map_err(|e| format!("failed to create file: {}", path_error("open", dest, &e)))?;
    let guard = FileGuard(Some(dest.to_path_buf()));
    let copied = copy(src, &mut file);
    let closed = file.finalize();
    match copied {
        Ok(()) => {}
        Err(CopyError::Read(e)) => {
            let text = match src_path {
                Some(path) => path_error("read", path, &e),
                None => err_text(&e),
            };
            return Err(format!("failed to save file: {text}"));
        }
        // io.ErrShortWrite.
        Err(CopyError::Write(e)) if e.kind() == io::ErrorKind::WriteZero => {
            return Err("failed to save file: short write".into());
        }
        Err(CopyError::Write(e)) => {
            return Err(format!(
                "failed to save file: {}",
                path_error("write", dest, &e)
            ));
        }
    }
    if let Err(e) = closed {
        return Err(format!(
            "failed to finalize file: {}",
            path_error("close", dest, &e)
        ));
    }
    Ok(guard)
}

/// The handler's `fh.Open()` and then FeedbackUploadService.Upload or
/// ReportUploadService.Upload up to the row: the size cap, the sniffed type
/// against the image list (the claimed Content-Type is never read), the
/// random disk name and the write. `reject` is each service's own refusal
/// text.
///
/// The whole of it runs on the blocking pool and owns the part: the bytes
/// go from where the form left them straight to the file, and the guard
/// comes back with the result, so a caller that is no longer there still
/// ends with the file removed.
pub(super) async fn store_image(
    upload_dir: &str,
    part: SpooledFile,
    max_size: i64,
    reject: &'static str,
) -> Result<(StoredImage, FileGuard), StoreError> {
    let upload_dir = upload_dir.to_string();
    tokio::task::spawn_blocking(move || store(&upload_dir, &part, max_size, reject))
        .await
        .unwrap_or_else(|e| {
            Err(StoreError::Upload(GoError::chain(
                Sentinel::Internal,
                format!("failed to save file: {e}", e = err_text(&e)),
            )))
        })
}

fn store(
    upload_dir: &str,
    part: &SpooledFile,
    max_size: i64,
    reject: &str,
) -> Result<(StoredImage, FileGuard), StoreError> {
    let temp = part.temp_path();
    let mut src = part.open().map_err(|e| {
        StoreError::Open(match temp {
            Some(path) => path_error("open", path, &e),
            None => err_text(&e),
        })
    })?;
    let refuse = |text: String| StoreError::Upload(GoError::new(Sentinel::BadRequest, text));
    if part.size() > max_size {
        return Err(refuse(format!(
            "file too large (max {}MB)",
            max_size / (1024 * 1024)
        )));
    }
    // pkg.SniffContentType: io.ReadFull of the first 512 bytes, which are
    // then written before the rest.
    let mut head = Vec::with_capacity(sniff::SNIFF_LEN);
    (&mut src)
        .take(sniff::SNIFF_LEN as u64)
        .read_to_end(&mut head)
        .map_err(|_| refuse("unreadable upload".into()))?;
    let sniffed = sniff::normalize_mime(sniff::detect_content_type(&head));
    if !ALLOWED.contains(&sniffed.as_str()) {
        return Err(refuse(format!("{reject} (got: {sniffed})")));
    }
    let internal = |text: String| StoreError::Upload(GoError::chain(Sentinel::Internal, text));
    let mut raw = [0u8; 8];
    getrandom::fill(&mut raw).map_err(|e| {
        internal(format!(
            "failed to generate random filename: {e}",
            e = err_text(&e)
        ))
    })?;
    let prefix: String = raw.iter().map(|b| format!("{b:02x}")).collect();
    let filename = sniff::sanitize_filename(&part.filename);
    let disk = format!("{prefix}_{filename}");
    let Some(dest) = crate::uploads::safe_join(upload_dir, &disk) else {
        return Err(refuse("invalid upload destination".into()));
    };
    let mut replay = io::Cursor::new(head).chain(src);
    let guard = write_upload_file(&dest, &mut replay, temp, |path| std::fs::File::create(path))
        .map_err(internal)?;
    let image = StoredImage {
        filename,
        file_url: format!("/api/uploads/{disk}"),
        file_size: part.size(),
        mime_type: sniffed,
    };
    Ok((image, guard))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n0123";

    fn part(name: &str, data: &[u8]) -> SpooledFile {
        SpooledFile::in_memory(name, data.to_vec())
    }

    fn temp_dir(tag: &str) -> (PathBuf, String) {
        let dir = std::env::temp_dir().join(format!("hichat-forms-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let base = dir.to_string_lossy().into_owned();
        (dir, base)
    }

    fn disk_name(image: &StoredImage) -> String {
        image
            .file_url
            .strip_prefix("/api/uploads/")
            .unwrap()
            .to_string()
    }

    async fn refused(base: &str, part: SpooledFile, max: i64, reject: &'static str) -> String {
        match store_image(base, part, max, reject).await.unwrap_err() {
            StoreError::Upload(e) => e.message(),
            StoreError::Open(text) => panic!("open: {text}"),
        }
    }

    #[tokio::test]
    async fn stores_only_sniffed_images() {
        let (dir, base) = temp_dir("store");
        let (s, guard) = store_image(&base, part("..\\x/ka\u{202e}t.png", PNG), 1 << 20, "no")
            .await
            .unwrap();
        assert_eq!(
            (s.filename.as_str(), s.mime_type.as_str(), s.file_size),
            ("kat.png", "image/png", PNG.len() as i64)
        );
        let disk = disk_name(&s);
        assert_eq!(disk.len(), 16 + 1 + "kat.png".len());
        assert!(disk[..16].bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(std::fs::read(dir.join(&disk)).unwrap(), PNG);
        guard.record(async { Ok(()) }).await.unwrap();
        assert!(dir.join(&disk).exists());

        // Dropped without its row: the file goes.
        let (s, guard) = store_image(&base, part("a.gif", b"GIF89a..."), 1 << 20, "no")
            .await
            .unwrap();
        let disk2 = disk_name(&s);
        assert_eq!(s.mime_type, "image/gif");
        assert!(dir.join(&disk2).exists());
        drop(guard);
        assert!(!dir.join(&disk2).exists());

        assert_eq!(
            refused(&base, part("a.png", PNG), 4, "no").await,
            "bad request: file too large (max 0MB)"
        );
        assert!(
            store_image(&base, part("a.png", PNG), 3 << 20, "no")
                .await
                .is_ok()
        );
        assert_eq!(
            refused(&base, part("a.png", b"hello"), 1 << 20, "only images").await,
            "bad request: only images (got: text/plain)"
        );
        assert_eq!(
            refused(&base, part("a.png", b""), 1 << 20, "only images").await,
            "bad request: only images (got: text/plain)"
        );
        // SVG and HTML never pass, whatever the name or the claimed type.
        assert_eq!(
            refused(&base, part("a.png", b"<svg></svg>"), 1 << 20, "x").await,
            "bad request: x (got: text/plain)"
        );
        assert_eq!(
            refused(&base, part("a.png", b"<html>"), 1 << 20, "x").await,
            "bad request: x (got: text/html)"
        );
        // The size cap is checked before the type.
        assert_eq!(
            refused(&base, part("a.txt", b"hello"), 2, "x").await,
            "bad request: file too large (max 0MB)"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A part that ReadForm wrote to its temp file is stored from there,
    /// and one whose temp file is gone is the handler's "open" failure.
    #[tokio::test]
    async fn stores_a_part_from_the_forms_temp_file() {
        let (dir, base) = temp_dir("spooled");
        let temp = dir.join("tmp");
        std::fs::create_dir_all(&temp).unwrap();
        let big: Vec<u8> = PNG
            .iter()
            .copied()
            .chain((0..70_000u32).map(|i| (i * 31 % 251) as u8))
            .collect();
        let mut body = Vec::new();
        for (name, data) in [
            ("small.png", PNG),
            ("big.png", &big[..]),
            ("lost.png", &big),
        ] {
            body.extend_from_slice(
                format!(
                    "--B\r\nContent-Disposition: form-data; name=files; filename={name}\r\n\r\n"
                )
                .as_bytes(),
            );
            body.extend_from_slice(data);
            body.extend_from_slice(b"\r\n");
        }
        body.extend_from_slice(b"--B--\r\n");
        // 100 bytes of files may stay in memory: the two large ones do not.
        let mut form = crate::uploads::multipart::spooled_form(&temp, "B", &body, 100)
            .await
            .unwrap();
        let mut files = form.files.remove("files").unwrap();
        drop(form);
        let spool = files[1].temp_path().unwrap().to_path_buf();
        assert_eq!(files[0].temp_path(), None);
        assert_eq!(files[2].temp_path(), Some(spool.as_path()));
        let lost = files.pop().unwrap();
        for (part, data) in files.into_iter().zip([PNG, &big[..]]) {
            let (s, guard) = store_image(&base, part, 1 << 20, "x").await.unwrap();
            assert_eq!(s.file_size, data.len() as i64);
            assert_eq!(s.mime_type, "image/png");
            assert_eq!(std::fs::read(dir.join(disk_name(&s))).unwrap(), data);
            drop(guard);
        }
        // The temp file is still there for the last part; without it the
        // part cannot be opened.
        assert!(spool.exists());
        std::fs::remove_file(&spool).unwrap();
        match store_image(&base, lost, 1 << 20, "x").await.unwrap_err() {
            StoreError::Open(text) => {
                let want = format!("open {}: ", spool.display());
                assert!(
                    text.starts_with(&want) && !text.contains("os error"),
                    "{text}"
                );
            }
            StoreError::Upload(e) => panic!("upload: {}", e.message()),
        }
        // Nothing was written for it.
        let left: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(left, ["tmp"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The row decides the file's fate the moment the insert returns.
    #[tokio::test]
    async fn the_row_keeps_or_removes_the_file() {
        let (dir, base) = temp_dir("record");
        let stored = || async {
            let (s, guard) = store_image(&base, part("a.png", PNG), 1 << 20, "x")
                .await
                .unwrap();
            (dir.join(disk_name(&s)), guard)
        };
        // Inserted: the file stays, even when everything after the insert
        // (the created_at read-back, the response) never happens.
        let (path, guard) = stored().await;
        let after = async {
            guard.record(async { Ok(()) }).await.unwrap();
            assert!(path.exists());
            std::future::pending::<()>().await;
        };
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(20), after)
                .await
                .is_err()
        );
        assert!(path.exists());
        // The insert failed: the file is removed.
        let (path, guard) = stored().await;
        let failed: Result<(), GoError> = guard
            .record(async { Err(GoError::chain(Sentinel::Internal, "no row")) })
            .await;
        assert_eq!(failed.unwrap_err().message(), "no row");
        assert!(!path.exists());
        // The insert never finished: the same.
        let (path, guard) = stored().await;
        let insert = guard.record(std::future::pending::<Result<(), GoError>>());
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(20), insert)
                .await
                .is_err()
        );
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn names_and_create_failures() {
        let (dir, base) = temp_dir("names");
        let (s, guard) = store_image(&base, part("..", PNG), 1 << 20, "x")
            .await
            .unwrap();
        assert_eq!(s.filename, "unnamed");
        drop(guard);
        // A missing upload dir is os.Create's error, with Go's text shape.
        let missing = dir.join("nope").to_string_lossy().into_owned();
        let e = match store_image(&missing, part("a.png", PNG), 1 << 20, "x")
            .await
            .unwrap_err()
        {
            StoreError::Upload(e) => e,
            StoreError::Open(text) => panic!("open: {text}"),
        };
        let text = e.message();
        assert!(
            text.starts_with("failed to create file: open ") && !text.contains("os error"),
            "{text}"
        );
        assert_eq!(e.sentinel, Sentinel::Internal);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A destination that fails where the test says.
    struct Failing {
        file: std::fs::File,
        write: Option<io::ErrorKind>,
        close: bool,
    }

    impl Write for Failing {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            match self.write {
                Some(io::ErrorKind::WriteZero) => Ok(0),
                Some(kind) => Err(kind.into()),
                None => self.file.write(buf),
            }
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Dest for Failing {
        fn finalize(self) -> io::Result<()> {
            if self.close {
                return Err(io::ErrorKind::StorageFull.into());
            }
            Ok(())
        }
    }

    struct BrokenSource;

    impl Read for BrokenSource {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::ErrorKind::UnexpectedEof.into())
        }
    }

    /// writeUploadFile's three failures: each has Go's text, and the copy
    /// and close ones remove the file that was created.
    #[test]
    fn write_failures_have_gos_texts_and_remove_the_file() {
        let (dir, _) = temp_dir("write");
        let dest = dir.join("out.png");
        let shown = dest.display().to_string();
        let run = |src: &mut dyn Read, write: Option<io::ErrorKind>, close: bool| {
            write_upload_file(&dest, src, Some(Path::new("TMP")), |path| {
                Ok(Failing {
                    file: std::fs::File::create(path)?,
                    write,
                    close,
                })
            })
        };
        // The data was written and the close failed: Go's "failed to
        // finalize file", and no file left behind.
        let text = run(&mut &PNG[..], None, true).unwrap_err();
        let want = format!("failed to finalize file: close {shown}: ");
        assert!(text.starts_with(&want), "{text}");
        assert!(!dest.exists());
        // A write failed.
        let text = run(&mut &PNG[..], Some(io::ErrorKind::PermissionDenied), false).unwrap_err();
        let want = format!("failed to save file: write {shown}: ");
        assert!(text.starts_with(&want), "{text}");
        assert!(!dest.exists());
        // The copy error wins over the close error, as in Go.
        let text = run(&mut &PNG[..], Some(io::ErrorKind::PermissionDenied), true).unwrap_err();
        assert!(text.starts_with("failed to save file: write "), "{text}");
        let text = run(&mut &PNG[..], Some(io::ErrorKind::WriteZero), false).unwrap_err();
        assert_eq!(text, "failed to save file: short write");
        // The source (the form's temp file) failed.
        let text = run(&mut BrokenSource, None, false).unwrap_err();
        assert!(
            text.starts_with("failed to save file: read TMP: "),
            "{text}"
        );
        assert!(!dest.exists());
        // Nothing failed: the guard holds the file until its row exists.
        let guard = run(&mut &PNG[..], None, false).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), PNG);
        drop(guard);
        assert!(!dest.exists());
        // os.Create failed: nothing to remove, Go's "open" text.
        let text = write_upload_file(&dir.join("no/dir.png"), &mut &PNG[..], None, |path| {
            std::fs::File::create(path)
        })
        .unwrap_err();
        assert!(text.starts_with("failed to create file: open "), "{text}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The real file's finalize is the close and nothing else: a handle
    /// that cannot write closes fine, where a flush to the device would
    /// fail on Windows (FlushFileBuffers needs write access), and the file
    /// can go at once (a handle still open would keep it on Windows).
    #[test]
    fn finalize_is_the_close() {
        let (dir, _) = temp_dir("close");
        let path = dir.join("x.png");
        std::fs::write(&path, PNG).unwrap();
        let read_only = std::fs::File::open(&path).unwrap();
        read_only.finalize().unwrap();
        let written = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        written.finalize().unwrap();
        std::fs::remove_file(&path).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The same on Unix, where fdatasync on a read-only file succeeds: the
    /// write end of a pipe closes fine, and fdatasync on it fails with
    /// EINVAL, so a finalize that flushed would fail here.
    #[cfg(unix)]
    #[test]
    fn finalize_is_the_close_on_a_pipe() {
        let (reader, writer) = std::io::pipe().unwrap();
        let file = std::fs::File::from(std::os::fd::OwnedFd::from(writer));
        file.finalize().unwrap();
        drop(reader);
    }

    /// A stored file is whole after its close.
    #[test]
    fn a_stored_file_is_whole_after_its_close() {
        let (dir, _) = temp_dir("flush");
        let dest = dir.join("out.png");
        let guard = write_upload_file(&dest, &mut &PNG[..], None, |path| {
            std::fs::File::create(path)
        })
        .unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), PNG);
        drop(guard);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn path_error_text() {
        let e = io::Error::from_raw_os_error(2);
        let text = path_error("open", Path::new("x"), &e);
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
