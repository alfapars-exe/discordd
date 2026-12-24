//! services/dm_upload_service.go: DM files are staged as
//! `dmstage_{16 hex}_{name}` before their dm_attachments row exists (the
//! idempotent send commits the rows with the message; the legacy send adds
//! them after it), and a staged file is only discarded while no row names it.
//! The startup cleanup (cleanup.rs) reconciles what a lost commit leaves.
use crate::logx::err_text;

use super::repo::game_mutation_guard;
use super::{Attachment, Dms, DmsResult, Fail, internal};
use crate::goresp::{GoError, Obj, Sentinel};
use crate::uploads::multipart::FilePart;
use crate::uploads::{safe_join, sniff};
use sha2::{Digest as _, Sha256};
use sqlx::PgConnection;
use std::io::Write as _;

/// time.Time{} in microseconds since the Unix epoch.
const GO_ZERO_MICROS: i64 = -62_135_596_800_000_000;

/// models.DMUploadDigest.
#[derive(Debug, Clone, Default)]
pub struct Digest {
    pub filename: String,
    pub size: i64,
    pub mime: String,
    pub sha256: String,
}

impl Digest {
    pub fn to_json(&self) -> String {
        Obj::new()
            .str("filename", &self.filename)
            .raw("size", &self.size.to_string())
            .str("mime", &self.mime)
            .str("sha256", &self.sha256)
            .finish()
    }
}

/// The part's claimed type: before any ';', trimmed, or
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

/// The client-safe text of an upload failure: a bad request's own text,
/// anything else "upload failed" (logged).
pub fn failure_text(e: &GoError) -> String {
    if e.sentinel == Sentinel::BadRequest {
        return e.message();
    }
    eprintln!("WARN dm attachment upload failed err={}", e.message());
    crate::logx::Rec::bare(
        crate::admin::applog::Level::Warn,
        "dm attachment upload failed",
    )
    .err("err", &e.message())
    .ctx()
    .forward();
    "upload failed".into()
}

/// The step of a staged write that failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StageStep {
    /// os.OpenFile with O_EXCL.
    Create,
    /// io.Copy or Sync.
    Save,
}

/// The staged file's exclusive create, write, fsync and close as one unit
/// on the blocking pool: std::fs reports a failed write (a tokio File only
/// buffers it), and a request dropped while this runs cannot leave a file
/// half-written. Errors carry Go's texts.
async fn write_staged(dest: std::path::PathBuf, data: Vec<u8>) -> DmsResult<()> {
    let job = tokio::task::spawn_blocking(move || {
        stage_blocking(&dest, |f| f.write_all(&data).and_then(|()| f.sync_all()))
    });
    let done = match job.await {
        Ok(done) => done,
        Err(e) => Err((StageStep::Save, std::io::Error::other(e))),
    };
    done.map_err(|(step, e)| {
        let what = match step {
            StageStep::Create => "create",
            StageStep::Save => "save",
        };
        GoError::chain(
            Sentinel::Internal,
            format!("failed to {what} file: {e}", e = err_text(&e)),
        )
    })
}

/// write_staged's steps; `write` fills the new file. A file whose write
/// failed is closed and then removed (Windows refuses to remove an open
/// one); a name that could not be created is left alone.
fn stage_blocking(
    dest: &std::path::Path,
    write: impl FnOnce(&mut std::fs::File) -> std::io::Result<()>,
) -> Result<(), (StageStep, std::io::Error)> {
    let mut file = crate::gofs::private_file()
        .create_new(true)
        .open(dest)
        .map_err(|e| (StageStep::Create, e))?;
    let written = write(&mut file);
    drop(file);
    if let Err(e) = written {
        let _ = std::fs::remove_file(dest);
        return Err((StageStep::Save, e));
    }
    Ok(())
}

impl Dms {
    /// Stage: the size cap, the recorded type, the exclusive write and its
    /// digest. Errors are Go's.
    pub async fn stage(&self, part: &FilePart, encrypted: bool) -> DmsResult<(Attachment, Digest)> {
        if part.size() > self.max_upload {
            return Err(GoError::new(
                Sentinel::BadRequest,
                format!("file too large (max {}MB)", self.max_upload / (1024 * 1024)),
            ));
        }
        let mime = if encrypted {
            claimed_type(part)
        } else {
            let sniffed = sniff::normalize_mime(sniff::detect_content_type(&part.data));
            sniff::refine_mime(&sniffed, &part.filename)
        };
        let filename = sniff::sanitize_filename(&part.filename);
        let disk = format!("dmstage_{}_{filename}", crate::auth::repo::random_hex(8));
        let Some(dest) = safe_join(&self.upload_dir, &disk) else {
            return Err(GoError::new(
                Sentinel::BadRequest,
                "invalid upload destination",
            ));
        };
        write_staged(dest, part.data.clone()).await?;
        let sha: String = Sha256::digest(&part.data)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let digest = Digest {
            filename: filename.clone(),
            size: part.size(),
            mime: mime.clone(),
            sha256: sha,
        };
        Ok((
            Attachment {
                upload_index: None,
                id: String::new(),
                message_id: String::new(),
                filename,
                file_url: format!("/api/uploads/{disk}"),
                file_size: Some(part.size()),
                mime_type: Some(mime),
                created_at: GO_ZERO_MICROS,
            },
            digest,
        ))
    }

    /// Discard: removes a staged file unless a dm_attachments row names it.
    pub async fn discard(&self, a: &Attachment) {
        let read =
            sqlx::query_scalar::<_, i32>("SELECT 1 FROM dm_attachments WHERE file_url=$1 LIMIT 1")
                .bind(&a.file_url)
                .fetch_optional(&self.pool);
        let limit = std::time::Duration::from_secs(5);
        let referenced = crate::db::within(limit, sqlx::Error::PoolTimedOut, read).await;
        if !matches!(referenced, Ok(None)) {
            return;
        }
        let name = a
            .file_url
            .strip_prefix("/api/uploads/")
            .unwrap_or(&a.file_url);
        if let Some(dest) = safe_join(&self.upload_dir, name) {
            let _ = tokio::fs::remove_file(dest).await;
        }
    }

    /// Upload: Stage, then CreateAttachment on its own transaction. A failed
    /// insert leaves the staged file to the aged cleanup, as Go does.
    pub async fn upload(
        &self,
        message: &str,
        part: &FilePart,
        encrypted: bool,
    ) -> DmsResult<Attachment> {
        let (mut a, _) = self.stage(part, encrypted).await?;
        a.message_id = message.to_string();
        let mut c = self.conn().await?;
        let result: Result<(), Fail> = async {
            let mut tx = sqlx::Connection::begin(&mut *c).await?;
            create_attachment(&mut tx, &mut a).await?;
            tx.commit().await?;
            Ok(())
        }
        .await;
        match result {
            Ok(()) => Ok(a),
            Err(Fail::Go(g)) => Err(g),
            Err(Fail::Db(e)) => Err(internal("failed to create DM attachment", e)),
        }
    }
}

/// sqliteDMRepo.CreateAttachment inside the caller's transaction: the game
/// message check, the encrypted-game payload rule, the insert and the
/// created_at read-back.
pub async fn create_attachment(db: &mut PgConnection, a: &mut Attachment) -> Result<(), Fail> {
    game_mutation_guard(db, &a.message_id, None).await?;
    let encrypted_game: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM dm_messages m JOIN application_game_identities g ON g.bot_user_id=m.user_id \
         JOIN dm_channels c ON c.id=m.dm_channel_id WHERE m.id=$1 AND c.e2ee_enabled=1)",
    )
    .bind(&a.message_id)
    .fetch_one(&mut *db)
    .await?;
    if encrypted_game {
        let version: i64 =
            sqlx::query_scalar("SELECT encryption_version::bigint FROM dm_messages WHERE id=$1")
                .bind(&a.message_id)
                .fetch_one(&mut *db)
                .await?;
        if version != 1 || a.mime_type.as_deref() != Some("application/octet-stream") {
            return Err(Fail::Go(GoError::new(
                Sentinel::BadRequest,
                "encrypted game attachments require encrypted message metadata and opaque MIME type",
            )));
        }
    }
    a.id = crate::auth::repo::random_hex(8);
    sqlx::query(
        "INSERT INTO dm_attachments (id, dm_message_id, filename, file_url, file_size, mime_type, upload_index) \
         VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(&a.id)
    .bind(&a.message_id)
    .bind(&a.filename)
    .bind(&a.file_url)
    .bind(a.file_size)
    .bind(&a.mime_type)
    .bind(a.upload_index)
    .execute(&mut *db)
    .await
    .map_err(|e| Fail::Db(format!("failed to create DM attachment: {e}", e = err_text(&e))))?;
    if let Ok(Some(t)) = sqlx::query_scalar::<_, Option<i64>>(concat!(
        "SELECT ",
        crate::epoch_micros!("created_at"),
        " FROM dm_attachments WHERE id=$1"
    ))
    .bind(&a.id)
    .fetch_one(&mut *db)
    .await
    {
        a.created_at = t;
    }
    Ok(())
}

/// json.Marshal of the manifest list.
pub fn manifest_json(manifest: &[Digest]) -> String {
    let items: Vec<String> = manifest.iter().map(Digest::to_json).collect();
    format!("[{}]", items.join(","))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "hichat-dmstage-{}",
            crate::auth::repo::random_hex(8)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn count(dir: &std::path::Path) -> usize {
        std::fs::read_dir(dir).unwrap().count()
    }

    #[tokio::test]
    async fn staged_write_reports_a_file_it_cannot_create() {
        let dir = scratch();
        let dest = dir.join("dmstage_00_a.txt");
        write_staged(dest.clone(), b"first".to_vec()).await.unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"first");
        #[cfg(unix)]
        assert_eq!(crate::gofs::mode_of(&dest), 0o600);

        // O_EXCL: the name exists, so nothing is written and the file that
        // owns the name is neither changed nor removed.
        let e = write_staged(dest.clone(), b"second".to_vec())
            .await
            .unwrap_err();
        assert_eq!(e.sentinel, Sentinel::Internal);
        assert!(e.message().starts_with("failed to create file: "), "{e:?}");
        assert_eq!(std::fs::read(&dest).unwrap(), b"first");

        // The upload directory is gone.
        let e = write_staged(dir.join("gone").join("dmstage_00_b.txt"), b"x".to_vec())
            .await
            .unwrap_err();
        assert!(e.message().starts_with("failed to create file: "), "{e:?}");
        assert_eq!(count(&dir), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_write_is_reported_and_its_file_removed() {
        let dir = scratch();
        let dest = dir.join("dmstage_00_c.bin");
        let (step, e) = stage_blocking(&dest, |f| {
            f.write_all(b"half")?;
            Err(std::io::Error::other("no space left on device"))
        })
        .unwrap_err();
        assert_eq!(step, StageStep::Save);
        assert_eq!(err_text(&e), "no space left on device");
        assert_eq!(count(&dir), 0);

        // A failed fsync counts as a failed write, as Go's Sync does.
        let (step, _) = stage_blocking(&dest, |f| {
            f.write_all(b"whole")
                .and_then(|()| Err(std::io::Error::other("sync")))
        })
        .unwrap_err();
        assert_eq!(step, StageStep::Save);
        assert_eq!(count(&dir), 0);

        stage_blocking(&dest, |f| f.write_all(b"whole")).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"whole");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
