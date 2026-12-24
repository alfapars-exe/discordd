//! Personal data export (handlers/data_export.go, repository/sqlite_data_export.go
//! on PostgreSQL): one JSON document per user, replaced by each request and
//! kept for 24 hours. A job with attachments is handed to the archive worker
//! (archive.rs), which builds the ZIP that DownloadAttachments serves.
use crate::logx::err_text;

pub mod archive;
pub mod handlers;
pub(crate) mod pgcancel;

use crate::gojson::{Value, field_index, go_int, parse_document};
use crate::goresp::{GoError, Sentinel, json_string};
use crate::gotime::{ZERO_TIME, now_nanos, rfc3339_nano, rfc3339_nanos};
use sqlx::postgres::PgRow;
use sqlx::{Column, PgPool, Row, TypeInfo, ValueRef};
use std::collections::BTreeMap;

/// maxDataExportBytes.
const MAX_EXPORT_BYTES: usize = 50 << 20;

/// A JSON value as encoding/json writes the export document: objects are
/// Go maps (sorted keys).
#[derive(Debug, Clone)]
pub enum J {
    Null,
    /// An encoded scalar (number, string, bool).
    Raw(String),
    Arr(Vec<J>),
    Obj(BTreeMap<String, J>),
}

impl J {
    fn str(s: &str) -> J {
        J::Raw(json_string(s))
    }
    fn opt_str(s: Option<&str>) -> J {
        s.map_or(J::Null, J::str)
    }
    fn int(n: impl std::fmt::Display) -> J {
        J::Raw(n.to_string())
    }
    fn time(micros: Option<i64>) -> J {
        micros.map_or(J::Null, |m| J::str(&rfc3339_nano(m)))
    }
    /// json.MarshalIndent(v, "", "  ").
    fn indent(&self, out: &mut String, depth: usize) {
        let pad = |out: &mut String, d: usize| {
            out.push('\n');
            for _ in 0..d {
                out.push_str("  ");
            }
        };
        match self {
            J::Null => out.push_str("null"),
            J::Raw(s) => out.push_str(s),
            J::Arr(items) if items.is_empty() => out.push_str("[]"),
            J::Obj(map) if map.is_empty() => out.push_str("{}"),
            J::Arr(items) => {
                out.push('[');
                for (i, v) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    pad(out, depth + 1);
                    v.indent(out, depth + 1);
                }
                pad(out, depth);
                out.push(']');
            }
            J::Obj(map) => {
                out.push('{');
                for (i, (k, v)) in map.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    pad(out, depth + 1);
                    out.push_str(&json_string(k));
                    out.push_str(": ");
                    v.indent(out, depth + 1);
                }
                pad(out, depth);
                out.push('}');
            }
        }
    }
}

/// The sections, in Go's order, with PostgreSQL placeholders.
const SECTIONS: &[(&str, &str)] = &[
    (
        "preferences",
        "SELECT data, updated_at FROM user_preferences WHERE user_id=$1",
    ),
    (
        "game_application_grants",
        "SELECT bot_user_id AS application_id, messaging_enabled, revision, authorized_at, updated_at, revoked_at FROM application_game_grants WHERE user_id=$1 ORDER BY bot_user_id",
    ),
    (
        "server_memberships",
        "SELECT server_id, joined_at FROM server_members WHERE user_id=$1",
    ),
    (
        "direct_message_memberships",
        "SELECT id AS dm_channel_id,user1_id,user2_id,e2ee_enabled,status,initiated_by,created_at,last_message_at FROM dm_channels WHERE $1 IN (user1_id,user2_id) ORDER BY created_at,id",
    ),
    (
        "group_memberships",
        "SELECT g.id AS group_id,g.name,g.icon_url,g.owner_id,g.key_epoch,g.created_at,g.updated_at,m.joined_at,m.is_muted,m.settings_revision FROM group_dm_members m JOIN group_dm_channels g ON g.id=m.group_id WHERE m.user_id=$1 ORDER BY m.joined_at,g.id",
    ),
    (
        "channel_attachments",
        "SELECT a.id,a.message_id,m.channel_id,a.filename,a.file_url,a.file_size,a.mime_type,a.created_at,m.encryption_version FROM attachments a JOIN messages m ON m.id=a.message_id WHERE m.user_id=$1 ORDER BY a.created_at,a.id",
    ),
    (
        "direct_message_attachments",
        "SELECT a.id,a.dm_message_id,m.dm_channel_id,a.filename,a.file_url,a.file_size,a.mime_type,a.created_at,m.encryption_version FROM dm_attachments a JOIN dm_messages m ON m.id=a.dm_message_id WHERE m.user_id=$1 ORDER BY a.created_at,a.id",
    ),
    (
        "group_attachments",
        "SELECT a.id,a.group_message_id,m.group_id,a.filename,a.file_url,a.file_size,a.mime_type,a.file_key_index,a.created_at,m.encryption_version FROM group_dm_attachments a JOIN group_dm_messages m ON m.id=a.group_message_id WHERE m.user_id=$1 ORDER BY a.created_at,a.id",
    ),
    (
        "authored_server_events",
        "SELECT id, server_id, name, description, starts_at, ends_at, channel_id, status, version, created_at, updated_at FROM server_events WHERE creator_id=$1 ORDER BY created_at, id",
    ),
    (
        "server_event_rsvps",
        "SELECT event_id, interested_at, updated_at FROM server_event_rsvps WHERE user_id=$1 ORDER BY interested_at, event_id",
    ),
    (
        "server_event_deliveries",
        "SELECT event_id, starts_at, delivered_at FROM server_event_deliveries WHERE user_id=$1 ORDER BY delivered_at, event_id, starts_at",
    ),
    (
        "friendship_anniversary_decisions",
        "SELECT friendship_id, anniversary_year, decided_at FROM friendship_anniversary_deliveries WHERE recipient_id=$1 ORDER BY decided_at, friendship_id, anniversary_year",
    ),
    (
        "stream_notification_decisions",
        "SELECT publication_id, decided_at FROM stream_start_deliveries WHERE recipient_id=$1 ORDER BY decided_at, publication_id",
    ),
    (
        "friendships",
        "SELECT id, user_id, friend_id, status, created_at, updated_at, accepted_at FROM friendships WHERE user_id=$1 OR friend_id=$2",
    ),
    (
        "channel_messages",
        "SELECT id, channel_id, content, edited_at, created_at, reply_to_id, encryption_version, ciphertext, sender_device_id, e2ee_metadata FROM messages WHERE user_id=$1 ORDER BY created_at",
    ),
    (
        "direct_messages",
        "SELECT id, dm_channel_id, content, edited_at, created_at, reply_to_id, encryption_version, ciphertext, sender_device_id, e2ee_metadata, application_id, CAST(source_sequence AS TEXT) AS source_sequence FROM dm_messages WHERE user_id=$1 ORDER BY created_at",
    ),
    (
        "group_messages",
        "SELECT id, group_id, content, edited_at, created_at, reply_to_id, encryption_version, ciphertext, sender_device_id, e2ee_metadata, key_epoch, CAST(source_sequence AS TEXT) AS source_sequence FROM group_dm_messages WHERE user_id=$1 ORDER BY group_id, group_dm_messages.source_sequence",
    ),
    (
        "notifications",
        "SELECT id, kind, actor_id, server_id, channel_id, message_id, dm_channel_id, group_dm_channel_id, payload, read_at, created_at FROM notifications WHERE user_id=$1 ORDER BY created_at",
    ),
    (
        "saved_messages",
        "SELECT id, message_id, dm_message_id, note, created_at FROM saved_messages WHERE user_id=$1 ORDER BY created_at",
    ),
    (
        "spam_decisions",
        "SELECT source_kind, channel_id, message_id, revision, reasons, status, created_at, updated_at FROM spam_inbox WHERE user_id=$1 ORDER BY created_at, source_kind, message_id",
    ),
    (
        "private_media_labels",
        "SELECT source_kind, channel_id, message_id, revision, fingerprint, label, updated_at FROM private_media_labels WHERE user_id=$1 ORDER BY updated_at, source_kind, message_id, fingerprint",
    ),
    (
        "own_music_operations",
        "SELECT channel_id, request_id, session_id, expected_revision, created_at FROM music_operation_receipts WHERE actor_id=$1 ORDER BY created_at, channel_id, request_id",
    ),
    (
        "private_notes",
        "SELECT target_user_id, note, updated_at FROM user_notes WHERE owner_user_id=$1 ORDER BY updated_at",
    ),
];

/// 2000-01-01 in Unix microseconds: the PostgreSQL timestamp epoch.
const PG_EPOCH_MICROS: i64 = 946_684_800_000_000;

/// One cell as database/sql with pgx scans it into `any`: text as string,
/// integers as int64, timestamptz as a UTC time.Time.
#[derive(Debug, Clone)]
enum Cell {
    Null,
    Str(String),
    Int(i64),
    Time(i64),
}

impl Cell {
    fn json(&self) -> J {
        match self {
            Cell::Null => J::Null,
            Cell::Str(s) => J::str(s),
            Cell::Int(n) => J::int(n),
            Cell::Time(m) => J::str(&rfc3339_nano(*m)),
        }
    }
}

fn cells(row: &PgRow) -> Result<BTreeMap<String, Cell>, String> {
    let mut out = BTreeMap::new();
    for (i, col) in row.columns().iter().enumerate() {
        let raw = row.try_get_raw(i).map_err(|e| err_text(&e))?;
        let cell = if raw.is_null() {
            Cell::Null
        } else {
            match col.type_info().name() {
                "TEXT" | "VARCHAR" | "NAME" | "BPCHAR" => {
                    Cell::Str(row.try_get::<String, _>(i).map_err(|e| err_text(&e))?)
                }
                "INT8" => Cell::Int(row.try_get::<i64, _>(i).map_err(|e| err_text(&e))?),
                "INT4" => Cell::Int(row.try_get::<i32, _>(i).map_err(|e| err_text(&e))? as i64),
                "INT2" => Cell::Int(row.try_get::<i16, _>(i).map_err(|e| err_text(&e))? as i64),
                "TIMESTAMPTZ" => {
                    let bytes = raw.as_bytes().map_err(|e| err_text(&e))?;
                    let b: [u8; 8] = bytes.try_into().map_err(|_| "timestamptz width")?;
                    Cell::Time(i64::from_be_bytes(b) + PG_EPOCH_MICROS)
                }
                other => return Err(format!("unexpected column type {other}")),
            }
        };
        out.insert(col.name().to_string(), cell);
    }
    Ok(out)
}

/// exportAttachment, encoded as json.Marshal writes it (struct order).
fn attachment_json(section: &str, row: &BTreeMap<String, Cell>) -> Result<String, String> {
    let s = |k: &str| match row.get(k) {
        Some(Cell::Str(v)) => Ok(v.clone()),
        _ => Err(format!("missing {k}")),
    };
    let (message_key, conversation_key) = match section {
        "direct_message_attachments" => ("dm_message_id", "dm_channel_id"),
        "group_attachments" => ("group_message_id", "group_id"),
        _ => ("message_id", "channel_id"),
    };
    let id = s("id")?;
    let message = s(message_key)?;
    let conversation = s(conversation_key)?;
    let filename = s("filename")?;
    let url = s("file_url")?;
    let version = match row.get("encryption_version") {
        Some(Cell::Int(n)) => *n,
        _ => return Err("invalid encryption version".into()),
    };
    let opt_int = |k: &str| match row.get(k) {
        Some(Cell::Int(n)) => n.to_string(),
        _ => "null".into(),
    };
    let mime = match row.get("mime_type") {
        Some(Cell::Str(v)) => json_string(v),
        _ => "null".into(),
    };
    let created = match row.get("created_at") {
        Some(c) => {
            let mut s = String::new();
            c.json().indent(&mut s, 0);
            s
        }
        None => "null".into(),
    };
    let mut out = format!(
        "{{\"id\":{},\"section\":{},\"message_id\":{},\"conversation_id\":{},\"filename\":{},\"file_url\":{},\"file_size\":{},\"mime_type\":{mime},\"created_at\":{created},\"encryption_version\":{version}",
        json_string(&id),
        json_string(section),
        json_string(&message),
        json_string(&conversation),
        json_string(&filename),
        json_string(&url),
        opt_int("file_size"),
    );
    if section == "group_attachments"
        && let Some(Cell::Int(n)) = row.get("file_key_index")
    {
        out.push_str(&format!(",\"file_key_index\":{n}"));
    }
    out.push('}');
    Ok(out)
}

/// json.Unmarshal of a music queue into []models.MusicTrack: None for an
/// error, the tracks (requester, encoded track) otherwise.
fn music_tracks(raw: &str) -> Option<Vec<(String, J)>> {
    let doc = parse_document(raw.as_bytes())?;
    let items = match doc {
        Value::Null => return Some(Vec::new()),
        Value::Array(items) => items,
        _ => return None,
    };
    const NAMES: [&str; 9] = [
        "queue_item_id",
        "video_id",
        "title",
        "artist",
        "thumbnail",
        "duration_seconds",
        "url",
        "requested_by_user_id",
        "requested_by_name",
    ];
    let mut out = Vec::new();
    for item in items {
        let mut strs: [String; 9] = Default::default();
        let mut duration = 0i64;
        match item {
            Value::Null => {}
            Value::Object(fields) => {
                for (k, v) in fields {
                    let Some(i) = field_index(&NAMES, &k) else {
                        continue;
                    };
                    match (i, v) {
                        (_, Value::Null) => {}
                        (5, Value::Num(n)) => duration = go_int(&n)?,
                        (5, _) => return None,
                        (_, Value::Str(s)) => strs[i] = s,
                        _ => return None,
                    }
                }
            }
            _ => return None,
        }
        let mut track = BTreeMap::new();
        for (i, name) in NAMES.iter().enumerate() {
            if i == 5 {
                track.insert(name.to_string(), J::int(duration));
            } else {
                track.insert(name.to_string(), J::str(&strs[i]));
            }
        }
        out.push((strs[7].clone(), J::Obj(track)));
    }
    Some(out)
}

pub struct Exports {
    pub(crate) pool: PgPool,
    upload_dir: String,
    archive_dir: String,
}

pub enum CreateError {
    Go(GoError),
    Internal(String),
}

impl From<sqlx::Error> for CreateError {
    fn from(e: sqlx::Error) -> Self {
        CreateError::Internal(err_text(&e))
    }
}

const LIVE_USER: &str = "EXISTS(SELECT 1 FROM users u WHERE u.id=data_exports.user_id AND u.is_bot=0 AND u.deleted_at IS NULL AND u.is_platform_banned=0 AND NOT EXISTS(SELECT 1 FROM account_lifecycle l WHERE l.user_id=u.id AND l.disabled_at IS NOT NULL))";

impl Exports {
    pub fn new(pool: PgPool) -> Exports {
        let archive_dir = archive_dir_from_env();
        let upload_dir = crate::uploads::upload_dir_from_env();
        archive::install(pool.clone(), &upload_dir, &archive_dir);
        Exports {
            pool,
            upload_dir,
            archive_dir,
        }
    }

    /// sqliteDataExportRepo.Create.
    pub async fn create(&self, user: &crate::auth::user::User) -> Result<String, CreateError> {
        if user.id.is_empty() || user.is_bot {
            return Err(CreateError::Go(GoError::bare(Sentinel::Unauthorized)));
        }
        let mut doc = BTreeMap::new();
        doc.insert("format".into(), J::str("hichat-personal-data-v1"));
        doc.insert("exported_at".into(), J::str(&rfc3339_nanos(now_nanos())));
        let mut account = BTreeMap::new();
        for (k, v) in [
            ("id", J::str(&user.id)),
            ("username", J::str(&user.username)),
            ("display_name", J::opt_str(user.display_name.as_deref())),
            ("email", J::opt_str(user.email.as_deref())),
            ("language", J::str(&user.language)),
            (
                "created_at",
                user.created_at
                    .map_or(J::str(ZERO_TIME), |m| J::time(Some(m))),
            ),
            ("avatar_url", J::opt_str(user.avatar_url.as_deref())),
            (
                "avatar_animated_url",
                J::opt_str(user.avatar_animated_url.as_deref()),
            ),
            ("banner_url", J::opt_str(user.banner_url.as_deref())),
            (
                "banner_animated_url",
                J::opt_str(user.banner_animated_url.as_deref()),
            ),
            ("wallpaper_url", J::opt_str(user.wallpaper_url.as_deref())),
            ("bio", J::opt_str(user.bio.as_deref())),
            ("pronouns", J::opt_str(user.pronouns.as_deref())),
            ("accent_color", J::opt_str(user.accent_color.as_deref())),
            ("custom_status", J::opt_str(user.custom_status.as_deref())),
            ("status", J::str(&user.status)),
            ("pref_status", J::str(&user.pref_status)),
            ("dm_privacy", J::str(&user.dm_privacy)),
            ("last_seen_at", J::time(user.last_seen_at)),
        ] {
            account.insert(k.to_string(), v);
        }
        doc.insert("account".into(), J::Obj(account));
        let mut attachments: Vec<String> = Vec::new();
        for (name, sql) in SECTIONS {
            let mut q = sqlx::query(sqlx::AssertSqlSafe(*sql)).bind(&user.id);
            if *name == "friendships" {
                q = q.bind(&user.id);
            }
            let rows = q.fetch_all(&self.pool).await.map_err(|e| {
                CreateError::Internal(format!("export {name}: {e}", e = err_text(&e)))
            })?;
            let mut items = Vec::new();
            for row in &rows {
                let mut map = cells(row).map_err(|e| {
                    CreateError::Internal(format!("export {name}: {e}", e = err_text(&e)))
                })?;
                if name.ends_with("_attachments") {
                    attachments.push(attachment_json(name, &map).map_err(|e| {
                        CreateError::Internal(format!("export {name}: {e}", e = err_text(&e)))
                    })?);
                    map.remove("encryption_version");
                }
                items.push(J::Obj(
                    map.into_iter().map(|(k, v)| (k, v.json())).collect(),
                ));
            }
            doc.insert(name.to_string(), J::Arr(items));
        }
        doc.insert(
            "own_music_queue_items".into(),
            J::Arr(self.music_items(&user.id).await?),
        );
        let mut payload = String::new();
        J::Obj(doc).indent(&mut payload, 0);
        if payload.len() > MAX_EXPORT_BYTES {
            return Err(CreateError::Go(GoError::chain(
                Sentinel::BadRequest,
                "data export too large: bad request",
            )));
        }
        let attachment_payload = if attachments.is_empty() {
            "null".to_string()
        } else {
            format!("[{}]", attachments.join(","))
        };
        let id = crate::auth::repo::random_hex(24);
        let attachment_status = if attachments.is_empty() {
            "none"
        } else if self.upload_dir.is_empty() || self.archive_dir.is_empty() {
            "not_configured"
        } else {
            "pending"
        };
        // time.Now().UTC().Add(24h).Truncate(time.Second), bound as a time.
        let expires = ((now_nanos() / 1_000_000_000) as i64 + 86_400) * 1_000_000;
        let mut tx = self.pool.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock(7341982002)")
            .execute(&mut *tx)
            .await?;
        let live: Option<i64> = sqlx::query_scalar(
            "SELECT u.token_version FROM users u WHERE u.id=$1 AND u.is_bot=0 AND u.deleted_at IS NULL AND u.is_platform_banned=0 \
             AND NOT EXISTS(SELECT 1 FROM account_lifecycle l WHERE l.user_id=u.id AND l.disabled_at IS NOT NULL) FOR UPDATE",
        )
        .bind(&user.id)
        .fetch_optional(&mut *tx)
        .await?;
        if live != Some(user.token_version) {
            return Err(CreateError::Go(GoError::bare(Sentinel::Unauthorized)));
        }
        let superseded: Option<String> =
            sqlx::query_scalar("SELECT id FROM data_exports WHERE user_id=$1")
                .bind(&user.id)
                .fetch_optional(&mut *tx)
                .await?;
        sqlx::query(
            "INSERT INTO data_exports(id,user_id,status,payload,expires_at,attachment_status,attachment_error,attachment_payload) \
             VALUES($1,$2,'ready',$3,to_timestamp($4::float8/1000000),$5,NULL,$6) \
             ON CONFLICT(user_id) DO UPDATE SET id=excluded.id,status='ready',payload=excluded.payload,error_code=NULL,created_at=CURRENT_TIMESTAMP,expires_at=excluded.expires_at,attachment_status=excluded.attachment_status,attachment_error=NULL,attachment_payload=excluded.attachment_payload",
        )
        .bind(&id)
        .bind(&user.id)
        .bind(&payload)
        .bind(expires)
        .bind(attachment_status)
        .bind(&attachment_payload)
        .execute(&mut *tx)
        .await?;
        let job = self.get_with(&mut tx, &user.id, &id).await?;
        tx.commit().await?;
        if let Some(old) = superseded
            && old != id
        {
            self.cleanup_superseded(&old).await;
        }
        if attachment_status == "pending"
            && let Some(worker) = archive::installed()
        {
            worker.kick();
        }
        Ok(job)
    }

    async fn music_items(&self, owner: &str) -> Result<Vec<J>, CreateError> {
        let rows = sqlx::query(
            "SELECT s.channel_id,s.server_id,s.queue_json,s.repeat_mode,s.revision,COALESCE(h.session_id,'') FROM music_sessions s LEFT JOIN music_control_heads h ON h.channel_id=s.channel_id ORDER BY s.channel_id",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|e| CreateError::Internal(format!("export music queues: {e}", e = err_text(&e))))?;
        let mut items = Vec::new();
        for r in &rows {
            let channel: String = r.try_get(0)?;
            let server: String = r.try_get(1)?;
            let raw: String = r.try_get(2)?;
            let repeat: String = r.try_get(3)?;
            let revision: i64 = r.try_get(4)?;
            let session: String = r.try_get(5)?;
            if revision < 0 {
                return Err(CreateError::Internal("negative revision".into()));
            }
            let tracks = music_tracks(&raw).ok_or_else(|| {
                CreateError::Internal(format!("export music queue {channel}: json"))
            })?;
            for (index, (requester, track)) in tracks.into_iter().enumerate() {
                if requester != owner {
                    continue;
                }
                let mut m = BTreeMap::new();
                m.insert("channel_id".to_string(), J::str(&channel));
                m.insert("server_id".to_string(), J::str(&server));
                m.insert("session_id".to_string(), J::str(&session));
                m.insert("revision".to_string(), J::int(revision));
                m.insert("repeat_mode".to_string(), J::str(&repeat));
                m.insert("queue_index".to_string(), J::int(index));
                m.insert("track".to_string(), track);
                items.push(J::Obj(m));
            }
        }
        Ok(items)
    }

    /// cleanupSupersededArchive.
    async fn cleanup_superseded(&self, id: &str) {
        let mut sess = pgcancel::Session::new(&self.pool);
        let work = async {
            let mut tx = sqlx::Connection::begin(sess.conn().await?).await?;
            sqlx::query(
                "UPDATE data_export_archive_budget SET reserved_bytes=reserved_bytes WHERE id=1",
            )
            .execute(&mut *tx)
            .await?;
            sqlx::query("UPDATE data_export_archive_reservations SET state='abandoned',lease_until=NULL WHERE job_id=$1 AND state='ready'")
                .bind(id)
                .execute(&mut *tx)
                .await?;
            tx.commit().await
        };
        // Five seconds; a statement still waiting then is cancelled, as
        // pgx cancels it when cleanupCtx ends.
        let done = tokio::time::timeout(std::time::Duration::from_secs(5), work)
            .await
            .ok();
        pgcancel::settle(done, sess);
    }

    /// sqliteDataExportRepo.Get, on `conn`.
    async fn get_with(
        &self,
        conn: &mut sqlx::PgConnection,
        user: &str,
        id: &str,
    ) -> Result<String, CreateError> {
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT id,status,error_code,{},{},attachment_status,attachment_error FROM data_exports WHERE id=$1 AND user_id=$2 AND expires_at>CURRENT_TIMESTAMP AND {LIVE_USER}",
            crate::epoch_micros!("created_at"),
            crate::epoch_micros!("expires_at")
        )))
        .bind(id)
        .bind(user)
        .fetch_optional(&mut *conn)
        .await?;
        let Some(row) = row else {
            return Err(CreateError::Go(GoError::bare(Sentinel::NotFound)));
        };
        let error_code: Option<String> = row.try_get(2)?;
        let created: i64 = row.try_get(3)?;
        let expires: i64 = row.try_get(4)?;
        let status: String = row.try_get(5)?;
        let mut attachment_error: Option<String> = row.try_get(6)?;
        let mut ready = false;
        if status == "ready" {
            match self.archive_file(conn, user, id).await? {
                Some(_) => ready = true,
                None => attachment_error = Some("archive_file_unavailable".into()),
            }
        }
        let mut o = crate::goresp::Obj::new()
            .str("id", &row.try_get::<String, _>(0)?)
            .str("status", &row.try_get::<String, _>(1)?);
        if let Some(c) = &error_code {
            o = o.str("error_code", c);
        }
        o = o
            .str("created_at", &rfc3339_nano(created))
            .str("expires_at", &rfc3339_nano(expires))
            .bool("attachments_ready", ready)
            .str("attachments_status", &status);
        if let Some(e) = &attachment_error {
            o = o.str("attachments_error", e);
        }
        Ok(o.finish())
    }

    pub async fn get(&self, user: &str, id: &str) -> Result<String, CreateError> {
        let mut conn = self.pool.acquire().await?;
        self.get_with(&mut conn, user, id).await
    }

    /// sqliteDataExportRepo.Download.
    pub async fn download(&self, user: &str, id: &str) -> Result<String, CreateError> {
        let payload: Option<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT payload FROM data_exports WHERE id=$1 AND user_id=$2 AND status='ready' AND expires_at>CURRENT_TIMESTAMP AND {LIVE_USER}"
        )))
        .bind(id)
        .bind(user)
        .fetch_optional(&self.pool)
        .await?;
        payload.ok_or(CreateError::Go(GoError::bare(Sentinel::NotFound)))
    }

    /// DownloadAttachments' lookup and openArchive: the archive path when a
    /// ready archive file is there.
    async fn archive_file(
        &self,
        conn: &mut sqlx::PgConnection,
        user: &str,
        id: &str,
    ) -> Result<Option<std::path::PathBuf>, CreateError> {
        let row: Option<(String, Option<String>)> = sqlx::query_as(
            "SELECT e.id,r.lease_owner FROM data_exports e JOIN data_export_archive_reservations r ON r.job_id=e.id AND r.user_id=e.user_id AND r.state='ready' \
             WHERE e.id=$1 AND e.user_id=$2 AND e.status='ready' AND e.attachment_status='ready' AND e.expires_at>CURRENT_TIMESTAMP \
             AND EXISTS(SELECT 1 FROM users u WHERE u.id=e.user_id AND u.is_bot=0 AND u.deleted_at IS NULL AND u.is_platform_banned=0 AND NOT EXISTS(SELECT 1 FROM account_lifecycle l WHERE l.user_id=u.id AND l.disabled_at IS NOT NULL))",
        )
        .bind(id)
        .bind(user)
        .fetch_optional(&mut *conn)
        .await?;
        let Some((stored, generation)) = row else {
            return Ok(None);
        };
        let Some(generation) = generation else {
            return Err(CreateError::Internal(
                "converting NULL to string is unsupported".into(),
            ));
        };
        let valid =
            |s: &str| s.len() == 48 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        if !valid(&stored) || !valid(&generation) || self.archive_dir.is_empty() {
            return Ok(None);
        }
        let path =
            std::path::Path::new(&self.archive_dir).join(format!("{stored}-{generation}.zip"));
        match tokio::fs::symlink_metadata(&path).await {
            Ok(m) if m.file_type().is_file() => Ok(Some(path)),
            _ => Ok(None),
        }
    }

    pub async fn attachments(
        &self,
        user: &str,
        id: &str,
    ) -> Result<std::path::PathBuf, CreateError> {
        let mut conn = self.pool.acquire().await?;
        self.archive_file(&mut conn, user, id)
            .await?
            .ok_or(CreateError::Go(GoError::bare(Sentinel::NotFound)))
    }
}

/// cfg.DataExport.Dir (getEnv: an empty value counts as set; the boot check
/// refuses it).
pub fn archive_dir_from_env() -> String {
    std::env::var("DATA_EXPORT_DIR").unwrap_or_else(|_| "./data/exports".into())
}

/// PurgeExpired (archive lease recovery, the expired rows, stale archive
/// files), then StartPendingArchives whatever became of it, as Go's startup
/// (main.go:190-195) and hourly sweep (maintenance.go:184-191) run them back
/// to back. `deadline` is the caller's context: none at the start, the
/// sweep's minute in the sweep. Each outcome is the caller's to log.
pub async fn purge_expired(
    pool: &PgPool,
    deadline: Option<tokio::time::Instant>,
) -> (Result<(), String>, Result<(), String>) {
    // Startup purges before the domains are built: the worker is made here
    // then, from the same environment.
    let worker = archive::install(
        pool.clone(),
        &crate::uploads::upload_dir_from_env(),
        &archive_dir_from_env(),
    );
    let purged = worker.purge_expired(deadline).await;
    (purged, worker.start_pending(deadline).await)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indents_like_marshal_indent() {
        let mut m = BTreeMap::new();
        m.insert("b".to_string(), J::Arr(vec![]));
        m.insert(
            "a".to_string(),
            J::Arr(vec![J::int(1), J::Obj(BTreeMap::new())]),
        );
        m.insert("c".to_string(), J::str("<&>"));
        let mut s = String::new();
        J::Obj(m).indent(&mut s, 0);
        assert_eq!(
            s,
            "{\n  \"a\": [\n    1,\n    {}\n  ],\n  \"b\": [],\n  \"c\": \"\\u003c\\u0026\\u003e\"\n}"
        );
    }

    #[test]
    fn music_queues_decode_like_go() {
        let t =
            music_tracks(r#"[{"Requested_By_User_ID":"u","duration_seconds":5,"title":"x"},null]"#)
                .unwrap();
        assert_eq!(t.len(), 2);
        assert_eq!(t[0].0, "u");
        assert!(music_tracks(r#"[{"duration_seconds":1.5}]"#).is_none());
        assert!(music_tracks(r#"[{"title":1}]"#).is_none());
        assert_eq!(music_tracks("null").unwrap().len(), 0);
        assert!(music_tracks("{}").is_none());
    }
}
