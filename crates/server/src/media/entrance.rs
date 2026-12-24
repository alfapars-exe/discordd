//! Entrance sounds: handlers/entrance.go, services/entrance_service.go,
//! repository/sqlite_entrance.go and models/entrance.go. The play hook
//! (OnVoiceJoined, fired by the voice join) lives in voice/entrance.rs.

use super::cosmetics::now_text;
use super::soundboard::validate_sound_upload;
use super::wav::{WavError, encode_canonical_wav, parse_pcm_wav};
use super::{
    Media, first_value_within, internal, join_upload, parse_multipart, random_hex, trim_space,
    write_upload_file,
};
use crate::auth::validate::contains_steering_chars;
use crate::epoch_micros;
use crate::gojson::{self, Field, Kind, Value};
use crate::goresp::{self, GoError, Obj, Sentinel, json_string};
use crate::gotime::rfc3339_nano;
use crate::ratelimit::format_retry_message;
use crate::servers::repo::{Role, channel_by_id, is_member, member_roles};
use crate::web::{App, Ctx, HandlerFuture};
use axum::body::Body;
use axum::http::{Response, StatusCode};
use regex::Regex;
use sqlx::Row;
use std::sync::{Arc, LazyLock};

const MAX_UPLOAD: i64 = 1 << 20;
const MULTIPART_MAX: i64 = MAX_UPLOAD + (64 << 10);
const MAX_SOUNDS: i64 = 5;

static SOUND_URL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^/api/uploads/entrance/[a-f0-9]{16}\.wav$").expect("regex"));

/// The entrance sentinels with their fixed answers (writeEntranceError).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntErr {
    NameInvalid,
    FileTooLarge,
    InvalidAudio,
    DurationInvalid,
    LimitReached,
    PresetInvalid,
    ScopeInvalid,
    SettingsInvalid,
    ChannelNotVoice,
    SelfMute,
    Hierarchy,
    SoundNotFound,
    MemberNotFound,
    ChannelNotFound,
    ServerNotFound,
}

pub enum Failure {
    Ent(EntErr),
    Go(GoError),
}

impl From<EntErr> for Failure {
    fn from(e: EntErr) -> Self {
        Failure::Ent(e)
    }
}

impl From<GoError> for Failure {
    fn from(e: GoError) -> Self {
        Failure::Go(e)
    }
}

type EntResult<T> = Result<T, Failure>;

fn write_error(f: &Failure, request_id: &str) -> Response<Body> {
    use EntErr::*;
    let e = match f {
        Failure::Go(e) => return goresp::error(e, request_id),
        Failure::Ent(e) => *e,
    };
    let bad = StatusCode::BAD_REQUEST;
    let not_found = StatusCode::NOT_FOUND;
    let (status, msg, code) = match e {
        NameInvalid => (
            bad,
            "name must be 1-32 characters without control or formatting characters",
            "ENTRANCE_NAME_INVALID",
        ),
        FileTooLarge => (
            bad,
            "entrance sound file is too large (max 1 MiB)",
            "ENTRANCE_FILE_TOO_LARGE",
        ),
        InvalidAudio => (
            bad,
            "entrance sound must be a 16-bit PCM WAV file",
            "ENTRANCE_INVALID_AUDIO",
        ),
        DurationInvalid => (
            bad,
            "entrance sound must be between 100 and 5000 ms long",
            "ENTRANCE_DURATION_INVALID",
        ),
        LimitReached => (
            bad,
            "you have reached the entrance sound limit",
            "ENTRANCE_LIMIT_REACHED",
        ),
        PresetInvalid => (bad, "invalid entrance preset", "ENTRANCE_PRESET_INVALID"),
        ScopeInvalid => (bad, "invalid entrance selection", "ENTRANCE_SCOPE_INVALID"),
        SettingsInvalid => (
            bad,
            "invalid entrance settings",
            "ENTRANCE_SETTINGS_INVALID",
        ),
        ChannelNotVoice => (
            bad,
            "channel is not a voice channel",
            "ENTRANCE_CHANNEL_NOT_VOICE",
        ),
        SelfMute => (
            bad,
            "you cannot mute your own entrance sound",
            "BAD_REQUEST",
        ),
        Hierarchy => (
            StatusCode::FORBIDDEN,
            "you cannot moderate this member's entrance sound",
            "ENTRANCE_HIERARCHY",
        ),
        SoundNotFound => (not_found, "entrance sound not found", "NOT_FOUND"),
        MemberNotFound => (not_found, "member not found", "NOT_FOUND"),
        ChannelNotFound => (not_found, "channel not found", "NOT_FOUND"),
        ServerNotFound => (not_found, "server not found", "NOT_FOUND"),
    };
    goresp::error_code(status, msg, code)
}

fn db(context: &'static str) -> impl Fn(sqlx::Error) -> Failure {
    move |e| Failure::Go(internal(context, e))
}

/// models.ValidEntranceName (on a trimmed name; Rust strings are UTF-8).
fn valid_name(name: &str) -> bool {
    let n = name.chars().count();
    (1..=32).contains(&n) && !contains_steering_chars(name)
}

// ---------------------------------------------------------------- presets

const THEMES: [&str; 6] = ["chime", "rise", "fall", "arcade", "bell", "fanfare"];
const WAVEFORMS: [&str; 4] = ["sine", "triangle", "square", "sawtooth"];
const PRESET_FIELDS: [&str; 5] = ["v", "theme", "waveform", "pitch", "duration_ms"];

/// json.Marshal(EntrancePreset).
fn preset_json(v: i64, theme: &str, waveform: &str, pitch: i64, duration: i64) -> String {
    Obj::new()
        .raw("v", &v.to_string())
        .str("theme", theme)
        .str("waveform", waveform)
        .raw("pitch", &pitch.to_string())
        .raw("duration_ms", &duration.to_string())
        .finish()
}

/// ValidateEntrancePreset: the canonical JSON, or None.
pub(crate) fn validate_preset(raw: &[u8]) -> Option<String> {
    if raw.is_empty() || raw.len() > 256 {
        return None;
    }
    let gojson::Scan::Complete(end) = gojson::scan_first(raw) else {
        return None;
    };
    // dec.Token() must then report io.EOF.
    if !raw[end..]
        .iter()
        .all(|b| matches!(b, b' ' | b'\t' | b'\n' | b'\r'))
    {
        return None;
    }
    let members = match gojson::first_value(raw).ok()? {
        Value::Object(m) => m,
        _ => return None,
    };
    let mut ints: [Option<i64>; 5] = [None; 5];
    let mut strs: [Option<String>; 5] = Default::default();
    for (k, v) in members {
        // DisallowUnknownFields; pointer fields, so null resets them to nil.
        let i = gojson::field_index(&PRESET_FIELDS, &k)?;
        match (i, v) {
            (_, Value::Null) => {
                ints[i] = None;
                strs[i] = None;
            }
            (1 | 2, Value::Str(s)) => strs[i] = Some(s),
            (0 | 3 | 4, Value::Num(n)) => ints[i] = Some(gojson::go_int(&n)?),
            _ => return None,
        }
    }
    let (v, pitch, duration) = (ints[0]?, ints[3]?, ints[4]?);
    let (theme, waveform) = (strs[1].clone()?, strs[2].clone()?);
    if v != 1
        || !THEMES.contains(&theme.as_str())
        || !WAVEFORMS.contains(&waveform.as_str())
        || !(-12..=12).contains(&pitch)
        || !(150..=2000).contains(&duration)
    {
        return None;
    }
    Some(preset_json(v, &theme, &waveform, pitch, duration))
}

/// json.Unmarshal of a stored preset into models.EntrancePreset: None when
/// it fails (the selection then shows `"preset":null`).
fn stored_preset(text: &str) -> Option<String> {
    let members = match gojson::parse_document(text.as_bytes())? {
        Value::Object(m) => m,
        Value::Null => Default::default(),
        _ => return None,
    };
    let mut ints = [0i64; 5];
    let mut strs: [String; 5] = Default::default();
    let mut ok = true;
    for (k, v) in members {
        let Some(i) = gojson::field_index(&PRESET_FIELDS, &k) else {
            continue;
        };
        match (i, v) {
            (_, Value::Null) => {}
            (1 | 2, Value::Str(s)) => strs[i] = s,
            (0 | 3 | 4, Value::Num(n)) => match gojson::go_int(&n) {
                Some(x) => ints[i] = x,
                None => ok = false,
            },
            _ => ok = false,
        }
    }
    ok.then(|| preset_json(ints[0], &strs[1], &strs[2], ints[3], ints[4]))
}

// ---------------------------------------------------------------- storage

const SOUND_COLUMNS: &str = concat!(
    "id, user_id, name, file_url, duration_ms, size, ",
    epoch_micros!("created_at")
);

fn sound_json(row: &sqlx::postgres::PgRow) -> Result<String, sqlx::Error> {
    Ok(Obj::new()
        .str("id", &row.try_get::<String, _>(0)?)
        .str("name", &row.try_get::<String, _>(2)?)
        .str("url", &row.try_get::<String, _>(3)?)
        .raw("duration_ms", &row.try_get::<i64, _>(4)?.to_string())
        .raw("size", &row.try_get::<i64, _>(5)?.to_string())
        .str("created_at", &rfc3339_nano(row.try_get(6)?))
        .finish())
}

fn json_ids(ids: &[String]) -> String {
    let ids: Vec<String> = ids.iter().map(|s| json_string(s)).collect();
    format!("[{}]", ids.join(","))
}

/// models.HighestPosition.
fn highest(roles: &[Role]) -> i64 {
    if roles.iter().any(|r| r.is_owner) {
        i64::from(i32::MAX)
    } else {
        roles.iter().map(|r| r.position).fold(0, i64::max)
    }
}

impl Media {
    async fn entrance_sound(&self, user: &str, id: &str) -> EntResult<String> {
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {SOUND_COLUMNS} FROM user_entrance_sounds WHERE id = $1 AND user_id = $2"
        )))
        .bind(id)
        .bind(user)
        .fetch_optional(&self.pool)
        .await
        .map_err(db("failed to get entrance sound"))?
        .ok_or(EntErr::SoundNotFound)?;
        sound_json(&row).map_err(db("failed to get entrance sound"))
    }

    async fn entrance_selections(&self, user: &str) -> EntResult<String> {
        let rows = sqlx::query(concat!(
            "SELECT user_id, scope_server_id, kind, sound_id, preset, ",
            epoch_micros!("updated_at"),
            " FROM user_entrance_selection WHERE user_id = $1 ORDER BY scope_server_id"
        ))
        .bind(user)
        .fetch_all(&self.pool)
        .await
        .map_err(db(
            "list entrance selections: failed to list entrance selections",
        ))?;
        let mut out = Vec::with_capacity(rows.len());
        for r in &rows {
            let scan = || -> Result<String, sqlx::Error> {
                let scope: String = r.try_get(1)?;
                let kind: String = r.try_get(2)?;
                let sound: Option<String> = r.try_get(3)?;
                let preset: Option<String> = r.try_get(4)?;
                let updated: i64 = r.try_get(5)?;
                let preset = preset.and_then(|p| stored_preset(&p));
                Ok(Obj::new()
                    .str("scope", if scope.is_empty() { "global" } else { &scope })
                    .str("kind", &kind)
                    .opt_str("sound_id", sound.as_deref())
                    .raw("preset", preset.as_deref().unwrap_or("null"))
                    .str("updated_at", &rfc3339_nano(updated))
                    .finish())
            };
            out.push(scan().map_err(db(
                "list entrance selections: failed to scan entrance selection",
            ))?);
        }
        Ok(format!("[{}]", out.join(",")))
    }

    async fn entrance_mine(&self, user: &str) -> EntResult<String> {
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {SOUND_COLUMNS} FROM user_entrance_sounds WHERE user_id = $1 ORDER BY created_at, id"
        )))
        .bind(user)
        .fetch_all(&self.pool)
        .await
        .map_err(db("list entrance sounds: failed to list entrance sounds"))?;
        let mut sounds = Vec::with_capacity(rows.len());
        for r in &rows {
            sounds.push(
                sound_json(r).map_err(db("list entrance sounds: failed to scan entrance sound"))?,
            );
        }
        let selections = self.entrance_selections(user).await?;
        Ok(Obj::new()
            .raw("sounds", &format!("[{}]", sounds.join(",")))
            .raw("selections", &selections)
            .finish())
    }

    /// entranceService.CreateSound.
    async fn entrance_create(
        &self,
        user: &str,
        name: &str,
        file: &super::multipart::FilePart,
    ) -> EntResult<String> {
        let name = trim_space(name);
        if !valid_name(name) {
            return Err(EntErr::NameInvalid.into());
        }
        if file.data.len() as i64 > MAX_UPLOAD {
            return Err(EntErr::FileTooLarge.into());
        }
        if validate_sound_upload(&file.content_type, &file.data, &file.filename).is_err() {
            return Err(EntErr::InvalidAudio.into());
        }
        let pcm = parse_pcm_wav(&file.data).map_err(|e| match e {
            WavError::Invalid => EntErr::InvalidAudio,
            WavError::Duration => EntErr::DurationInvalid,
        })?;
        let canonical = encode_canonical_wav(pcm.data, pcm.channels, pcm.sample_rate);
        let id = random_hex(8);
        let dir = join_upload(&self.upload_dir, "entrance");
        if let Err(e) = crate::gofs::mkdir_all_async(&dir, 0o750).await {
            return Err(internal("create entrance dir", e).into());
        }
        let Some(dest) = crate::uploads::safe_join(&dir.to_string_lossy(), &format!("{id}.wav"))
        else {
            return Err(GoError::new(Sentinel::BadRequest, "invalid upload destination").into());
        };
        write_upload_file(&dest, &canonical).await?;
        let url = format!("/api/uploads/entrance/{id}.wav");
        let done = sqlx::query(
            "INSERT INTO user_entrance_sounds (id, user_id, name, file_url, duration_ms, size, created_at) \
             SELECT $1, $2, $3, $4, $5, $6, $7::timestamptz \
             WHERE (SELECT COUNT(*) FROM user_entrance_sounds WHERE user_id = $8) < $9",
        )
        .bind(&id)
        .bind(user)
        .bind(name)
        .bind(&url)
        .bind(pcm.duration_ms)
        .bind(canonical.len() as i64)
        .bind(now_text())
        .bind(user)
        .bind(MAX_SOUNDS)
        .execute(&self.pool)
        .await;
        let done = match done {
            Ok(d) => d,
            Err(e) => {
                let _ = tokio::fs::remove_file(&dest).await;
                return Err(internal("create entrance sound record", e).into());
            }
        };
        if done.rows_affected() == 0 {
            let _ = tokio::fs::remove_file(&dest).await;
            return Err(EntErr::LimitReached.into());
        }
        let created: Option<i64> = sqlx::query_scalar(concat!(
            "SELECT ",
            epoch_micros!("created_at"),
            " FROM user_entrance_sounds WHERE id = $1"
        ))
        .bind(&id)
        .fetch_optional(&self.pool)
        .await
        .ok()
        .flatten();
        Ok(Obj::new()
            .str("id", &id)
            .str("name", name)
            .str("url", &url)
            .raw("duration_ms", &pcm.duration_ms.to_string())
            .raw("size", &canonical.len().to_string())
            .str("created_at", &created.map(rfc3339_nano).unwrap_or_default())
            .finish())
    }

    async fn entrance_rename(&self, user: &str, id: &str, name: &str) -> EntResult<String> {
        let name = trim_space(name);
        if !valid_name(name) {
            return Err(EntErr::NameInvalid.into());
        }
        let done =
            sqlx::query("UPDATE user_entrance_sounds SET name = $1 WHERE id = $2 AND user_id = $3")
                .bind(name)
                .bind(id)
                .bind(user)
                .execute(&self.pool)
                .await
                .map_err(db("failed to rename entrance sound"))?;
        if done.rows_affected() == 0 {
            return Err(EntErr::SoundNotFound.into());
        }
        self.entrance_sound(user, id).await
    }

    async fn entrance_delete(&self, user: &str, id: &str) -> EntResult<()> {
        let mut tx = self.pool.begin().await.map_err(db("begin"))?;
        let url: Option<String> = sqlx::query_scalar(
            "SELECT file_url FROM user_entrance_sounds WHERE id = $1 AND user_id = $2",
        )
        .bind(id)
        .bind(user)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db("failed to read entrance sound"))?;
        let Some(url) = url else {
            return Err(EntErr::SoundNotFound.into());
        };
        sqlx::query("DELETE FROM user_entrance_selection WHERE user_id = $1 AND sound_id = $2")
            .bind(user)
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(db("failed to delete entrance selections for sound"))?;
        sqlx::query("DELETE FROM user_entrance_sounds WHERE id = $1 AND user_id = $2")
            .bind(id)
            .bind(user)
            .execute(&mut *tx)
            .await
            .map_err(db("failed to delete entrance sound"))?;
        tx.commit().await.map_err(db("commit"))?;
        if SOUND_URL.is_match(&url) {
            crate::uploads::remove_files_by_url(&self.upload_dir, &[url]).await;
        }
        Ok(())
    }

    async fn entrance_upsert_selection(
        &self,
        user: &str,
        scope: &str,
        kind: &str,
        sound: Option<String>,
        preset: Option<String>,
    ) -> EntResult<()> {
        sqlx::query(
            "INSERT INTO user_entrance_selection (user_id, scope_server_id, kind, sound_id, preset, updated_at) \
             VALUES ($1, $2, $3, $4, $5, $6::timestamptz) \
             ON CONFLICT(user_id, scope_server_id) DO UPDATE SET \
               kind = excluded.kind, sound_id = excluded.sound_id, \
               preset = excluded.preset, updated_at = excluded.updated_at",
        )
        .bind(user)
        .bind(scope)
        .bind(kind)
        .bind(sound)
        .bind(preset)
        .bind(now_text())
        .execute(&self.pool)
        .await
        .map_err(db("failed to save entrance selection"))?;
        Ok(())
    }

    async fn entrance_put_selection(&self, user: &str, req: SelectionRequest) -> EntResult<String> {
        // PutEntranceSelectionRequest.Validate.
        let scope = trim_space(&req.scope).to_string();
        if scope.is_empty() || scope.len() > 64 || contains_steering_chars(&scope) {
            return Err(EntErr::ScopeInvalid.into());
        }
        match req.kind.as_str() {
            "clip" => {
                if !req
                    .sound_id
                    .as_ref()
                    .is_some_and(|s| !s.is_empty() && s.len() <= 64)
                {
                    return Err(EntErr::ScopeInvalid.into());
                }
            }
            "preset" => {
                if req.preset.is_empty() {
                    return Err(EntErr::PresetInvalid.into());
                }
            }
            "none" => {}
            _ => return Err(EntErr::ScopeInvalid.into()),
        }
        let mut scope_id = String::new();
        if scope != "global" {
            let mut conn = self.pool.acquire().await.map_err(db("check membership"))?;
            let ok = is_member(&mut conn, &scope, user)
                .await
                .map_err(db("check membership"))?;
            if !ok {
                return Err(EntErr::ServerNotFound.into());
            }
            scope_id = scope;
        }
        match req.kind.as_str() {
            "none" => {
                sqlx::query(
                    "DELETE FROM user_entrance_selection WHERE user_id = $1 AND scope_server_id = $2",
                )
                .bind(user)
                .bind(&scope_id)
                .execute(&self.pool)
                .await
                .map_err(db("failed to delete entrance selection"))?;
            }
            "clip" => {
                let sound = req.sound_id.clone().unwrap_or_default();
                self.entrance_sound(user, &sound).await?;
                self.entrance_upsert_selection(user, &scope_id, "clip", Some(sound), None)
                    .await?;
            }
            _ => {
                let preset = validate_preset(&req.preset).ok_or(EntErr::PresetInvalid)?;
                self.entrance_upsert_selection(user, &scope_id, "preset", None, Some(preset))
                    .await?;
            }
        }
        self.entrance_selections(user).await
    }

    async fn entrance_settings(&self, server: &str) -> EntResult<String> {
        let row = sqlx::query(
            "SELECT enabled, max_duration_ms FROM server_entrance_settings WHERE server_id = $1",
        )
        .bind(server)
        .fetch_optional(&self.pool)
        .await
        .map_err(db("failed to get entrance settings"))?;
        let (enabled, max) = match row {
            Some(r) => (
                r.try_get::<i64, _>(0)
                    .map_err(db("failed to get entrance settings"))?
                    != 0,
                r.try_get::<i64, _>(1)
                    .map_err(db("failed to get entrance settings"))?,
            ),
            None => (true, 5000),
        };
        let disabled: Vec<String> = sqlx::query_scalar(
            "SELECT channel_id FROM channel_entrance_disabled WHERE server_id = $1 ORDER BY channel_id",
        )
        .bind(server)
        .fetch_all(&self.pool)
        .await
        .map_err(db("failed to list disabled entrance channels"))?;
        Ok(Obj::new()
            .str("server_id", server)
            .bool("enabled", enabled)
            .raw("max_duration_ms", &max.to_string())
            .raw("disabled_channel_ids", &json_ids(&disabled))
            .finish())
    }

    async fn entrance_patch_settings(
        &self,
        server: &str,
        enabled: Option<bool>,
        max: Option<i64>,
    ) -> EntResult<String> {
        if enabled.is_none() && max.is_none() {
            return Err(EntErr::SettingsInvalid.into());
        }
        if max.is_some_and(|m| !(500..=5000).contains(&m)) {
            return Err(EntErr::SettingsInvalid.into());
        }
        let enabled = enabled.map(i64::from);
        sqlx::query(
            "INSERT INTO server_entrance_settings (server_id, enabled, max_duration_ms, updated_at) \
             VALUES ($1, COALESCE($2, 1), COALESCE($3, 5000), $4::timestamptz) \
             ON CONFLICT(server_id) DO UPDATE SET \
               enabled = COALESCE($5, server_entrance_settings.enabled), \
               max_duration_ms = COALESCE($6, server_entrance_settings.max_duration_ms), \
               updated_at = excluded.updated_at",
        )
        .bind(server)
        .bind(enabled)
        .bind(max)
        .bind(now_text())
        .bind(enabled)
        .bind(max)
        .execute(&self.pool)
        .await
        .map_err(db("failed to save entrance settings"))?;
        self.entrance_settings(server).await
    }

    async fn entrance_set_channel(
        &self,
        server: &str,
        channel: &str,
        enabled: bool,
    ) -> EntResult<()> {
        let mut conn = self.pool.acquire().await.map_err(db("get channel"))?;
        let ch = channel_by_id(&mut conn, channel)
            .await
            .map_err(db("get channel"))?;
        let Some(ch) = ch.filter(|c| c.server_id == server) else {
            return Err(EntErr::ChannelNotFound.into());
        };
        if ch.kind != "voice" {
            return Err(EntErr::ChannelNotVoice.into());
        }
        if enabled {
            sqlx::query(
                "DELETE FROM channel_entrance_disabled WHERE channel_id = $1 AND server_id = $2",
            )
            .bind(channel)
            .bind(server)
            .execute(&mut *conn)
            .await
        } else {
            sqlx::query(
                "INSERT INTO channel_entrance_disabled (channel_id, server_id, created_at) \
                 VALUES ($1, $2, $3::timestamptz) ON CONFLICT(channel_id) DO NOTHING",
            )
            .bind(channel)
            .bind(server)
            .bind(now_text())
            .execute(&mut *conn)
            .await
        }
        .map_err(db("failed to set channel entrance switch"))?;
        Ok(())
    }

    async fn entrance_mutes(&self, server: &str) -> EntResult<String> {
        let ids: Vec<String> = sqlx::query_scalar(
            "SELECT user_id FROM server_entrance_mutes WHERE server_id = $1 ORDER BY created_at, user_id",
        )
        .bind(server)
        .fetch_all(&self.pool)
        .await
        .map_err(db("failed to list entrance mutes"))?;
        Ok(format!("{{\"user_ids\":{}}}", json_ids(&ids)))
    }

    async fn entrance_set_mute(
        &self,
        server: &str,
        actor: &str,
        target: &str,
        muted: bool,
    ) -> EntResult<()> {
        if actor == target {
            return Err(EntErr::SelfMute.into());
        }
        let mut conn = self.pool.acquire().await.map_err(db("check membership"))?;
        if muted
            && !is_member(&mut conn, server, target)
                .await
                .map_err(db("check membership"))?
        {
            return Err(EntErr::MemberNotFound.into());
        }
        let target_roles = member_roles(&mut conn, target, server)
            .await
            .map_err(db("get target roles"))?;
        if target_roles.iter().any(|r| r.is_owner) {
            return Err(EntErr::Hierarchy.into());
        }
        let actor_roles = member_roles(&mut conn, actor, server)
            .await
            .map_err(db("get actor roles"))?;
        if highest(&actor_roles) <= highest(&target_roles) {
            return Err(EntErr::Hierarchy.into());
        }
        if muted {
            sqlx::query(
                "INSERT INTO server_entrance_mutes (server_id, user_id, created_at) \
                 VALUES ($1, $2, $3::timestamptz) ON CONFLICT(server_id, user_id) DO NOTHING",
            )
            .bind(server)
            .bind(target)
            .bind(now_text())
            .execute(&mut *conn)
            .await
        } else {
            sqlx::query("DELETE FROM server_entrance_mutes WHERE server_id = $1 AND user_id = $2")
                .bind(server)
                .bind(target)
                .execute(&mut *conn)
                .await
        }
        .map_err(db("failed to set entrance mute"))?;
        Ok(())
    }
}

// ---------------------------------------------------------------- handlers

struct SelectionRequest {
    scope: String,
    kind: String,
    sound_id: Option<String>,
    /// json.RawMessage: the value's bytes as sent (`null` included).
    preset: Vec<u8>,
}

/// decodeEntranceJSON's input: the first value under a 4 KiB
/// MaxBytesReader, or None for the 400.
async fn entrance_body(ctx: &mut Ctx) -> Option<Vec<u8>> {
    let body = crate::auth::handlers::read_body(ctx, 4097).await;
    first_value_within(&body, 4096).map(<[u8]>::to_vec)
}

fn invalid_body() -> Response<Body> {
    goresp::error_message(StatusCode::BAD_REQUEST, "invalid request body")
}

/// The fields of a body decoded with `spec`, or the 400.
async fn decode_body(ctx: &mut Ctx, spec: &[(&str, Kind)]) -> Result<Vec<Field>, Response<Body>> {
    let Some(body) = entrance_body(ctx).await else {
        return Err(invalid_body());
    };
    let (fields, result) = gojson::decode(&body, spec);
    result.map_err(|_| invalid_body())?;
    Ok(fields)
}

fn user_of(ctx: &Ctx) -> Result<String, Response<Body>> {
    ctx.user
        .as_ref()
        .map(|u| u.id.clone())
        .ok_or_else(|| goresp::error_message(StatusCode::UNAUTHORIZED, "user not found in context"))
}

fn server_of(ctx: &Ctx) -> Result<String, Response<Body>> {
    if ctx.server_id.is_empty() {
        return Err(goresp::error_message(
            StatusCode::BAD_REQUEST,
            "server context required",
        ));
    }
    Ok(ctx.server_id.clone())
}

fn json_reply(ctx: &Ctx, status: StatusCode, r: EntResult<String>) -> Response<Body> {
    match r {
        Ok(json) => goresp::success(status, &json),
        Err(f) => write_error(&f, &ctx.request_id),
    }
}

fn empty_reply(ctx: &Ctx, r: EntResult<()>) -> Response<Body> {
    match r {
        Ok(()) => super::no_content(),
        Err(f) => write_error(&f, &ctx.request_id),
    }
}

/// GET /api/users/me/entrance-sounds.
pub fn list_mine(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = match user_of(&ctx) {
            Ok(u) => u,
            Err(res) => return res,
        };
        let r = app.media.entrance_mine(&user).await;
        json_reply(&ctx, StatusCode::OK, r)
    })
}

/// POST /api/users/me/entrance-sounds.
pub fn upload(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = match user_of(&ctx) {
            Ok(u) => u,
            Err(res) => return res,
        };
        // limiters.Upload: the limiter the message uploads use too.
        let limiter = &app.messages.upload_limiter;
        if !limiter.allow(&user) {
            let secs = limiter.cooldown_seconds(&user);
            return crate::auth::handlers::with_retry_after(
                goresp::error_message(
                    StatusCode::TOO_MANY_REQUESTS,
                    &format!(
                        "too many uploads, please wait {}",
                        format_retry_message(secs)
                    ),
                ),
                secs,
            );
        }
        let Ok(form) = parse_multipart(&mut ctx, MULTIPART_MAX).await else {
            return goresp::error_message(
                StatusCode::BAD_REQUEST,
                "failed to parse multipart form",
            );
        };
        let Some(file) = form.file("file") else {
            return goresp::error_message(StatusCode::BAD_REQUEST, "file field is required");
        };
        if file.data.len() as i64 > MAX_UPLOAD {
            return write_error(&EntErr::FileTooLarge.into(), &ctx.request_id);
        }
        // formField: the multipart value only, never the URL query.
        let name = form.value("name").unwrap_or("").to_string();
        let r = app.media.entrance_create(&user, &name, file).await;
        json_reply(&ctx, StatusCode::CREATED, r)
    })
}

/// PATCH /api/users/me/entrance-sounds/{soundId}.
pub fn rename(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = match user_of(&ctx) {
            Ok(u) => u,
            Err(res) => return res,
        };
        let fields = match decode_body(&mut ctx, &[("name", Kind::Str)]).await {
            Ok(f) => f,
            Err(res) => return res,
        };
        let id = ctx.path_value("soundId");
        let r = app
            .media
            .entrance_rename(&user, &id, &fields[0].string())
            .await;
        json_reply(&ctx, StatusCode::OK, r)
    })
}

/// DELETE /api/users/me/entrance-sounds/{soundId}.
pub fn delete(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = match user_of(&ctx) {
            Ok(u) => u,
            Err(res) => return res,
        };
        let id = ctx.path_value("soundId");
        let r = app.media.entrance_delete(&user, &id).await;
        empty_reply(&ctx, r)
    })
}

/// PUT /api/users/me/entrance-selection.
pub fn put_selection(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = match user_of(&ctx) {
            Ok(u) => u,
            Err(res) => return res,
        };
        let Some(body) = entrance_body(&mut ctx).await else {
            return invalid_body();
        };
        let (fields, result) = gojson::decode(
            &body,
            &[
                ("scope", Kind::Str),
                ("kind", Kind::Str),
                ("sound_id", Kind::OptStr),
            ],
        );
        if result.is_err() {
            return invalid_body();
        }
        // The preset member's raw bytes (the last one wins, as in Go).
        let end = match gojson::scan_first(&body) {
            gojson::Scan::Complete(end) => end,
            _ => body.len(),
        };
        let mut preset = Vec::new();
        if let Some(members) = gojson::object_spans(&body[..end]) {
            for (k, span) in members {
                if gojson::field_index(&["scope", "kind", "sound_id", "preset"], &k) == Some(3) {
                    preset = body[span].to_vec();
                }
            }
        }
        let req = SelectionRequest {
            scope: fields[0].string(),
            kind: fields[1].string(),
            sound_id: match &fields[2] {
                Field::Str(s) => Some(s.clone()),
                _ => None,
            },
            preset,
        };
        let r = app.media.entrance_put_selection(&user, req).await;
        json_reply(&ctx, StatusCode::OK, r)
    })
}

/// GET /api/servers/{serverId}/entrance-settings.
pub fn get_settings(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let server = match server_of(&ctx) {
            Ok(s) => s,
            Err(res) => return res,
        };
        let r = app.media.entrance_settings(&server).await;
        json_reply(&ctx, StatusCode::OK, r)
    })
}

/// PATCH /api/servers/{serverId}/entrance-settings.
pub fn patch_settings(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let server = match server_of(&ctx) {
            Ok(s) => s,
            Err(res) => return res,
        };
        let spec = [
            ("enabled", Kind::OptBool),
            ("max_duration_ms", Kind::OptInt),
        ];
        let fields = match decode_body(&mut ctx, &spec).await {
            Ok(f) => f,
            Err(res) => return res,
        };
        let enabled = matches!(fields[0], Field::Bool(_)).then(|| fields[0].boolean());
        let r = app
            .media
            .entrance_patch_settings(&server, enabled, fields[1].int())
            .await;
        json_reply(&ctx, StatusCode::OK, r)
    })
}

/// PUT /api/servers/{serverId}/channels/{channelId}/entrance.
pub fn set_channel(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let server = match server_of(&ctx) {
            Ok(s) => s,
            Err(res) => return res,
        };
        let fields = match decode_body(&mut ctx, &[("enabled", Kind::OptBool)]).await {
            Ok(f) => f,
            Err(res) => return res,
        };
        if !matches!(fields[0], Field::Bool(_)) {
            return write_error(&EntErr::SettingsInvalid.into(), &ctx.request_id);
        }
        let channel = ctx.path_value("channelId");
        let r = app
            .media
            .entrance_set_channel(&server, &channel, fields[0].boolean())
            .await;
        empty_reply(&ctx, r)
    })
}

/// GET /api/servers/{serverId}/entrance-mutes.
pub fn list_mutes(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let server = match server_of(&ctx) {
            Ok(s) => s,
            Err(res) => return res,
        };
        let r = app.media.entrance_mutes(&server).await;
        json_reply(&ctx, StatusCode::OK, r)
    })
}

/// PUT /api/servers/{serverId}/entrance-mutes/{userId}.
pub fn mute(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    set_mute(app, ctx, true)
}

/// DELETE /api/servers/{serverId}/entrance-mutes/{userId}.
pub fn unmute(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    set_mute(app, ctx, false)
}

fn set_mute(app: Arc<App>, ctx: Ctx, muted: bool) -> HandlerFuture {
    Box::pin(async move {
        let user = match user_of(&ctx) {
            Ok(u) => u,
            Err(res) => return res,
        };
        let server = match server_of(&ctx) {
            Ok(s) => s,
            Err(res) => return res,
        };
        let target = ctx.path_value("userId");
        let r = app
            .media
            .entrance_set_mute(&server, &user, &target, muted)
            .await;
        empty_reply(&ctx, r)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_validate_like_go() {
        let ok = br#"{"duration_ms":300,"pitch":-2,"waveform":"sine","theme":"bell","v":1}"#;
        assert_eq!(
            validate_preset(ok).as_deref(),
            Some(r#"{"v":1,"theme":"bell","waveform":"sine","pitch":-2,"duration_ms":300}"#)
        );
        let missing = br#"{"v":1,"theme":"bell","waveform":"sine","pitch":-2}"#;
        assert!(validate_preset(missing).is_none());
        let pitch = br#"{"v":1,"theme":"bell","waveform":"sine","pitch":13,"duration_ms":300}"#;
        assert!(validate_preset(pitch).is_none());
        let unknown =
            br#"{"v":1,"theme":"bell","waveform":"sine","pitch":1,"duration_ms":300,"x":1}"#;
        assert!(validate_preset(unknown).is_none());
        assert!(validate_preset(b"null").is_none());
        assert!(validate_preset(&[ok.as_slice(), b" 1"].concat()).is_none());
    }

    #[test]
    fn names_and_positions() {
        assert!(valid_name("Hi"));
        assert!(!valid_name(""));
        assert!(!valid_name(&"x".repeat(33)));
        assert!(valid_name(&"\u{e9}".repeat(32)));
        assert_eq!(highest(&[]), 0);
    }
}
