//! Server soundboards: handlers/soundboard.go, services/soundboard_service.go
//! and repository/sqlite_soundboard.go. The play route reads the voice
//! state (voice/state.rs).

use super::{
    Media, MediaResult, form_value, internal, join_upload, parse_multipart, random_hex, sniff,
    trim_space, write_upload_file,
};
use crate::auth::handlers::{body_limit, go_atoi, read_body};
use crate::auth::validate::contains_steering_chars;
use crate::epoch_micros;
use crate::gojson::{self, Field, Kind};
use crate::goresp::{self, GoError, Obj, Sentinel};
use crate::gotime;
use crate::web::{App, Ctx, HandlerFuture};
use axum::http::StatusCode;
use sqlx::Row;
use std::sync::Arc;

const MAX_DURATION_MS: i64 = 7000;
const MAX_PER_SERVER: i64 = 50;

/// validateSoundUpload: the claimed type, then the sniffed one.
pub(super) fn validate_sound_upload(
    claimed: &str,
    data: &[u8],
    filename: &str,
) -> Result<(), GoError> {
    let base = trim_space(claimed.split(';').next().unwrap_or(""));
    if !matches!(
        base,
        "audio/mpeg"
            | "audio/ogg"
            | "audio/wav"
            | "audio/webm"
            | "audio/mp4"
            | "audio/x-m4a"
            | "audio/aac"
            | "video/mp4"
    ) {
        return Err(GoError::new(
            Sentinel::BadRequest,
            format!("audio file type not allowed: {base}"),
        ));
    }
    let sniffed = sniff::sniff(data);
    let refined = sniff::refine_mime(&sniffed, filename);
    let ext = sniff::ext_lower(filename);
    let accepted = matches!(
        refined.as_str(),
        "audio/mpeg"
            | "audio/wave"
            | "audio/aiff"
            | "audio/basic"
            | "audio/ogg"
            | "application/ogg"
            | "video/webm"
            | "video/mp4"
            | "audio/mp4"
    ) || (sniffed == "application/octet-stream"
        && matches!(
            ext.as_str(),
            "mp3" | "aac" | "m4a" | "wav" | "ogg" | "webm" | "mp4"
        ));
    if !accepted {
        return Err(GoError::new(
            Sentinel::BadRequest,
            "file contents are not audio",
        ));
    }
    Ok(())
}

const SOUND_SELECT: &str = concat!(
    "SELECT s.id, s.server_id, s.name, s.emoji, s.file_url, s.file_size, s.duration_ms, s.uploaded_by, ",
    epoch_micros!("s.created_at"),
    ", u.username, COALESCE(u.display_name, u.username) FROM soundboard_sounds s JOIN users u ON u.id = s.uploaded_by"
);

/// models.SoundboardSound as GetByID / ListByServer read it.
struct Sound {
    id: String,
    server_id: String,
    name: String,
    emoji: Option<String>,
    file_url: String,
    file_size: i64,
    duration_ms: i64,
    uploaded_by: String,
    created_micros: i64,
    username: String,
    display_name: String,
}

fn scan(row: &sqlx::postgres::PgRow) -> Result<Sound, sqlx::Error> {
    Ok(Sound {
        id: row.try_get(0)?,
        server_id: row.try_get(1)?,
        name: row.try_get(2)?,
        emoji: row.try_get(3)?,
        file_url: row.try_get(4)?,
        file_size: row.try_get(5)?,
        duration_ms: row.try_get(6)?,
        uploaded_by: row.try_get(7)?,
        created_micros: row.try_get(8)?,
        username: row.try_get(9)?,
        display_name: row.try_get(10)?,
    })
}

impl Sound {
    fn to_json(&self) -> String {
        let mut o = Obj::new()
            .str("id", &self.id)
            .str("server_id", &self.server_id)
            .str("name", &self.name)
            .opt_str("emoji", self.emoji.as_deref())
            .str("file_url", &self.file_url)
            .raw("file_size", &self.file_size.to_string())
            .raw("duration_ms", &self.duration_ms.to_string())
            .str("uploaded_by", &self.uploaded_by)
            .str("created_at", &gotime::rfc3339_nano(self.created_micros));
        if !self.username.is_empty() {
            o = o.str("uploader_username", &self.username);
        }
        if !self.display_name.is_empty() {
            o = o.str("uploader_display_name", &self.display_name);
        }
        o.finish()
    }
}

fn db(context: &'static str) -> impl Fn(sqlx::Error) -> GoError {
    move |e| internal(context, e)
}

impl Media {
    /// GetByID: "not found: sound not found" when missing.
    async fn sound(&self, id: &str) -> MediaResult<Sound> {
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "{SOUND_SELECT} WHERE s.id = $1"
        )))
        .bind(id)
        .fetch_optional(&self.pool)
        .await
        .map_err(db("get sound"))?
        .ok_or_else(|| GoError::new(Sentinel::NotFound, "sound not found"))?;
        scan(&row).map_err(db("scan sound"))
    }

    pub async fn sounds(&self, server: &str) -> MediaResult<String> {
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "{SOUND_SELECT} WHERE s.server_id = $1 ORDER BY s.name ASC"
        )))
        .bind(server)
        .fetch_all(&self.pool)
        .await
        .map_err(db("list soundboard sounds"))?;
        let mut items = Vec::with_capacity(rows.len());
        for r in &rows {
            items.push(scan(r).map_err(db("list soundboard sounds"))?.to_json());
        }
        Ok(format!("[{}]", items.join(",")))
    }

    /// soundboardService.Create after the handler's checks.
    #[allow(clippy::too_many_arguments)]
    async fn create_sound(
        &self,
        server: &str,
        user: &str,
        name: &str,
        emoji: Option<String>,
        file: &super::multipart::FilePart,
        duration_ms: i64,
    ) -> MediaResult<String> {
        if duration_ms <= 0 || duration_ms > MAX_DURATION_MS {
            return Err(GoError::new(
                Sentinel::BadRequest,
                format!("duration must be between 1 and {MAX_DURATION_MS} ms"),
            ));
        }
        let name = trim_space(name);
        if name.is_empty() {
            return Err(GoError::new(Sentinel::BadRequest, "name is required"));
        }
        if contains_steering_chars(name) {
            return Err(GoError::new(
                Sentinel::BadRequest,
                "name contains disallowed control or formatting characters",
            ));
        }
        if file.data.len() as i64 > self.max_upload {
            return Err(GoError::new(Sentinel::BadRequest, "file too large"));
        }
        validate_sound_upload(&file.content_type, &file.data, &file.filename)?;
        let count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM soundboard_sounds WHERE server_id = $1")
                .bind(server)
                .fetch_one(&self.pool)
                .await
                .map_err(db("count sounds"))?;
        if count >= MAX_PER_SERVER {
            return Err(GoError::new(
                Sentinel::BadRequest,
                format!("server has reached the maximum of {MAX_PER_SERVER} sounds"),
            ));
        }
        let disk = format!(
            "{}_{}",
            random_hex(8),
            sniff::sanitize_filename(&file.filename)
        );
        let dir = join_upload(&self.upload_dir, "soundboard");
        let Some(dest) = crate::uploads::safe_join(&dir.to_string_lossy(), &disk) else {
            return Err(GoError::new(
                Sentinel::BadRequest,
                "invalid upload destination",
            ));
        };
        write_upload_file(&dest, &file.data).await?;
        let id = uuid::Uuid::new_v4().to_string();
        let file_url = format!("/api/uploads/soundboard/{disk}");
        let now = gotime::now_nanos();
        let inserted = sqlx::query(
            "INSERT INTO soundboard_sounds (id, server_id, name, emoji, file_url, file_size, duration_ms, uploaded_by, created_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9::timestamptz)",
        )
        .bind(&id)
        .bind(server)
        .bind(name)
        .bind(&emoji)
        .bind(&file_url)
        .bind(file.data.len() as i64)
        .bind(duration_ms)
        .bind(user)
        .bind(gotime::rfc3339_nanos(now))
        .execute(&self.pool)
        .await;
        if let Err(e) = inserted {
            let _ = tokio::fs::remove_file(&dest).await;
            return Err(internal("create sound record", e));
        }
        match self.sound(&id).await {
            Ok(created) => {
                let json = created.to_json();
                to_server(server, "soundboard_sound_create", &json);
                Ok(json)
            }
            // The record exists but its read-back failed: Go answers with
            // what it inserted.
            Err(_) => Ok(Obj::new()
                .str("id", &id)
                .str("server_id", server)
                .str("name", name)
                .opt_str("emoji", emoji.as_deref())
                .str("file_url", &file_url)
                .raw("file_size", &file.data.len().to_string())
                .raw("duration_ms", &duration_ms.to_string())
                .str("uploaded_by", user)
                .str("created_at", &gotime::rfc3339_nanos(now))
                .finish()),
        }
    }

    async fn update_sound(
        &self,
        server: &str,
        id: &str,
        name: Option<String>,
        emoji: Option<String>,
    ) -> MediaResult<String> {
        let mut sound = self.sound(id).await?;
        if sound.server_id != server {
            return Err(GoError::new(Sentinel::NotFound, "sound not found"));
        }
        if let Some(name) = name {
            let name = trim_space(&name);
            if name.is_empty() {
                return Err(GoError::new(Sentinel::BadRequest, "name cannot be empty"));
            }
            if contains_steering_chars(name) {
                return Err(GoError::new(
                    Sentinel::BadRequest,
                    "name contains disallowed control or formatting characters",
                ));
            }
            sound.name = name.to_string();
        }
        if emoji.is_some() {
            sound.emoji = emoji;
        }
        sqlx::query("UPDATE soundboard_sounds SET name = $1, emoji = $2 WHERE id = $3")
            .bind(&sound.name)
            .bind(&sound.emoji)
            .bind(&sound.id)
            .execute(&self.pool)
            .await
            .map_err(db("update sound"))?;
        let updated = self.sound(id).await.unwrap_or(sound);
        let json = updated.to_json();
        to_server(&updated.server_id, "soundboard_sound_update", &json);
        Ok(json)
    }

    async fn delete_sound(&self, server: &str, id: &str) -> MediaResult<()> {
        let sound = self.sound(id).await?;
        if sound.server_id != server {
            return Err(GoError::new(Sentinel::NotFound, "sound not found"));
        }
        if !sound.file_url.is_empty() {
            let rel = sound
                .file_url
                .strip_prefix("/api/uploads/")
                .unwrap_or(&sound.file_url);
            let _ = tokio::fs::remove_file(join_upload(&self.upload_dir, rel)).await;
        }
        sqlx::query("DELETE FROM soundboard_sounds WHERE id = $1")
            .bind(id)
            .execute(&self.pool)
            .await
            .map_err(db("delete sound"))?;
        to_server(
            &sound.server_id,
            "soundboard_sound_delete",
            &Obj::new()
                .str("id", id)
                .str("server_id", &sound.server_id)
                .finish(),
        );
        Ok(())
    }
}

/// Hub.BroadcastToServer.
fn to_server(server: &str, op: &'static str, data: &str) {
    crate::hub::publish::to_server(
        server,
        crate::hub::Frame {
            op,
            data,
            ..crate::hub::Frame::default()
        },
    );
}

fn server_required() -> axum::response::Response {
    goresp::error_message(StatusCode::BAD_REQUEST, "server context required")
}

fn reply(ctx: &Ctx, status: StatusCode, r: MediaResult<String>) -> axum::response::Response {
    match r {
        Ok(json) => goresp::success(status, &json),
        Err(e) => goresp::error(&e, &ctx.request_id),
    }
}

/// GET /api/servers/{serverId}/soundboard/sounds.
pub fn list(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        if ctx.server_id.is_empty() {
            return server_required();
        }
        let r = app.media.sounds(&ctx.server_id).await;
        reply(&ctx, StatusCode::OK, r)
    })
}

/// POST /api/servers/{serverId}/soundboard/sounds.
pub fn create(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let Some(user) = ctx.user.as_ref().map(|u| u.id.clone()) else {
            return goresp::error_message(StatusCode::UNAUTHORIZED, "unauthorized");
        };
        if ctx.server_id.is_empty() {
            return server_required();
        }
        let Ok(form) = parse_multipart(&mut ctx, app.media.max_upload).await else {
            return goresp::error_message(StatusCode::BAD_REQUEST, "invalid multipart form");
        };
        let name = form_value(&ctx, &form, "name");
        let emoji = form_value(&ctx, &form, "emoji");
        let duration = go_atoi(&form_value(&ctx, &form, "duration_ms")).filter(|d| *d > 0);
        let Some(duration) = duration else {
            return goresp::error_message(
                StatusCode::BAD_REQUEST,
                "duration_ms is required and must be a positive integer",
            );
        };
        let Some(file) = form.file("file") else {
            return goresp::error_message(StatusCode::BAD_REQUEST, "file is required");
        };
        let emoji = (!emoji.is_empty()).then_some(emoji);
        let server = ctx.server_id.clone();
        let r = app
            .media
            .create_sound(&server, &user, &name, emoji, file, duration)
            .await;
        reply(&ctx, StatusCode::CREATED, r)
    })
}

/// PATCH /api/servers/{serverId}/soundboard/sounds/{soundId}.
pub fn update(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        if ctx.server_id.is_empty() {
            return server_required();
        }
        let id = ctx.path_value("soundId");
        if id.is_empty() {
            return goresp::error_message(StatusCode::BAD_REQUEST, "sound id required");
        }
        let limit = body_limit(&ctx);
        let body = read_body(&mut ctx, limit).await;
        let (fields, result) =
            gojson::decode(&body, &[("name", Kind::OptStr), ("emoji", Kind::OptStr)]);
        if result.is_err() {
            return goresp::error_message(StatusCode::BAD_REQUEST, "invalid request body");
        }
        let opt = |f: &Field| match f {
            Field::Str(s) => Some(s.clone()),
            _ => None,
        };
        let server = ctx.server_id.clone();
        let r = app
            .media
            .update_sound(&server, &id, opt(&fields[0]), opt(&fields[1]))
            .await;
        reply(&ctx, StatusCode::OK, r)
    })
}

/// DELETE /api/servers/{serverId}/soundboard/sounds/{soundId}.
pub fn delete(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        if ctx.server_id.is_empty() {
            return server_required();
        }
        let id = ctx.path_value("soundId");
        if id.is_empty() {
            return goresp::error_message(StatusCode::BAD_REQUEST, "sound id required");
        }
        match app.media.delete_sound(&ctx.server_id, &id).await {
            Ok(()) => super::no_content(),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// POST /api/servers/{serverId}/soundboard/sounds/{soundId}/play.
pub fn play(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let Some(user) = ctx.user.as_ref() else {
            return goresp::error_message(StatusCode::UNAUTHORIZED, "unauthorized");
        };
        if ctx.server_id.is_empty() {
            return server_required();
        }
        let id = ctx.path_value("soundId");
        if id.is_empty() {
            return goresp::error_message(StatusCode::BAD_REQUEST, "sound id required");
        }
        match app
            .media
            .play_sound(&ctx.server_id, &id, &user.id, &user.username)
            .await
        {
            Ok(()) => super::no_content(),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

impl Media {
    /// soundboardService.Play: soundboard_play to everyone in the caller's
    /// voice channel.
    async fn play_sound(
        &self,
        server: &str,
        id: &str,
        user: &str,
        username: &str,
    ) -> MediaResult<()> {
        let voice = crate::voice::get();
        let Some(state) = voice.as_ref().and_then(|v| v.user_state(user)) else {
            return Err(GoError::new(
                Sentinel::BadRequest,
                "you must be in a voice channel to play sounds",
            ));
        };
        if state.server_id != server || state.channel_id.is_empty() {
            return Err(GoError::new(
                Sentinel::Forbidden,
                "soundboard must target the connected voice server",
            ));
        }
        let sound = self.sound(id).await?;
        if sound.server_id != server {
            return Err(GoError::new(
                Sentinel::BadRequest,
                "sound does not belong to this server",
            ));
        }
        let v = voice.expect("checked above");
        let same = v.user_state(user).is_some_and(|l| {
            l.server_id == server
                && l.channel_id == state.channel_id
                && l.joined_at == state.joined_at
        });
        if !same {
            return Err(GoError::new(
                Sentinel::Forbidden,
                "voice session changed before soundboard playback",
            ));
        }
        let users: Vec<String> = v
            .channel_participants(&state.channel_id)
            .into_iter()
            .map(|p| p.user_id)
            .collect();
        let data = Obj::new()
            .str("sound_id", &sound.id)
            .str("sound_name", &sound.name)
            .str("sound_url", &sound.file_url)
            .str("user_id", user)
            .str("username", username)
            .str("server_id", server)
            .str("channel_id", &state.channel_id)
            .finish();
        crate::hub::publish::to_users(
            &users,
            crate::hub::Frame {
                op: "soundboard_play",
                data: &data,
                ..crate::hub::Frame::default()
            },
        );
        Ok(())
    }
}
