//! services/dm_upload_service.go: DM files are staged as
//! `dmstage_{16 hex}_{name}` before their dm_attachments row exists (the
//! idempotent send commits the rows with the message; the legacy send adds
//! them after it), and a staged file is only discarded while no row names it.
//! The startup cleanup (cleanup.rs) reconciles what a lost commit leaves.

use super::repo::game_mutation_guard;
use super::{Attachment, Dms, DmsResult, Fail, internal};
use crate::goresp::{GoError, Obj, Sentinel};
use crate::uploads::multipart::FilePart;
use crate::uploads::{safe_join, sniff};
use sha2::{Digest as _, Sha256};
use sqlx::PgConnection;
use tokio::io::AsyncWriteExt;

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
        let mut file = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&dest)
            .await
            .map_err(|e| {
                GoError::chain(Sentinel::Internal, format!("failed to create file: {e}"))
            })?;
        let written = match file.write_all(&part.data).await {
            Ok(()) => file.sync_all().await,
            Err(e) => Err(e),
        };
        drop(file);
        if let Err(e) = written {
            let _ = tokio::fs::remove_file(&dest).await;
            return Err(GoError::chain(
                Sentinel::Internal,
                format!("failed to save file: {e}"),
            ));
        }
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
        let Ok(mut c) = self.pool.acquire().await else {
            return;
        };
        let referenced =
            sqlx::query_scalar::<_, i32>("SELECT 1 FROM dm_attachments WHERE file_url=$1 LIMIT 1")
                .bind(&a.file_url)
                .fetch_optional(&mut *c)
                .await;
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
    .map_err(|e| Fail::Db(format!("failed to create DM attachment: {e}")))?;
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
