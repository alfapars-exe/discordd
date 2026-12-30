//! The attachment archive worker (repository/sqlite_data_export_archive.go
//! on PostgreSQL): one background worker claims a pending export under a
//! two-minute lease (renewed every 40 s), reserves bytes in the global
//! budget, copies the snapshot's upload files into a stored ZIP with a
//! manifest, and publishes it, or marks the export failed with a reason
//! code. Expired leases are recovered and stale archive files removed by
//! the purge, which also restarts pending work.
//!
//! The ZIP is written as Go's archive/zip writes it: stored entries with
//! data descriptors and an extended-timestamp extra field, and the zip64
//! records where an entry, an offset or the entry count passes what the
//! 32-bit and 16-bit fields hold.
//!
//! The worker stops at shutdown as StopArchiveWorker stops it: no new
//! worker starts, the running one is cancelled, and the job in hand is
//! marked failed (`worker_interrupted` before the build, `archive_failed`
//! from the build on) with its reservation released. Failed jobs are not
//! retried; a job the process dies with is recovered by its lease.
//!
//! Every database step runs on a `pgcancel::Session`. A step that its
//! context or its five-second bound ends is not left running on the
//! server: its statement is cancelled and its connection closed, as pgx
//! does when a context ends.
use crate::logx::err_text;

use super::pgcancel::{Session, ended, settle};
use crate::gojson::{Value, field_index, parse_document};
use crate::goresp::json_string;
use crate::gotime::{now_nanos, rfc3339_nanos};
use crate::shutdown::Cancel;
use sha2::{Digest, Sha256};
use sqlx::{Connection, PgConnection, PgPool, Row};
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::watch;

const MAX_ATTACHMENTS: usize = 10_000;
const LEASE: Duration = Duration::from_secs(120);
const WORK_LIMIT: Duration = Duration::from_secs(15 * 60);
const NOTE: &str = "Encrypted attachments are preserved as opaque bytes. Their message ciphertext and local device keys are required to decrypt them.";
const LIVE_USER: &str = "EXISTS(SELECT 1 FROM users u WHERE u.id=data_exports.user_id AND u.is_bot=0 AND u.deleted_at IS NULL AND u.is_platform_banned=0 AND NOT EXISTS(SELECT 1 FROM account_lifecycle l WHERE l.user_id=u.id AND l.disabled_at IS NOT NULL))";

/// The process-wide archive state (Go keeps it on the repository).
pub struct Archive {
    pool: PgPool,
    upload_dir: String,
    archive_dir: String,
    max_bytes: i64,
    max_total: i64,
    worker: Mutex<WorkerState>,
}

/// workerRunning, workerStopping, workerCancel and workerDone.
#[derive(Default)]
struct WorkerState {
    running: bool,
    stopping: bool,
    cancel: Option<Arc<watch::Sender<bool>>>,
    done: Option<watch::Receiver<bool>>,
}

static ARCHIVE: std::sync::OnceLock<Arc<Archive>> = std::sync::OnceLock::new();

/// The worker for this process, made once.
pub fn install(pool: PgPool, upload_dir: &str, archive_dir: &str) -> Arc<Archive> {
    ARCHIVE
        .get_or_init(|| {
            Arc::new(Archive {
                pool,
                upload_dir: upload_dir.to_string(),
                archive_dir: archive_dir.to_string(),
                max_bytes: crate::media::limits::get().export_max_archive_bytes,
                max_total: crate::media::limits::get().export_max_total_archive_bytes,
                worker: Mutex::new(WorkerState::default()),
            })
        })
        .clone()
}

pub fn installed() -> Option<Arc<Archive>> {
    ARCHIVE.get().cloned()
}

type R<T> = Result<T, String>;

fn db(e: sqlx::Error) -> String {
    err_text(&e)
}

fn ts(nanos: i128) -> String {
    rfc3339_nanos(nanos)
}

fn lease_until() -> String {
    ts(now_nanos() + LEASE.as_nanos() as i128)
}

/// exportIDPattern.
fn valid_id(s: &str) -> bool {
    s.len() == 48 && s.bytes().all(|b| matches!(b, b'a'..=b'f' | b'0'..=b'9'))
}

// ------------------------------------------------------------ storage

/// EnsureDataExportStorage.
pub fn ensure_storage(upload_dir: &str, archive_dir: &str) -> R<()> {
    if upload_dir.trim().is_empty() || archive_dir.trim().is_empty() {
        return Err("upload and export directories are required".into());
    }
    // The *PathError text of os.MkdirAll, with its modes.
    crate::ops::backup::mkdir_all(Path::new(archive_dir), 0o700)
        .map_err(|e| format!("create export directory: {e}", e = err_text(&e)))?;
    let info = std::fs::symlink_metadata(archive_dir)
        .map_err(|e| format!("stat export directory: {e}", e = err_text(&e)))?;
    if !info.is_dir() || info.file_type().is_symlink() {
        return Err("export directory must be a real directory".into());
    }
    // One that was there before is closed to others too.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(archive_dir, std::fs::Permissions::from_mode(0o700)).map_err(
            |e| {
                format!(
                    "restrict export directory permissions: chmod {archive_dir}: {}",
                    crate::ops::backup::os_text(&e)
                )
            },
        )?;
    }
    let abs = |p: &str| -> PathBuf {
        let p = std::path::absolute(p).unwrap_or_else(|_| PathBuf::from(p));
        std::fs::canonicalize(&p).unwrap_or(p)
    };
    let (u, a) = (abs(upload_dir), abs(archive_dir));
    if u == a || u.starts_with(&a) || a.starts_with(&u) {
        return Err("export directory must be separate from upload directory".into());
    }
    Ok(())
}

/// openOwnedUpload: a regular file named by a canonical local upload URL.
fn open_owned_upload(upload_dir: &str, url: &str) -> R<(std::fs::File, u64)> {
    let name = url
        .strip_prefix("/api/uploads/")
        .ok_or("attachment reference is not a local upload")?;
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains(['/', '\\', '%'])
        || name.contains('\0')
    {
        return Err("noncanonical upload reference".into());
    }
    let full =
        crate::uploads::safe_join(upload_dir, name).ok_or("upload path is outside storage root")?;
    let before = std::fs::symlink_metadata(&full).map_err(|_| "upload is not a regular file")?;
    if !before.file_type().is_file() {
        return Err("upload is not a regular file".into());
    }
    let file = std::fs::File::open(&full).map_err(|_| "upload is unavailable")?;
    let after = file.metadata().map_err(|_| "upload changed during open")?;
    if !after.is_file() || after.len() != before.len() {
        return Err("upload changed during open".into());
    }
    Ok((file, after.len()))
}

// ------------------------------------------------------------ snapshot

/// exportAttachment, as json.Unmarshal reads the stored snapshot.
#[derive(Debug, Clone, Default)]
struct Attachment {
    id: String,
    section: String,
    message_id: String,
    conversation_id: String,
    filename: String,
    file_url: String,
    file_size: Option<i64>,
    mime_type: Option<String>,
    encryption_version: i64,
    file_key_index: Option<i64>,
}

const FIELDS: &[&str] = &[
    "id",
    "section",
    "message_id",
    "conversation_id",
    "filename",
    "file_url",
    "file_size",
    "mime_type",
    "created_at",
    "encryption_version",
    "file_key_index",
];

/// json.Unmarshal into []exportAttachment: None for any error.
fn parse_snapshot(raw: &str) -> Option<Vec<Attachment>> {
    let items = match parse_document(raw.as_bytes())? {
        Value::Null => return Some(Vec::new()),
        Value::Array(items) => items,
        _ => return None,
    };
    let int = |v: &Value| match v {
        Value::Num(n) => n.parse::<i64>().ok(),
        _ => None,
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let members = match item {
            Value::Null => {
                out.push(Attachment::default());
                continue;
            }
            Value::Object(m) => m,
            _ => return None,
        };
        let mut a = Attachment::default();
        for (key, value) in members {
            let Some(i) = field_index(FIELDS, &key) else {
                continue;
            };
            let s = |a: &mut String| match &value {
                Value::Str(s) => {
                    *a = s.clone();
                    true
                }
                Value::Null => true,
                _ => false,
            };
            let ok = match i {
                0 => s(&mut a.id),
                1 => s(&mut a.section),
                2 => s(&mut a.message_id),
                3 => s(&mut a.conversation_id),
                4 => s(&mut a.filename),
                5 => s(&mut a.file_url),
                6 | 10 => {
                    let slot = if i == 6 {
                        &mut a.file_size
                    } else {
                        &mut a.file_key_index
                    };
                    match &value {
                        Value::Null => {
                            *slot = None;
                            true
                        }
                        v => int(v).map(|n| *slot = Some(n)).is_some(),
                    }
                }
                7 => match &value {
                    Value::Null => {
                        a.mime_type = None;
                        true
                    }
                    Value::Str(s) => {
                        a.mime_type = Some(s.clone());
                        true
                    }
                    _ => false,
                },
                8 => true,
                _ => match &value {
                    Value::Null => true,
                    v => int(v).map(|n| a.encryption_version = n).is_some(),
                },
            };
            if !ok {
                return None;
            }
        }
        out.push(a);
    }
    Some(out)
}

// ------------------------------------------------------------ manifest

struct Entry<'a> {
    a: &'a Attachment,
    path: String,
    size: i64,
    sha256: String,
}

/// json.MarshalIndent(exportManifest, "", "  ").
fn manifest(exported_at: i128, files: &[Entry]) -> String {
    let mut s = String::from("{\n");
    s.push_str("  \"format\": \"hichat-attachment-archive-v1\",\n");
    s.push_str(&format!(
        "  \"exported_at\": {},\n",
        json_string(&ts(exported_at))
    ));
    if files.is_empty() {
        s.push_str("  \"files\": [],\n");
    } else {
        s.push_str("  \"files\": [\n");
        for (i, f) in files.iter().enumerate() {
            let a = f.a;
            s.push_str("    {\n");
            let mut fields = vec![
                ("id", json_string(&a.id)),
                ("section", json_string(&a.section)),
                ("message_id", json_string(&a.message_id)),
                ("conversation_id", json_string(&a.conversation_id)),
                ("path", json_string(&f.path)),
                ("filename", json_string(&a.filename)),
                ("file_size", f.size.to_string()),
                (
                    "mime_type",
                    a.mime_type
                        .as_deref()
                        .map_or("null".to_string(), json_string),
                ),
                ("encryption_version", a.encryption_version.to_string()),
            ];
            if let Some(k) = a.file_key_index {
                fields.push(("file_key_index", k.to_string()));
            }
            fields.push(("sha256", json_string(&f.sha256)));
            let n = fields.len();
            for (j, (k, v)) in fields.into_iter().enumerate() {
                s.push_str(&format!(
                    "      \"{k}\": {v}{}\n",
                    if j + 1 < n { "," } else { "" }
                ));
            }
            s.push_str(if i + 1 < files.len() {
                "    },\n"
            } else {
                "    }\n"
            });
        }
        s.push_str("  ],\n");
    }
    s.push_str(&format!(
        "  \"encrypted_files_note\": {}\n}}",
        json_string(NOTE)
    ));
    s
}

// ------------------------------------------------------------ zip

/// The worker's context: cancelled by StopArchiveWorker (`parent`, the
/// worker's own flag), by a lost lease (`own`, one job's flag) or by the
/// fifteen-minute work limit.
#[derive(Clone)]
struct Work {
    own: Arc<watch::Sender<bool>>,
    parent: Option<watch::Receiver<bool>>,
    deadline: Instant,
}

impl Work {
    fn new(deadline: Instant) -> Work {
        Work {
            own: Arc::new(watch::channel(false).0),
            parent: None,
            deadline,
        }
    }

    /// context.WithCancel(parent).
    fn child(&self) -> Work {
        Work {
            own: Arc::new(watch::channel(false).0),
            parent: Some(self.own.subscribe()),
            deadline: self.deadline,
        }
    }

    fn cancel(&self) {
        self.own.send_replace(true);
    }

    /// ctx.Err() != nil.
    fn done(&self) -> bool {
        *self.own.borrow()
            || self.parent.as_ref().is_some_and(|p| *p.borrow())
            || Instant::now() >= self.deadline
    }

    /// <-ctx.Done().
    async fn cancelled(&self) {
        let mut own = self.own.subscribe();
        let parent = async {
            match self.parent.clone() {
                Some(mut p) => {
                    let _ = p.wait_for(|c| *c).await;
                }
                None => std::future::pending::<()>().await,
            }
        };
        tokio::select! {
            _ = own.wait_for(|c| *c) => {}
            _ = parent => {}
            _ = tokio::time::sleep_until(self.deadline.into()) => {}
        }
    }

    /// A step bound to the context: None when the context ends first, the
    /// step abandoned where it was. A database step is then settled with
    /// its session (`pgcancel::settle`), which cancels what it left running.
    async fn run<T>(&self, step: impl Future<Output = T>) -> Option<T> {
        tokio::select! {
            biased;
            _ = self.cancelled() => None,
            v = step => Some(v),
        }
    }
}

const U32_MAX: u64 = 0xffff_ffff;
const U16_MAX: u64 = 0xffff;

struct ZipEntry {
    name: String,
    time: u16,
    date: u16,
    extra: [u8; 9],
    crc: u32,
    size: u64,
    offset: u64,
}

/// archive/zip's Writer for stored entries. In the worker it writes to a
/// byte-capped file (archiveLimitWriter).
struct Zip<W: Write> {
    out: std::io::BufWriter<W>,
    count: u64,
    dir: Vec<ZipEntry>,
}

struct LimitWriter {
    file: std::fs::File,
    limit: i64,
    written: i64,
}

impl Write for LimitWriter {
    fn write(&mut self, p: &[u8]) -> std::io::Result<usize> {
        if p.len() as i64 > self.limit - self.written {
            return Err(std::io::Error::other("attachment archive quota exceeded"));
        }
        let n = self.file.write(p)?;
        self.written += n as i64;
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}

fn dos_time(nanos: i128) -> (u16, u16, u32) {
    let secs = nanos.div_euclid(1_000_000_000) as i64;
    let (y, m, d) = crate::gotime::civil(secs.div_euclid(86_400));
    let sod = secs.rem_euclid(86_400);
    let date = (d as i64 + ((m as i64) << 5) + ((y - 1980) << 9)) as u16;
    let time = ((sod % 60) / 2 + ((sod / 60 % 60) << 5) + ((sod / 3600) << 11)) as u16;
    (time, date, secs as u32)
}

impl<W: Write> Zip<W> {
    /// zip.NewWriter: a 4096-byte buffer over the target.
    fn new(target: W) -> Zip<W> {
        Zip {
            out: std::io::BufWriter::with_capacity(4096, target),
            count: 0,
            dir: Vec::new(),
        }
    }

    fn put(&mut self, b: &[u8]) -> std::io::Result<()> {
        self.out.write_all(b)?;
        self.count += b.len() as u64;
        Ok(())
    }

    /// CreateHeader for a stored entry: the local header with a data
    /// descriptor to follow. Its sizes are zero and it never carries a
    /// zip64 field, whatever the entry turns out to hold (writeHeader).
    fn header(&mut self, name: &str, modified: i128) -> std::io::Result<()> {
        let (time, date, unix) = dos_time(modified);
        let mut extra = [0u8; 9];
        extra[..2].copy_from_slice(&0x5455u16.to_le_bytes());
        extra[2..4].copy_from_slice(&5u16.to_le_bytes());
        extra[4] = 1;
        extra[5..].copy_from_slice(&unix.to_le_bytes());
        let offset = self.count;
        let mut h = Vec::with_capacity(30 + name.len() + 9);
        h.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        h.extend_from_slice(&20u16.to_le_bytes());
        h.extend_from_slice(&0x8u16.to_le_bytes());
        h.extend_from_slice(&0u16.to_le_bytes());
        h.extend_from_slice(&time.to_le_bytes());
        h.extend_from_slice(&date.to_le_bytes());
        h.extend_from_slice(&[0u8; 12]);
        h.extend_from_slice(&(name.len() as u16).to_le_bytes());
        h.extend_from_slice(&9u16.to_le_bytes());
        h.extend_from_slice(name.as_bytes());
        h.extend_from_slice(&extra);
        self.put(&h)?;
        self.dir.push(ZipEntry {
            name: name.to_string(),
            time,
            date,
            extra,
            crc: 0,
            size: 0,
            offset,
        });
        Ok(())
    }

    /// fileWriter.close: the data descriptor, with 64-bit sizes once the
    /// entry is over 4 GiB - 1.
    fn finish_entry(&mut self, crc: u32, size: u64) -> std::io::Result<()> {
        let e = self.dir.last_mut().expect("entry");
        e.crc = crc;
        e.size = size;
        let mut d = Vec::with_capacity(24);
        d.extend_from_slice(&0x0807_4b50u32.to_le_bytes());
        d.extend_from_slice(&crc.to_le_bytes());
        if size > U32_MAX {
            d.extend_from_slice(&size.to_le_bytes());
            d.extend_from_slice(&size.to_le_bytes());
        } else {
            d.extend_from_slice(&(size as u32).to_le_bytes());
            d.extend_from_slice(&(size as u32).to_le_bytes());
        }
        self.put(&d)
    }

    /// Writer.Close: the central directory and its end records.
    fn close(mut self) -> std::io::Result<W> {
        let start = self.count;
        let dir = std::mem::take(&mut self.dir);
        let mut used_zip64 = false;
        for e in &dir {
            // A size or an offset that reaches 4 GiB - 1 moves into a
            // zip64 extra field, which holds those values and no others:
            // the size, the compressed size (the same, for a stored
            // entry), then the offset.
            let mut extra = e.extra.to_vec();
            let mut reader_version = 20u16;
            if e.size >= U32_MAX || e.offset >= U32_MAX {
                used_zip64 = true;
                reader_version = 45;
                let mut fields = Vec::with_capacity(24);
                if e.size >= U32_MAX {
                    fields.extend_from_slice(&e.size.to_le_bytes());
                    fields.extend_from_slice(&e.size.to_le_bytes());
                }
                if e.offset >= U32_MAX {
                    fields.extend_from_slice(&e.offset.to_le_bytes());
                }
                extra.extend_from_slice(&1u16.to_le_bytes());
                extra.extend_from_slice(&(fields.len() as u16).to_le_bytes());
                extra.extend_from_slice(&fields);
            }
            let size32 = e.size.min(U32_MAX) as u32;
            let mut h = Vec::with_capacity(46 + e.name.len() + extra.len());
            h.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
            h.extend_from_slice(&20u16.to_le_bytes());
            h.extend_from_slice(&reader_version.to_le_bytes());
            h.extend_from_slice(&0x8u16.to_le_bytes());
            h.extend_from_slice(&0u16.to_le_bytes());
            h.extend_from_slice(&e.time.to_le_bytes());
            h.extend_from_slice(&e.date.to_le_bytes());
            h.extend_from_slice(&e.crc.to_le_bytes());
            h.extend_from_slice(&size32.to_le_bytes());
            h.extend_from_slice(&size32.to_le_bytes());
            h.extend_from_slice(&(e.name.len() as u16).to_le_bytes());
            h.extend_from_slice(&(extra.len() as u16).to_le_bytes());
            h.extend_from_slice(&0u16.to_le_bytes());
            h.extend_from_slice(&[0u8; 4]);
            h.extend_from_slice(&0u32.to_le_bytes());
            h.extend_from_slice(&(e.offset.min(U32_MAX) as u32).to_le_bytes());
            h.extend_from_slice(e.name.as_bytes());
            h.extend_from_slice(&extra);
            self.put(&h)?;
        }
        let end = self.count;
        let records = dir.len() as u64;
        let size = end - start;
        if used_zip64 || records >= U16_MAX || size >= U32_MAX || start >= U32_MAX {
            // The zip64 end of central directory record and its locator.
            let mut z = Vec::with_capacity(76);
            z.extend_from_slice(&0x0606_4b50u32.to_le_bytes());
            z.extend_from_slice(&44u64.to_le_bytes());
            z.extend_from_slice(&45u16.to_le_bytes());
            z.extend_from_slice(&45u16.to_le_bytes());
            z.extend_from_slice(&0u32.to_le_bytes());
            z.extend_from_slice(&0u32.to_le_bytes());
            z.extend_from_slice(&records.to_le_bytes());
            z.extend_from_slice(&records.to_le_bytes());
            z.extend_from_slice(&size.to_le_bytes());
            z.extend_from_slice(&start.to_le_bytes());
            z.extend_from_slice(&0x0706_4b50u32.to_le_bytes());
            z.extend_from_slice(&0u32.to_le_bytes());
            z.extend_from_slice(&end.to_le_bytes());
            z.extend_from_slice(&1u32.to_le_bytes());
            self.put(&z)?;
        }
        let records16 = records.min(U16_MAX) as u16;
        let mut tail = Vec::with_capacity(22);
        tail.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        tail.extend_from_slice(&[0u8; 4]);
        tail.extend_from_slice(&records16.to_le_bytes());
        tail.extend_from_slice(&records16.to_le_bytes());
        tail.extend_from_slice(&(size.min(U32_MAX) as u32).to_le_bytes());
        tail.extend_from_slice(&(start.min(U32_MAX) as u32).to_le_bytes());
        tail.extend_from_slice(&0u16.to_le_bytes());
        self.put(&tail)?;
        self.out.into_inner().map_err(|e| e.into_error())
    }
}

// ------------------------------------------------------------ the worker

struct Job {
    id: String,
    user_id: String,
    payload: String,
    worker: String,
    /// The stored expiry in PostgreSQL's text form, bound back unchanged.
    expires_at: String,
}

enum ReserveError {
    Quota,
    Other,
}

impl Archive {
    fn configured(&self) -> bool {
        !self.upload_dir.is_empty() && !self.archive_dir.is_empty()
    }

    /// StartPendingArchives. The lease recovery has five seconds of the
    /// caller's context, whose own `deadline` may come first.
    pub async fn start_pending(self: &Arc<Self>, deadline: Option<tokio::time::Instant>) -> R<()> {
        if !self.configured() {
            return Ok(());
        }
        ensure_storage(&self.upload_dir, &self.archive_dir)?;
        let five = tokio::time::Instant::now() + Duration::from_secs(5);
        let bound = deadline.map_or(five, |d| d.min(five));
        self.bounded(Some(bound), async |sess| {
            self.recover_expired_leases(sess).await
        })
        .await?;
        self.kick();
        Ok(())
    }

    /// A step on a session of its own under a context that ends at
    /// `deadline` (never, without one). When that comes first, the statement
    /// in flight is cancelled on the server and the error is Go's: the
    /// driver's text, or, when the step had no connection yet, that of the
    /// transaction every step here begins with (database/tx.go:55-58).
    async fn bounded(
        &self,
        deadline: Option<tokio::time::Instant>,
        step: impl AsyncFnOnce(&mut Session) -> R<()>,
    ) -> R<()> {
        let mut sess = Session::new(&self.pool);
        let mut background = Cancel::never();
        let out = tokio::select! {
            biased;
            ended = ended(&mut background, deadline) => Err(ended),
            done = step(&mut sess) => Ok(done),
        };
        match out {
            // It ran to its end, an error included: the connection is fine.
            Ok(done) => {
                sess.finish();
                done
            }
            Err(ended) => {
                let in_flight = sess.holds();
                sess.abort();
                let text = ended.text(in_flight);
                Err(if in_flight || !self.configured() {
                    text
                } else {
                    format!("failed to begin transaction: {text}")
                })
            }
        }
    }

    /// kickArchiveWorker: at most one worker; a pending job committed while
    /// the last one was finishing starts another. Nothing starts once the
    /// worker has been stopped.
    pub fn kick(self: &Arc<Self>) {
        if !self.configured() {
            return;
        }
        let work = Work::new(Instant::now() + WORK_LIMIT);
        let (done_tx, done_rx) = watch::channel(false);
        {
            let mut state = self.worker.lock().expect("archive worker lock");
            if state.running || state.stopping {
                return;
            }
            state.running = true;
            state.cancel = Some(work.own.clone());
            state.done = Some(done_rx);
        }
        let me = self.clone();
        tokio::spawn(async move {
            me.worker_loop(&work).await;
            {
                let mut state = me.worker.lock().expect("archive worker lock");
                state.running = false;
                state.cancel = None;
                state.done = None;
            }
            let mut sess = Session::new(&me.pool);
            let pending = tokio::time::timeout(Duration::from_secs(5), me.has_pending(&mut sess))
                .await
                .ok();
            if matches!(settle(pending, sess), Some(Ok(true))) {
                me.kick();
            }
            // close(done): what StopArchiveWorker waits for.
            done_tx.send_replace(true);
        });
    }

    /// StopArchiveWorker: no worker starts from now on; the running one is
    /// cancelled and waited for, up to `wait`. The error is the context's.
    pub async fn stop(&self, wait: Duration) -> Result<(), &'static str> {
        let (cancel, done) = {
            let mut state = self.worker.lock().expect("archive worker lock");
            state.stopping = true;
            (state.cancel.clone(), state.done.clone())
        };
        let (Some(cancel), Some(mut done)) = (cancel, done) else {
            return Ok(());
        };
        cancel.send_replace(true);
        // A closed channel is a worker that is gone, which is done too.
        match tokio::time::timeout(wait, done.wait_for(|d| *d)).await {
            Ok(_) => Ok(()),
            Err(_) => Err("context deadline exceeded"),
        }
    }

    async fn has_pending(&self, sess: &mut Session) -> R<bool> {
        let sql = format!(
            "SELECT 1 FROM data_exports WHERE status='ready' AND attachment_status='pending' AND expires_at>CURRENT_TIMESTAMP \
             AND NOT EXISTS(SELECT 1 FROM data_export_archive_reservations r WHERE r.user_id=data_exports.user_id AND r.state='building') AND {LIVE_USER} LIMIT 1"
        );
        let row: Option<i32> = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .fetch_optional(sess.conn().await.map_err(db)?)
            .await
            .map_err(db)?;
        Ok(row.is_some())
    }

    async fn has_building(&self, sess: &mut Session) -> R<bool> {
        let row: Option<i32> = sqlx::query_scalar(
            "SELECT 1 FROM data_export_archive_reservations WHERE state='building' LIMIT 1",
        )
        .fetch_optional(sess.conn().await.map_err(db)?)
        .await
        .map_err(db)?;
        Ok(row.is_some())
    }

    /// archiveWorkerLoop. Every step is bound to the worker's context, as
    /// Go's queries are: a cancelled context ends the loop where it is, and
    /// the statement it was waiting on is cancelled.
    async fn worker_loop(self: &Arc<Self>, work: &Work) {
        while !work.done() {
            let mut sess = Session::new(&self.pool);
            let claimed = work.run(self.claim(&mut sess)).await;
            let job = match settle(claimed, sess) {
                Some(Ok(j)) => j,
                _ => return,
            };
            let Some(job) = job else {
                let mut sess = Session::new(&self.pool);
                let building = work.run(self.has_building(&mut sess)).await;
                if !matches!(settle(building, sess), Some(Ok(true))) {
                    return;
                }
                if work
                    .run(tokio::time::sleep(Duration::from_secs(30)))
                    .await
                    .is_none()
                {
                    return;
                }
                let mut sess = Session::new(&self.pool);
                let recovered = work
                    .run(tokio::time::timeout(
                        Duration::from_secs(5),
                        self.recover_expired_leases(&mut sess),
                    ))
                    .await
                    .and_then(|r| r.ok());
                settle(recovered, sess);
                continue;
            };
            self.process(work, job).await;
        }
    }

    /// claimPendingArchive.
    async fn claim(&self, sess: &mut Session) -> R<Option<Job>> {
        loop {
            let sql = format!(
                "SELECT id,user_id,COALESCE(attachment_payload,''),CAST(expires_at AS TEXT) FROM data_exports WHERE status='ready' AND attachment_status='pending' AND expires_at>CURRENT_TIMESTAMP \
                 AND NOT EXISTS(SELECT 1 FROM data_export_archive_reservations r WHERE r.user_id=data_exports.user_id AND r.state='building') AND {LIVE_USER} ORDER BY created_at,id LIMIT 1"
            );
            let Some(row) = sqlx::query(sqlx::AssertSqlSafe(sql))
                .fetch_optional(sess.conn().await.map_err(db)?)
                .await
                .map_err(db)?
            else {
                return Ok(None);
            };
            let mut job = Job {
                id: row.get(0),
                user_id: row.get(1),
                payload: row.get(2),
                expires_at: row.get(3),
                worker: crate::auth::repo::random_hex(24),
            };
            enum Claim {
                Ok,
                Quota,
                Gone,
            }
            let outcome: Result<Claim, sqlx::Error> = async {
                let mut tx = sess.conn().await?.begin().await?;
                let budget = sqlx::query(
                    "UPDATE data_export_archive_budget SET reserved_bytes=reserved_bytes+1 WHERE id=1 AND reserved_bytes+1<=$1",
                )
                .bind(self.max_total)
                .execute(&mut *tx)
                .await?;
                if budget.rows_affected() != 1 {
                    return Ok(Claim::Quota);
                }
                sqlx::query(
                    "INSERT INTO data_export_archive_reservations(job_id,user_id,reserved_bytes,state,expires_at,lease_owner,lease_until) \
                     VALUES($1,$2,1,'building',$3::timestamptz,$4,$5::timestamptz)",
                )
                .bind(&job.id)
                .bind(&job.user_id)
                .bind(&job.expires_at)
                .bind(&job.worker)
                .bind(lease_until())
                .execute(&mut *tx)
                .await?;
                let changed = sqlx::query(
                    "UPDATE data_exports SET attachment_status='building',attachment_error=NULL WHERE id=$1 AND attachment_status='pending' AND expires_at>CURRENT_TIMESTAMP \
                     AND NOT EXISTS(SELECT 1 FROM data_export_archive_reservations r WHERE r.user_id=data_exports.user_id AND r.state='building' AND r.job_id<>data_exports.id)",
                )
                .bind(&job.id)
                .execute(&mut *tx)
                .await?
                .rows_affected();
                if changed != 1 {
                    return Ok(Claim::Gone);
                }
                tx.commit().await?;
                Ok(Claim::Ok)
            }
            .await;
            match outcome {
                Ok(Claim::Gone) => continue,
                Ok(Claim::Quota) => {
                    if let Ok(conn) = sess.conn().await {
                        let _ = sqlx::query(
                            "UPDATE data_exports SET attachment_status='failed',attachment_error='quota_exceeded' WHERE id=$1 AND attachment_status='pending'",
                        )
                        .bind(&job.id)
                        .execute(conn)
                        .await;
                    }
                    continue;
                }
                Err(e) => return Err(db(e)),
                Ok(Claim::Ok) => {
                    job.payload = std::mem::take(&mut job.payload);
                    return Ok(Some(job));
                }
            }
        }
    }

    /// processPendingArchive.
    async fn process(self: &Arc<Self>, parent: &Work, job: Job) {
        let work = parent.child();
        // heartbeatArchiveLease: it ends when the job is done or its
        // context ends, and a renewal it is waiting on ends with the
        // context only.
        let (done, mut job_done) = tokio::sync::oneshot::channel::<()>();
        {
            let me = self.clone();
            let (id, worker, lease) = (job.id.clone(), job.worker.clone(), work.clone());
            tokio::spawn(async move {
                let mut tick = tokio::time::interval(LEASE / 3);
                tick.tick().await;
                loop {
                    tokio::select! {
                        _ = &mut job_done => return,
                        _ = lease.cancelled() => return,
                        _ = tick.tick() => {}
                    }
                    let mut sess = Session::new(&me.pool);
                    let renewed = lease
                        .run(async {
                            sqlx::query(
                                "UPDATE data_export_archive_reservations SET lease_until=$1::timestamptz WHERE job_id=$2 AND lease_owner=$3 AND state='building'",
                            )
                            .bind(lease_until())
                            .bind(&id)
                            .bind(&worker)
                            .execute(sess.conn().await?)
                            .await
                        })
                        .await;
                    if !matches!(settle(renewed, sess), Some(Ok(ref d)) if d.rows_affected() == 1) {
                        lease.cancel();
                        return;
                    }
                }
            });
        }
        let keep = self.process_inner(&work, &job).await;
        // Go's deferred calls, last one first: the heartbeat is told the
        // job is done, the reservation is released under a fresh five
        // seconds, and the job's context is cancelled.
        drop(done);
        if !keep {
            let mut sess = Session::new(&self.pool);
            let released = tokio::time::timeout(
                Duration::from_secs(5),
                self.release(&mut sess, &job.id, &job.worker),
            )
            .await
            .ok();
            settle(released, sess);
        }
        work.cancel();
    }

    /// The body of processPendingArchive; true when the reservation stays.
    async fn process_inner(self: &Arc<Self>, work: &Work, job: &Job) -> bool {
        if work.done() {
            self.fail(&job.id, &job.worker, "worker_interrupted").await;
            return false;
        }
        if job.payload.is_empty() {
            self.fail(&job.id, &job.worker, "snapshot_unavailable")
                .await;
            return false;
        }
        let attachments = match parse_snapshot(&job.payload) {
            Some(a) if !a.is_empty() => a,
            _ => {
                self.fail(&job.id, &job.worker, "invalid_snapshot").await;
                return false;
            }
        };
        if attachments.len() > MAX_ATTACHMENTS {
            self.fail(&job.id, &job.worker, "too_many_attachments")
                .await;
            return false;
        }
        let reservation = match self.estimate_and_reserve(work, job, &attachments).await {
            Ok(r) => r,
            Err(e) => {
                let mut code = match e {
                    ReserveError::Quota => "quota_exceeded",
                    ReserveError::Other => "archive_unavailable",
                };
                if work.done() {
                    code = "worker_interrupted";
                }
                self.fail(&job.id, &job.worker, code).await;
                return false;
            }
        };
        let built = {
            let me = self.clone();
            let (w, id, gen_) = (work.clone(), job.id.clone(), job.worker.clone());
            tokio::task::spawn_blocking(move || me.build(&w, &id, &attachments, &gen_, reservation))
                .await
                .unwrap_or_else(|e| Err(err_text(&e)))
        };
        let (tmp, size) = match built {
            Ok(Some(b)) => b,
            Ok(None) => {
                self.fail(&job.id, &job.worker, "invalid_snapshot").await;
                return false;
            }
            Err(_) => {
                self.fail(&job.id, &job.worker, "archive_failed").await;
                return false;
            }
        };
        // A context that ends before the file is renamed leaves nothing
        // published; one that ends between the rename and the commit leaves
        // an outcome nobody knows, which keeps the file and the reservation
        // for lease recovery.
        let renamed = AtomicBool::new(false);
        let mut sess = Session::new(&self.pool);
        let published = work
            .run(self.publish(&mut sess, job, &tmp, size, reservation, &renamed))
            .await;
        let published = match settle(published, sess) {
            Some(r) => r,
            None if renamed.load(Ordering::SeqCst) => Err(Publish::Ambiguous),
            None => Err(Publish::Failed),
        };
        match published {
            Ok(()) => true,
            Err(Publish::Ambiguous) => true,
            Err(Publish::Failed) => {
                let _ = tokio::fs::remove_file(self.final_path(&job.id, &job.worker)).await;
                let _ = tokio::fs::remove_file(&tmp).await;
                self.fail(&job.id, &job.worker, "archive_failed").await;
                false
            }
        }
    }

    fn final_path(&self, id: &str, generation: &str) -> PathBuf {
        Path::new(&self.archive_dir).join(format!("{id}-{generation}.zip"))
    }

    /// estimateAndReserve.
    async fn estimate_and_reserve(
        &self,
        work: &Work,
        job: &Job,
        attachments: &[Attachment],
    ) -> Result<i64, ReserveError> {
        let mut total: i64 = 0;
        let mut entries = Vec::with_capacity(attachments.len());
        for (i, a) in attachments.iter().enumerate() {
            if work.done() {
                return Err(ReserveError::Other);
            }
            let (_, size) = open_owned_upload(&self.upload_dir, &a.file_url)
                .map_err(|_| ReserveError::Other)?;
            let size = size as i64;
            if a.file_size.is_some_and(|s| s != size) {
                return Err(ReserveError::Other);
            }
            if size > self.max_bytes - total {
                return Err(ReserveError::Quota);
            }
            total += size;
            entries.push(Entry {
                a,
                path: format!("files/{:06}.bin", i + 1),
                size,
                sha256: "0".repeat(64),
            });
        }
        let manifest_len = manifest(now_nanos(), &entries).len() as i64;
        let mut reserve = total + manifest_len + (attachments.len() as i64 + 1) * 256 + (64 << 10);
        if reserve <= 0 {
            reserve = 1;
        }
        if reserve > self.max_bytes {
            return Err(ReserveError::Quota);
        }
        let mut sess = Session::new(&self.pool);
        let reserved = work.run(self.reserve_budget(&mut sess, job, reserve)).await;
        match settle(reserved, sess) {
            Some(r) => r?,
            None => return Err(ReserveError::Other),
        }
        Ok(reserve)
    }

    /// reserveArchiveBudget.
    async fn reserve_budget(
        &self,
        sess: &mut Session,
        job: &Job,
        amount: i64,
    ) -> Result<(), ReserveError> {
        let r: Result<Result<(), ReserveError>, sqlx::Error> = async {
            let mut tx = sess.conn().await?.begin().await?;
            sqlx::query("UPDATE data_export_archive_budget SET reserved_bytes=reserved_bytes WHERE id=1")
                .execute(&mut *tx)
                .await?;
            let previous: Option<i64> = sqlx::query_scalar(
                "SELECT reserved_bytes FROM data_export_archive_reservations WHERE job_id=$1 AND user_id=$2 AND state='building' AND lease_owner=$3",
            )
            .bind(&job.id)
            .bind(&job.user_id)
            .bind(&job.worker)
            .fetch_optional(&mut *tx)
            .await?;
            let delta = amount - previous.unwrap_or(0);
            let changed = sqlx::query(
                "UPDATE data_export_archive_budget SET reserved_bytes=reserved_bytes+$1 WHERE id=1 AND reserved_bytes+$1>=0 AND reserved_bytes+$1<=$2",
            )
            .bind(delta)
            .bind(self.max_total)
            .execute(&mut *tx)
            .await?
            .rows_affected();
            if changed != 1 {
                return Ok(Err(ReserveError::Quota));
            }
            if previous.is_none() {
                sqlx::query(
                    "INSERT INTO data_export_archive_reservations(job_id,user_id,reserved_bytes,state,expires_at,lease_owner,lease_until) \
                     VALUES($1,$2,$3,'building',$4::timestamptz,$5,$6::timestamptz)",
                )
                .bind(&job.id)
                .bind(&job.user_id)
                .bind(amount)
                .bind(&job.expires_at)
                .bind(&job.worker)
                .bind(lease_until())
                .execute(&mut *tx)
                .await?;
            } else {
                let changed = sqlx::query(
                    "UPDATE data_export_archive_reservations SET reserved_bytes=$1,lease_until=$2::timestamptz WHERE job_id=$3 AND user_id=$4 AND state='building' AND lease_owner=$5",
                )
                .bind(amount)
                .bind(lease_until())
                .bind(&job.id)
                .bind(&job.user_id)
                .bind(&job.worker)
                .execute(&mut *tx)
                .await?
                .rows_affected();
                if changed != 1 {
                    return Ok(Err(ReserveError::Other));
                }
            }
            tx.commit().await?;
            Ok(Ok(()))
        }
        .await;
        r.unwrap_or(Err(ReserveError::Other))
    }

    /// buildAttachmentArchive: the temporary ZIP's path and size, None for
    /// an empty snapshot.
    fn build(
        &self,
        work: &Work,
        job_id: &str,
        attachments: &[Attachment],
        generation: &str,
        byte_limit: i64,
    ) -> R<Option<(PathBuf, i64)>> {
        if attachments.is_empty() {
            return Ok(None);
        }
        if attachments.len() > MAX_ATTACHMENTS {
            return Err("too many attachments for export".into());
        }
        if !self.configured() {
            return Err("binary data export storage is not configured".into());
        }
        ensure_storage(&self.upload_dir, &self.archive_dir)?;
        if !valid_id(generation) {
            return Err("invalid archive generation".into());
        }
        let limit = if byte_limit <= 0 || byte_limit > self.max_bytes {
            self.max_bytes
        } else {
            byte_limit
        };
        let tmp = Path::new(&self.archive_dir).join(format!(
            ".tmp-{job_id}-{generation}-{}.zip",
            u32::from_str_radix(&crate::auth::repo::random_hex(4), 16).unwrap_or(0)
        ));
        let file = crate::gofs::private_file()
            .create_new(true)
            .open(&tmp)
            .map_err(|e| format!("create export archive: {e}", e = err_text(&e)))?;
        let result = self.write_zip(work, file, attachments, limit);
        match result {
            Ok(file) => {
                let synced = file.sync_all();
                drop(file);
                let size = std::fs::metadata(&tmp).map(|m| m.len() as i64);
                match (synced, size) {
                    (Ok(()), Ok(size)) if size <= limit => Ok(Some((tmp, size))),
                    _ => {
                        let _ = std::fs::remove_file(&tmp);
                        Err("attachment archive exceeds configured limit".into())
                    }
                }
            }
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                Err(e)
            }
        }
    }

    fn write_zip(
        &self,
        work: &Work,
        file: std::fs::File,
        attachments: &[Attachment],
        limit: i64,
    ) -> R<std::fs::File> {
        let exported_at = now_nanos();
        let mut zip = Zip::new(LimitWriter {
            file,
            limit,
            written: 0,
        });
        let io = |e: std::io::Error| err_text(&e);
        let mut total: i64 = 0;
        let mut entries = Vec::with_capacity(attachments.len());
        let mut buf = vec![0u8; 64 * 1024];
        for (i, a) in attachments.iter().enumerate() {
            if work.done() {
                return Err("context canceled".into());
            }
            let (mut source, size) = open_owned_upload(&self.upload_dir, &a.file_url)
                .map_err(|e| format!("open attachment {}: {e}", a.id, e = err_text(&e)))?;
            let size = size as i64;
            if a.file_size.is_some_and(|s| s != size) {
                return Err(format!("attachment {} size changed", a.id));
            }
            if size > self.max_bytes - total {
                return Err("attachment archive exceeds configured limit".into());
            }
            let path = format!("files/{:06}.bin", i + 1);
            zip.header(&path, now_nanos()).map_err(io)?;
            let mut digest = Sha256::new();
            let mut crc = flate2::Crc::new();
            let mut written: i64 = 0;
            loop {
                if work.done() {
                    return Err("context canceled".into());
                }
                let n = source.read(&mut buf).map_err(io)?;
                if n == 0 {
                    break;
                }
                if n as i64 > self.max_bytes - total - written {
                    return Err("attachment archive exceeds configured limit".into());
                }
                zip.put(&buf[..n]).map_err(io)?;
                digest.update(&buf[..n]);
                crc.update(&buf[..n]);
                written += n as i64;
            }
            if written != size {
                return Err(format!("attachment {} changed while exporting", a.id));
            }
            zip.finish_entry(crc.sum(), written as u64).map_err(io)?;
            total += written;
            entries.push(Entry {
                a,
                path,
                size: written,
                sha256: digest
                    .finalize()
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect(),
            });
        }
        let body = manifest(exported_at, &entries);
        zip.header("manifest.json", exported_at).map_err(io)?;
        let mut crc = flate2::Crc::new();
        crc.update(body.as_bytes());
        zip.put(body.as_bytes()).map_err(io)?;
        zip.finish_entry(crc.sum(), body.len() as u64).map_err(io)?;
        zip.close()
            .map(|w| w.file)
            .map_err(|e| format!("finalize export archive: {e}", e = err_text(&e)))
    }

    /// publishArchive.
    async fn publish(
        &self,
        sess: &mut Session,
        job: &Job,
        tmp: &Path,
        size: i64,
        reserved: i64,
        renamed: &AtomicBool,
    ) -> Result<(), Publish> {
        let final_path = self.final_path(&job.id, &job.worker);
        let r: Result<bool, sqlx::Error> = async {
            let mut tx = sess.conn().await?.begin().await?;
            let status: Option<String> = sqlx::query_scalar(
                "SELECT attachment_status FROM data_exports WHERE id=$1 AND user_id=$2 AND expires_at>CURRENT_TIMESTAMP",
            )
            .bind(&job.id)
            .bind(&job.user_id)
            .fetch_optional(&mut *tx)
            .await?;
            if status.as_deref() != Some("building") {
                return Ok(false);
            }
            let delta = reserved - size;
            let changed = sqlx::query(
                "UPDATE data_export_archive_budget SET reserved_bytes=reserved_bytes-$1 WHERE id=1 AND reserved_bytes>=$2 AND reserved_bytes-$1<=$3",
            )
            .bind(delta)
            .bind(reserved)
            .bind(self.max_total)
            .execute(&mut *tx)
            .await?
            .rows_affected();
            if changed != 1 {
                return Ok(false);
            }
            let changed = sqlx::query(
                "UPDATE data_export_archive_reservations SET reserved_bytes=$1,state='ready',lease_until=NULL WHERE job_id=$2 AND user_id=$3 AND state='building' AND lease_owner=$4",
            )
            .bind(size)
            .bind(&job.id)
            .bind(&job.user_id)
            .bind(&job.worker)
            .execute(&mut *tx)
            .await?
            .rows_affected();
            if changed != 1 {
                return Ok(false);
            }
            let sql = format!(
                "UPDATE data_exports SET attachment_status='ready',attachment_error=NULL WHERE id=$1 AND user_id=$2 AND attachment_status='building' AND expires_at>CURRENT_TIMESTAMP AND {LIVE_USER} \
                 AND EXISTS(SELECT 1 FROM data_export_archive_reservations r WHERE r.job_id=data_exports.id AND r.state='ready' AND r.lease_owner=$3)"
            );
            let changed = sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(&job.id)
                .bind(&job.user_id)
                .bind(&job.worker)
                .execute(&mut *tx)
                .await?
                .rows_affected();
            if changed != 1 {
                return Ok(false);
            }
            // os.Rename, on this thread: the flag must not trail the file.
            if std::fs::rename(tmp, &final_path).is_err() {
                return Ok(false);
            }
            renamed.store(true, Ordering::SeqCst);
            match tx.commit().await {
                Ok(()) => Ok(true),
                Err(e) => Err(e),
            }
        }
        .await;
        match r {
            Ok(true) => Ok(()),
            Ok(false) => Err(Publish::Failed),
            Err(_) if renamed.load(Ordering::SeqCst) => Err(Publish::Ambiguous),
            Err(_) => Err(Publish::Failed),
        }
    }

    /// failArchive: under five seconds of its own, not the worker's
    /// context.
    async fn fail(&self, id: &str, worker: &str, code: &str) {
        let mut sess = Session::new(&self.pool);
        let failed = tokio::time::timeout(Duration::from_secs(5), async {
            sqlx::query(
                "UPDATE data_exports SET attachment_status='failed',attachment_error=$1 WHERE id=$2 AND attachment_status='building' \
                 AND EXISTS(SELECT 1 FROM data_export_archive_reservations r WHERE r.job_id=data_exports.id AND r.state='building' AND r.lease_owner=$3)",
            )
            .bind(code)
            .bind(id)
            .bind(worker)
            .execute(sess.conn().await?)
            .await
        })
        .await
        .ok();
        settle(failed, sess);
    }

    /// releaseArchiveReservation (`worker` "" releases a non-building one).
    async fn release(&self, sess: &mut Session, id: &str, worker: &str) -> R<()> {
        let mut tx = sess.conn().await.map_err(db)?.begin().await.map_err(db)?;
        sqlx::query(
            "UPDATE data_export_archive_budget SET reserved_bytes=reserved_bytes WHERE id=1",
        )
        .execute(&mut *tx)
        .await
        .map_err(db)?;
        let Some(row) = sqlx::query(
            "SELECT reserved_bytes,state,COALESCE(lease_owner,'') FROM data_export_archive_reservations WHERE job_id=$1",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db)?
        else {
            return Ok(());
        };
        let (amount, state, owner): (i64, String, String) = (row.get(0), row.get(1), row.get(2));
        if !worker.is_empty() && (state != "building" || owner != worker) {
            return Ok(());
        }
        if worker.is_empty() && state == "building" {
            return Ok(());
        }
        let changed = sqlx::query(
            "DELETE FROM data_export_archive_reservations WHERE job_id=$1 AND state=$2 AND COALESCE(lease_owner,'')=$3",
        )
        .bind(id)
        .bind(&state)
        .bind(&owner)
        .execute(&mut *tx)
        .await
        .map_err(db)?
        .rows_affected();
        if changed != 1 {
            return tx.commit().await.map_err(db);
        }
        let changed = sqlx::query(
            "UPDATE data_export_archive_budget SET reserved_bytes=reserved_bytes-$1 WHERE id=1 AND reserved_bytes>=$1",
        )
        .bind(amount)
        .execute(&mut *tx)
        .await
        .map_err(db)?
        .rows_affected();
        if changed != 1 {
            return Err("archive budget ledger is inconsistent".into());
        }
        tx.commit().await.map_err(db)
    }

    /// recoverExpiredArchiveLeases.
    async fn recover_expired_leases(&self, sess: &mut Session) -> R<()> {
        {
            let mut tx = sess.conn().await.map_err(db)?.begin().await.map_err(db)?;
            recover_tx(&mut tx).await.map_err(db)?;
            tx.commit().await.map_err(db)?;
        }
        self.remove_stale(sess).await
    }

    /// PurgeExpired. The start gives it no bound; the hourly sweep gives it
    /// what is left of its minute, and past that the statement in flight is
    /// cancelled on the server. A stop does not end it (maintenance.rs).
    pub async fn purge_expired(&self, deadline: Option<tokio::time::Instant>) -> R<()> {
        self.bounded(deadline, async |sess| self.purge_expired_on(sess).await)
            .await
    }

    async fn purge_expired_on(&self, sess: &mut Session) -> R<()> {
        if self.configured() {
            ensure_storage(&self.upload_dir, &self.archive_dir)?;
            self.recover_expired_leases(sess).await?;
        }
        sqlx::query("DELETE FROM data_exports WHERE expires_at<=CURRENT_TIMESTAMP")
            .execute(sess.conn().await.map_err(db)?)
            .await
            .map_err(db)?;
        self.remove_stale(sess).await
    }

    /// removeStaleArchives.
    async fn remove_stale(&self, sess: &mut Session) -> R<()> {
        if self.archive_dir.is_empty() {
            return Ok(());
        }
        let entries = match list_dir(&self.archive_dir).await {
            Ok(d) => d,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(err_text(&e)),
        };
        let pairs = |rows: Vec<sqlx::postgres::PgRow>| -> HashSet<String> {
            rows.iter()
                .map(|r| {
                    format!(
                        "{}-{}",
                        r.get::<String, _>(0),
                        r.get::<Option<String>, _>(1).unwrap_or_default()
                    )
                })
                .collect()
        };
        let sql = format!(
            "SELECT e.id,r.lease_owner FROM data_exports e JOIN data_export_archive_reservations r ON r.job_id=e.id AND r.user_id=e.user_id AND r.state='ready' \
             WHERE e.status='ready' AND e.attachment_status='ready' AND e.expires_at>CURRENT_TIMESTAMP AND {}",
            LIVE_USER.replace("data_exports.user_id", "e.user_id")
        );
        let mut active = pairs(
            sqlx::query(sqlx::AssertSqlSafe(sql))
                .fetch_all(sess.conn().await.map_err(db)?)
                .await
                .map_err(db)?,
        );
        let building = pairs(
            sqlx::query(
                "SELECT job_id,lease_owner FROM data_export_archive_reservations WHERE state='building'",
            )
            .fetch_all(sess.conn().await.map_err(db)?)
            .await
            .map_err(db)?,
        );
        // job -> (generation, expires as micros)
        let mut abandoned: HashMap<String, (String, i64)> = HashMap::new();
        async fn lease_rows(
            sess: &mut Session,
            state: &'static str,
        ) -> Result<Vec<sqlx::postgres::PgRow>, sqlx::Error> {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "SELECT job_id,COALESCE(lease_owner,''),{} FROM data_export_archive_reservations WHERE state='{state}'",
                crate::epoch_micros!("expires_at")
            )))
            .fetch_all(sess.conn().await?)
            .await
        }
        for r in lease_rows(sess, "abandoned").await.map_err(db)? {
            abandoned.insert(r.get(0), (r.get(1), r.get(2)));
        }
        let mut orphaned = Vec::new();
        for r in lease_rows(sess, "ready").await.map_err(db)? {
            let (id, generation, expires): (String, String, i64) = (r.get(0), r.get(1), r.get(2));
            if !active.contains(&format!("{id}-{generation}")) {
                orphaned.push((id, generation, expires));
            }
        }
        for (id, generation, expires) in orphaned {
            let (marked, is_active) = self.abandon_orphan(sess, &id, &generation).await?;
            if marked {
                abandoned.insert(id, (generation, expires));
            } else if is_active {
                active.insert(format!("{id}-{generation}"));
            }
        }
        let now_micros = (now_nanos() / 1000) as i64;
        let fresh = |id: &str, generation: &str| {
            abandoned
                .get(id)
                .is_some_and(|(g, exp)| g == generation && now_micros < *exp)
        };
        for (name, entry) in &entries {
            let regular = entry.metadata().await.is_ok_and(|m| m.is_file());
            if let Some(rest) = name.strip_prefix(".tmp-") {
                if rest.len() > 48 + 1 + 48 && rest.is_char_boundary(97) {
                    let (id, generation) = (&rest[..48], &rest[49..97]);
                    if building.contains(&format!("{id}-{generation}")) || fresh(id, generation) {
                        continue;
                    }
                    if regular {
                        let _ =
                            tokio::fs::remove_file(Path::new(&self.archive_dir).join(name)).await;
                    }
                }
                continue;
            }
            let Some(stem) = name.strip_suffix(".zip") else {
                continue;
            };
            let parts: Vec<&str> = stem.split('-').collect();
            if parts.len() != 2 || !valid_id(parts[0]) || !valid_id(parts[1]) {
                continue;
            }
            let key = format!("{}-{}", parts[0], parts[1]);
            if active.contains(&key) || building.contains(&key) || fresh(parts[0], parts[1]) {
                continue;
            }
            if regular {
                let _ = tokio::fs::remove_file(Path::new(&self.archive_dir).join(name)).await;
            }
        }
        let remaining: Vec<String> = list_dir(&self.archive_dir)
            .await
            .map_err(|e| err_text(&e))?
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        for (id, (generation, expires)) in &abandoned {
            if now_micros < *expires {
                continue;
            }
            let prefix = format!(".tmp-{id}-{generation}-");
            let zip = format!("{id}-{generation}.zip");
            if !remaining
                .iter()
                .any(|n| n.starts_with(&prefix) || *n == zip)
            {
                let _ = self.release(sess, id, "").await;
            }
        }
        Ok(())
    }

    /// abandonOrphanedReadyArchive: (marked abandoned, still active).
    async fn abandon_orphan(
        &self,
        sess: &mut Session,
        id: &str,
        generation: &str,
    ) -> R<(bool, bool)> {
        let live = "u.is_bot=0 AND u.deleted_at IS NULL AND u.is_platform_banned=0 AND NOT EXISTS(SELECT 1 FROM account_lifecycle l WHERE l.user_id=u.id AND l.disabled_at IS NOT NULL)";
        let mut tx = sess.conn().await.map_err(db)?.begin().await.map_err(db)?;
        sqlx::query(
            "UPDATE data_export_archive_budget SET reserved_bytes=reserved_bytes WHERE id=1",
        )
        .execute(&mut *tx)
        .await
        .map_err(db)?;
        let changed = sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE data_export_archive_reservations SET state='abandoned',lease_until=NULL WHERE job_id=$1 AND lease_owner=$2 AND state='ready' \
             AND NOT EXISTS(SELECT 1 FROM data_exports e JOIN users u ON u.id=e.user_id WHERE e.id=data_export_archive_reservations.job_id AND e.user_id=data_export_archive_reservations.user_id \
             AND e.status='ready' AND e.attachment_status='ready' AND e.expires_at>CURRENT_TIMESTAMP AND {live})"
        )))
        .bind(id)
        .bind(generation)
        .execute(&mut *tx)
        .await
        .map_err(db)?
        .rows_affected();
        if changed == 1 {
            tx.commit().await.map_err(db)?;
            return Ok((true, false));
        }
        let exists: Option<i32> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT 1 FROM data_exports e JOIN data_export_archive_reservations r ON r.job_id=e.id AND r.user_id=e.user_id AND r.state='ready' AND r.lease_owner=$1 \
             JOIN users u ON u.id=e.user_id WHERE e.id=$2 AND e.status='ready' AND e.attachment_status='ready' AND e.expires_at>CURRENT_TIMESTAMP AND {live}"
        )))
        .bind(generation)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db)?;
        tx.commit().await.map_err(db)?;
        Ok((false, exists.is_some()))
    }
}

enum Publish {
    Failed,
    Ambiguous,
}

/// os.ReadDir: the directory's entries with their names. An error while
/// reading, at the open or part-way through, is returned and the entries
/// read so far are dropped: removeStaleArchives stops its pass on it, so a
/// short listing never releases a reservation whose file is still there.
async fn list_dir(dir: &str) -> std::io::Result<Vec<(String, tokio::fs::DirEntry)>> {
    let mut rd = tokio::fs::read_dir(dir).await?;
    let mut out = Vec::new();
    while let Some(e) = rd.next_entry().await? {
        out.push((e.file_name().to_string_lossy().into_owned(), e));
    }
    Ok(out)
}

/// The transaction of recoverExpiredArchiveLeases.
async fn recover_tx(tx: &mut PgConnection) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE data_export_archive_budget SET reserved_bytes=reserved_bytes WHERE id=1")
        .execute(&mut *tx)
        .await?;
    let now = ts(now_nanos());
    let expired: Vec<String> = sqlx::query_scalar(
        "SELECT job_id FROM data_export_archive_reservations WHERE state='building' AND lease_until<=$1::timestamptz",
    )
    .bind(&now)
    .fetch_all(&mut *tx)
    .await?;
    for id in expired {
        let now = now_nanos();
        let keep_until = ts(now + (WORK_LIMIT + LEASE).as_nanos() as i128);
        let changed = sqlx::query(
            "UPDATE data_export_archive_reservations SET state='abandoned',lease_until=NULL,expires_at=$1::timestamptz WHERE job_id=$2 AND state='building' AND lease_until<=$3::timestamptz",
        )
        .bind(keep_until)
        .bind(&id)
        .bind(ts(now))
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if changed == 0 {
            continue;
        }
        sqlx::query(
            "UPDATE data_exports SET attachment_status='failed',attachment_error='worker_interrupted' WHERE id=$1 AND attachment_status='building' \
             AND EXISTS(SELECT 1 FROM data_export_archive_reservations r WHERE r.job_id=data_exports.id AND r.state='abandoned')",
        )
        .bind(&id)
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query(
        "UPDATE data_exports SET attachment_status='failed',attachment_error='worker_interrupted' WHERE attachment_status='building' \
         AND NOT EXISTS(SELECT 1 FROM data_export_archive_reservations r WHERE r.job_id=data_exports.id)",
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE data_export_archive_budget SET reserved_bytes=COALESCE((SELECT SUM(reserved_bytes) FROM data_export_archive_reservations),0) WHERE id=1",
    )
    .execute(&mut *tx)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_decodes_like_unmarshal() {
        let a = parse_snapshot(r#"[{"ID":"a","file_url":"/api/uploads/x","file_size":3,"mime_type":null,"created_at":{"x":1},"encryption_version":1,"file_key_index":2}]"#).unwrap();
        assert_eq!(a[0].id, "a");
        assert_eq!(a[0].file_size, Some(3));
        assert_eq!(a[0].file_key_index, Some(2));
        assert!(parse_snapshot("null").unwrap().is_empty());
        assert!(parse_snapshot(r#"[{"file_size":1.5}]"#).is_none());
        assert!(parse_snapshot(r#"[{"id":5}]"#).is_none());
        assert!(parse_snapshot("{}").is_none());
    }

    #[test]
    fn manifest_indents_like_go() {
        let a = Attachment {
            id: "a1".into(),
            section: "channel_attachments".into(),
            filename: "<x>".into(),
            ..Default::default()
        };
        let m = manifest(
            0,
            &[Entry {
                a: &a,
                path: "files/000001.bin".into(),
                size: 3,
                sha256: "0".repeat(64),
            }],
        );
        assert!(m.starts_with("{\n  \"format\": \"hichat-attachment-archive-v1\",\n  \"exported_at\": \"1970-01-01T00:00:00Z\",\n  \"files\": [\n    {\n      \"id\": \"a1\",\n"));
        assert!(m.contains("\"filename\": \"\\u003cx\\u003e\",\n"));
        assert!(m.contains("\"mime_type\": null,\n"));
        assert!(m.ends_with("    }\n  ],\n  \"encrypted_files_note\": \"Encrypted attachments are preserved as opaque bytes. Their message ciphertext and local device keys are required to decrypt them.\"\n}"));
    }

    /// The recorder of tools/zip64-vectors.go: the stream with its runs of
    /// 32 or more zero bytes counted instead of kept.
    #[derive(Default)]
    struct Recorder {
        text: String,
        literal: Vec<u8>,
        zeros: u64,
        total: u64,
        tail: Vec<u8>,
    }

    impl Recorder {
        fn token(&mut self, t: &str) {
            if !self.text.is_empty() {
                self.text.push(' ');
            }
            self.text.push_str(t);
        }

        fn flush_zeros(&mut self) {
            if self.zeros >= 32 {
                if !self.literal.is_empty() {
                    let t = format!("h{}", hex::encode(&self.literal));
                    self.token(&t);
                    self.literal.clear();
                }
                let t = format!("z{}", self.zeros);
                self.token(&t);
            } else {
                self.literal
                    .extend(std::iter::repeat_n(0u8, self.zeros as usize));
            }
            self.zeros = 0;
        }

        fn finish(mut self) -> (u64, String, Vec<u8>) {
            self.flush_zeros();
            if !self.literal.is_empty() {
                let t = format!("h{}", hex::encode(&self.literal));
                self.token(&t);
            }
            (self.total, self.text, self.tail)
        }
    }

    impl Write for Recorder {
        fn write(&mut self, p: &[u8]) -> std::io::Result<usize> {
            self.total += p.len() as u64;
            self.tail
                .extend_from_slice(&p[p.len().saturating_sub(98)..]);
            let cut = self.tail.len().saturating_sub(98);
            self.tail.drain(..cut);
            if p.iter().all(|&b| b == 0) {
                self.zeros += p.len() as u64;
                return Ok(p.len());
            }
            for &b in p {
                if b == 0 {
                    self.zeros += 1;
                } else {
                    self.flush_zeros();
                    self.literal.push(b);
                }
            }
            Ok(p.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Recorder {
        /// `n` zero bytes, as `write` would record them one chunk at a
        /// time, without the bytes.
        fn zeros(&mut self, n: u64) {
            self.total += n;
            if n >= 98 {
                self.tail.clear();
                self.tail.resize(98, 0);
            } else {
                self.tail.extend(std::iter::repeat_n(0u8, n as usize));
                let cut = self.tail.len().saturating_sub(98);
                self.tail.drain(..cut);
            }
            self.zeros += n;
        }
    }

    impl Zip<Recorder> {
        /// `put` of `n` zero bytes without the bytes: what is buffered goes
        /// out first, as a write larger than the buffer makes it.
        fn put_zeros(&mut self, n: u64) -> std::io::Result<()> {
            self.out.flush()?;
            self.out.get_mut().zeros(n);
            self.count += n;
            Ok(())
        }
    }

    /// The CRC-32 of `n` zero bytes, in about 32 * log2(n) steps: the
    /// register after one zero bit is a linear map of the register before
    /// it, so the map for n bytes is that one raised to the power 8n.
    fn crc32_of_zeros(n: u64) -> u32 {
        fn apply(map: &[u32; 32], mut v: u32) -> u32 {
            let mut sum = 0;
            for row in map {
                if v & 1 != 0 {
                    sum ^= row;
                }
                v >>= 1;
            }
            sum
        }
        fn square(map: &[u32; 32]) -> [u32; 32] {
            std::array::from_fn(|i| apply(map, map[i]))
        }
        // One zero bit: shift right, and the bit shifted out brings in the
        // reflected polynomial.
        let mut map: [u32; 32] = std::array::from_fn(|i| match i {
            0 => 0xedb8_8320,
            _ => 1 << (i - 1),
        });
        for _ in 0..3 {
            map = square(&map);
        }
        let (mut register, mut left) = (0xffff_ffffu32, n);
        while left != 0 {
            if left & 1 != 0 {
                register = apply(&map, register);
            }
            map = square(&map);
            left >>= 1;
        }
        !register
    }

    #[test]
    fn crc32_of_zeros_is_the_crc_of_the_bytes() {
        for n in [0usize, 1, 2, 7, 8, 9, 255, 4096, 65_535, 65_536, 1_000_003] {
            let mut crc = flate2::Crc::new();
            crc.update(&vec![0u8; n]);
            assert_eq!(crc32_of_zeros(n as u64), crc.sum(), "{n}");
        }
    }

    /// The archives of tools/zip64-vectors.go, written here and compared
    /// with what archive/zip wrote: the whole stream where it is short, its
    /// digest, its length and its last records everywhere. They sit at the
    /// sizes, offsets and entry counts where the zip64 records begin.
    ///
    /// The layout depends on an entry's size and offset, never on its
    /// bytes, so `real_bytes` false tells the writer and the recorder how
    /// many zeros an entry holds without handing them over, and takes the
    /// entry's CRC from `crc32_of_zeros`. Headers, data descriptors, the
    /// central directory and the end records are written by the same code
    /// either way.
    fn zip64_cases(real_bytes: bool) {
        const MODIFIED: i128 = 1_709_214_359 * 1_000_000_000;
        let zeros = vec![0u8; 64 << 10];
        let mut lines = include_str!("../../tests/zip64_go_vectors.txt")
            .lines()
            .peekable();
        let mut cases = 0;
        let mut large = 0;
        while let Some(line) = lines.next() {
            let head: Vec<&str> = line.split(' ').collect();
            assert_eq!(head[0], "case", "{line}");
            let (name, total, digest) = (head[1], head[2].parse::<u64>().unwrap(), head[3]);
            let mut zip = Zip::new(Recorder::default());
            let mut tail = "";
            let mut stream = None;
            while let Some(next) = lines.next_if(|l| !l.starts_with("case ")) {
                let f: Vec<&str> = next.splitn(4, ' ').collect();
                match f[0] {
                    "entry" => {
                        zip.header(f[1], MODIFIED).unwrap();
                        let (crc, size) = if f[2] == "text" {
                            let mut crc = flate2::Crc::new();
                            crc.update(f[3].as_bytes());
                            zip.put(f[3].as_bytes()).unwrap();
                            (crc.sum(), f[3].len() as u64)
                        } else {
                            let size: u64 = f[3].parse().unwrap();
                            large += u64::from(size > U32_MAX / 2);
                            if real_bytes {
                                let mut crc = flate2::Crc::new();
                                let mut left = size;
                                while left > 0 {
                                    let n = left.min(zeros.len() as u64) as usize;
                                    crc.update(&zeros[..n]);
                                    zip.put(&zeros[..n]).unwrap();
                                    left -= n as u64;
                                }
                                (crc.sum(), size)
                            } else {
                                zip.put_zeros(size).unwrap();
                                (crc32_of_zeros(size), size)
                            }
                        };
                        zip.finish_entry(crc, size).unwrap();
                    }
                    "entries" => {
                        for i in 0..f[1].parse::<usize>().unwrap() {
                            zip.header(&format!("files/{:06}.bin", i + 1), MODIFIED)
                                .unwrap();
                            zip.finish_entry(0, 0).unwrap();
                        }
                    }
                    "tail" => tail = f[1],
                    "stream" => stream = Some(&next["stream ".len()..]),
                    other => panic!("{other}"),
                }
            }
            let (got_total, got_stream, got_tail) = zip.close().unwrap().finish();
            if let Some(stream) = stream {
                assert_eq!(got_stream, stream, "{name}");
            }
            assert_eq!(hex::encode(&got_tail), tail, "{name}");
            assert_eq!(got_total, total, "{name}");
            let sum: String = Sha256::digest(got_stream.as_bytes())
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            assert_eq!(sum, digest, "{name}");
            cases += 1;
        }
        assert_eq!(cases, 8);
        // The fixture still holds its entries of about 4 GiB.
        assert_eq!(large, 5);
    }

    #[test]
    fn zip64_records_match_go() {
        zip64_cases(false);
    }

    /// The same eight archives with every entry's bytes written and summed:
    /// about 21 GiB through the writer, minutes without optimization.
    /// `cargo test --release --offline -- --ignored zip64` runs it.
    #[test]
    #[ignore = "writes about 21 GiB of zeros; the layout is proved by zip64_records_match_go"]
    fn zip64_records_match_go_with_every_byte_written() {
        zip64_cases(true);
    }

    #[tokio::test]
    async fn work_ends_with_its_parent_its_own_flag_or_the_deadline() {
        let far = Instant::now() + Duration::from_secs(600);
        let parent = Work::new(far);
        let child = parent.child();
        let other = parent.child();
        assert!(!child.done());
        assert_eq!(child.run(async { 7 }).await, Some(7));
        // A lost lease ends one job, not the worker.
        child.cancel();
        assert!(child.done() && !parent.done() && !other.done());
        assert_eq!(child.run(async { 7 }).await, None);
        // StopArchiveWorker ends the worker and the job in hand, and a step
        // that is waiting returns at once.
        let waiting = {
            let other = other.clone();
            tokio::spawn(async move { other.run(std::future::pending::<()>()).await })
        };
        tokio::task::yield_now().await;
        parent.cancel();
        assert!(parent.done() && other.done());
        assert_eq!(waiting.await.unwrap(), None);
        // The work limit.
        let late = Work::new(Instant::now() + Duration::from_millis(30));
        assert_eq!(late.run(std::future::pending::<()>()).await, None);
        assert!(late.done() && late.child().done());
    }

    fn archive_at(port: u16) -> Arc<Archive> {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .acquire_timeout(Duration::from_secs(60))
            .connect_lazy(&format!("postgres://u:p@127.0.0.1:{port}/d"))
            .unwrap();
        Arc::new(Archive {
            pool,
            upload_dir: "uploads".into(),
            archive_dir: "archives".into(),
            max_bytes: 1 << 20,
            max_total: 1 << 20,
            worker: Mutex::new(WorkerState::default()),
        })
    }

    #[tokio::test]
    async fn stop_without_a_worker_keeps_one_from_starting() {
        let archive = archive_at(1);
        assert_eq!(archive.stop(Duration::from_secs(1)).await, Ok(()));
        archive.kick();
        let state = archive.worker.lock().unwrap();
        assert!(state.stopping && !state.running && state.cancel.is_none());
    }

    /// A worker whose claim query hangs (the database accepts the
    /// connection and never answers) is cancelled by stop: the loop ends at
    /// once, the worker's state is cleared, and no worker starts again.
    /// What stop waits for is the goroutine's end, which comes after the
    /// last five-second look for pending work; that look is not bound to
    /// the worker's context, so a short wait runs out.
    #[tokio::test]
    async fn stop_cancels_a_worker_that_is_waiting_on_the_database() {
        // A port the system picks: nothing a parity run could be using.
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("an ephemeral port");
        let port = listener.local_addr().unwrap().port();
        let held = tokio::spawn(async move {
            let mut open = Vec::new();
            while let Ok((socket, _)) = listener.accept().await {
                open.push(socket);
            }
        });
        let archive = archive_at(port);
        archive.kick();
        archive.kick();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(archive.worker.lock().unwrap().running);
        let begun = Instant::now();
        assert_eq!(
            archive.stop(Duration::from_millis(500)).await,
            Err("context deadline exceeded")
        );
        assert!(begun.elapsed() < Duration::from_secs(3));
        {
            let state = archive.worker.lock().unwrap();
            assert!(state.stopping && !state.running);
            assert!(state.cancel.is_none() && state.done.is_none());
        }
        // The worker is past its loop: a second stop has nothing to wait for.
        assert_eq!(archive.stop(Duration::from_secs(1)).await, Ok(()));
        archive.kick();
        assert!(!archive.worker.lock().unwrap().running);
        held.abort();
    }

    #[test]
    fn dos_times() {
        // 2024-02-29 13:45:59 UTC
        let (t, d, u) = dos_time(1_709_214_359 * 1_000_000_000);
        assert_eq!(d, (29 + (2 << 5) + ((2024 - 1980) << 9)) as u16);
        assert_eq!(t, (59 / 2 + (45 << 5) + (13 << 11)) as u16);
        assert_eq!(u, 1_709_214_359);
    }

    #[test]
    fn storage_must_be_separate() {
        let base = std::env::temp_dir().join(format!("hichat-archive-test-{}", std::process::id()));
        let up = base.join("uploads");
        let ex = up.join("exports");
        std::fs::create_dir_all(&up).unwrap();
        assert!(ensure_storage(up.to_str().unwrap(), ex.to_str().unwrap()).is_err());
        assert!(ensure_storage(up.to_str().unwrap(), base.join("ex").to_str().unwrap()).is_ok());
        assert!(ensure_storage("", "x").is_err());
        // Owner only, also when it was there with wider bits
        // (sqlite_data_export_archive.go:149-163).
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let made = base.join("ex");
            assert_eq!(crate::gofs::mode_of(&made), 0o700);
            std::fs::set_permissions(&made, std::fs::Permissions::from_mode(0o755)).unwrap();
            assert!(ensure_storage(up.to_str().unwrap(), made.to_str().unwrap()).is_ok());
            assert_eq!(crate::gofs::mode_of(&made), 0o700);
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn list_dir_returns_every_entry_or_the_error() {
        let base = std::env::temp_dir().join(format!(
            "hichat-archive-list-{}-{}",
            std::process::id(),
            now_nanos()
        ));
        std::fs::create_dir_all(base.join("sub")).unwrap();
        for i in 0..70 {
            std::fs::write(base.join(format!("{i:02}.zip")), b"z").unwrap();
        }
        let mut names: Vec<String> = list_dir(base.to_str().unwrap())
            .await
            .unwrap()
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        names.sort();
        let mut want: Vec<String> = (0..70).map(|i| format!("{i:02}.zip")).collect();
        want.push("sub".into());
        assert_eq!(names, want);

        // A missing directory is the one error removeStaleArchives accepts.
        let missing = list_dir(base.join("gone").to_str().unwrap()).await;
        assert_eq!(missing.unwrap_err().kind(), std::io::ErrorKind::NotFound);
        // Any other failure to read is an error, never a short listing.
        assert!(
            list_dir(base.join("00.zip").to_str().unwrap())
                .await
                .is_err()
        );
        let _ = std::fs::remove_dir_all(&base);
    }
}
