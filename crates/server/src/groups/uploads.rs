//! services/group_dm_upload_service.go and the attachment half of
//! sqlite_group_send.go: a group file is stored under its claimed type (the
//! bytes are ciphertext), and a tracked send's file lands only while its
//! operation is committed, in a free position below its file count.
use crate::logx::err_text;

use super::{Attachment, Groups};
use crate::goresp::{GoError, Sentinel, json_string};
use crate::uploads::multipart::FilePart;
use crate::uploads::{safe_join, sniff};
use sha2::{Digest, Sha256};
use sqlx::{Connection, PgConnection};

/// groupSendRequestHash's fingerprint of one file; None when it is over
/// the cap (the handler's "invalid send operation payload").
pub fn fingerprint(part: &FilePart, max: i64) -> Option<String> {
    if part.size() > max {
        return None;
    }
    let digest: String = Sha256::digest(&part.data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    Some(format!(
        "{{\"Filename\":{},\"Size\":{},\"ContentType\":{},\"Digest\":{}}}",
        json_string(&part.filename),
        part.size(),
        json_string(part.header_get("Content-Type")),
        json_string(&digest)
    ))
}

/// Why an attachment insert failed: the file is removed either way.
enum InsertFail {
    Go,
    Db,
}

impl From<sqlx::Error> for InsertFail {
    fn from(_: sqlx::Error) -> Self {
        InsertFail::Db
    }
}

impl Groups {
    /// groupDMUploadService.Upload. Err only says the upload failed: the
    /// handler reports every failure as "upload failed".
    pub async fn upload(
        &self,
        message: &str,
        part: &FilePart,
        index: i64,
    ) -> Result<Attachment, GoError> {
        if !(0..10).contains(&index) {
            return Err(GoError::new(Sentinel::BadRequest, "invalid file key index"));
        }
        if part.size() > self.max_upload {
            return Err(GoError::new(
                Sentinel::BadRequest,
                format!("file too large (max {}MB)", self.max_upload / (1024 * 1024)),
            ));
        }
        let claimed = part
            .header_get("Content-Type")
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_string();
        let claimed = if claimed.is_empty() {
            "application/octet-stream".to_string()
        } else {
            claimed
        };
        let safe = sniff::sanitize_filename(&part.filename);
        let disk = format!("{}_{safe}", crate::auth::repo::random_hex(8));
        let Some(path) = safe_join(&self.upload_dir, &disk) else {
            return Err(GoError::new(
                Sentinel::BadRequest,
                "invalid upload destination",
            ));
        };
        if let Err(e) = tokio::fs::write(&path, &part.data).await {
            let _ = tokio::fs::remove_file(&path).await;
            return Err(GoError::chain(
                Sentinel::Internal,
                format!("failed to save file: {e}", e = err_text(&e)),
            ));
        }
        let mut a = Attachment {
            id: crate::auth::repo::random_hex(8),
            group_message_id: message.to_string(),
            filename: safe,
            file_url: format!("/api/uploads/{disk}"),
            file_size: Some(part.size()),
            mime_type: Some(claimed),
            file_key_index: Some(index),
            created_at: None,
        };
        let inserted = match self.pool.acquire().await {
            Ok(mut c) => insert_attachment(&mut c, &mut a).await,
            Err(_) => Err(InsertFail::Db),
        };
        if inserted.is_err() {
            let _ = tokio::fs::remove_file(&path).await;
            return Err(GoError::bare(Sentinel::Internal));
        }
        Ok(a)
    }
}

const INSERT: &str = "INSERT INTO group_dm_attachments(id,group_message_id,filename,file_url,file_size,mime_type,file_key_index) VALUES($1,$2,$3,$4,$5,$6,$7)";

async fn run_insert(db: &mut PgConnection, a: &Attachment) -> Result<(), sqlx::Error> {
    sqlx::query(INSERT)
        .bind(&a.id)
        .bind(&a.group_message_id)
        .bind(&a.filename)
        .bind(&a.file_url)
        .bind(a.file_size)
        .bind(&a.mime_type)
        .bind(a.file_key_index.map(|i| i as i32))
        .execute(db)
        .await
        .map(|_| ())
}

/// CreateAttachment: insertGroupAttachment, then the created_at read-back
/// (the current time when that read fails).
async fn insert_attachment(c: &mut PgConnection, a: &mut Attachment) -> Result<(), InsertFail> {
    let tracked = sqlx::query_scalar::<_, String>(
        "SELECT message_id FROM group_dm_send_operations WHERE message_id=$1",
    )
    .bind(&a.group_message_id)
    .fetch_optional(&mut *c)
    .await?
    .is_some();
    if !tracked {
        run_insert(c, a).await?;
    } else {
        let mut tx = c.begin().await?;
        let locked = sqlx::query(
            "UPDATE group_dm_send_operations SET phase=phase WHERE message_id=$1 AND phase='committed'",
        )
        .bind(&a.group_message_id)
        .execute(&mut *tx)
        .await?;
        if locked.rows_affected() != 1 {
            return Err(InsertFail::Go);
        }
        let count: i64 = sqlx::query_scalar(
            "SELECT file_count::bigint FROM group_dm_send_operations WHERE message_id=$1",
        )
        .bind(&a.group_message_id)
        .fetch_one(&mut *tx)
        .await?;
        if a.file_key_index.is_none_or(|i| i < 0 || i >= count) {
            return Err(InsertFail::Go);
        }
        let exists: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM group_dm_attachments WHERE group_message_id=$1 AND file_key_index=$2",
        )
        .bind(&a.group_message_id)
        .bind(a.file_key_index.map(|i| i as i32))
        .fetch_one(&mut *tx)
        .await?;
        if exists != 0 {
            return Err(InsertFail::Go);
        }
        run_insert(&mut tx, a).await?;
        tx.commit().await?;
    }
    a.created_at = Some(super::service::now_micros());
    if let Ok(Some(t)) = sqlx::query_scalar::<_, Option<i64>>(concat!(
        "SELECT ",
        crate::epoch_micros!("created_at"),
        " FROM group_dm_attachments WHERE id=$1"
    ))
    .bind(&a.id)
    .fetch_one(&mut *c)
    .await
    {
        a.created_at = Some(t);
    }
    Ok(())
}
