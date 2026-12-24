//! The account's own user settings: services/user_note_service.go,
//! preferences_service.go, the preferences repository and the
//! download-prompt flags (handlers/download_prompt.go).
//!
//! The preferences broadcasts (`preferences_changed`, and
//! `profile_audience_invalidated` to the viewers whose access changed) go
//! out through `crate::hub`; the game-activity policy refresh is a no-op
//! (game activity is not ported).

pub mod handlers;
pub mod prefs;
pub mod profile;
pub mod showcase;

use crate::auth::validate::contains_steering_chars;
use crate::epoch_micros;
use crate::gojson::Value;
use crate::goresp::{GoError, Obj, Sentinel, Wrap};
use crate::gotime::rfc3339_nano;
use crate::hub::Hub;
use sqlx::{AssertSqlSafe, Connection, PgPool, Row};

pub type UsersResult<T> = Result<T, GoError>;

/// models.NoteMaxRunes.
const NOTE_MAX_RUNES: usize = 1024;

pub struct Users {
    pool: PgPool,
    hub: Hub,
}

fn bad_request(detail: &str) -> GoError {
    GoError::new(Sentinel::BadRequest, detail)
}

fn internal(detail: &str) -> GoError {
    GoError::chain(Sentinel::Internal, detail)
}

/// models.NormalizeNote.
pub fn normalize_note(note: &str) -> UsersResult<String> {
    let s = note.replace('\r', "");
    let s = s.trim_matches(char::is_whitespace).to_string();
    if s.chars().count() > NOTE_MAX_RUNES {
        return Err(bad_request(&format!(
            "note must be at most {NOTE_MAX_RUNES} characters"
        )));
    }
    if contains_steering_chars(&s.replace(['\n', '\t'], "")) {
        return Err(bad_request("note contains invalid control characters"));
    }
    Ok(s)
}

/// models.UserNote: {note, updated_at}.
fn note_json(note: &str, updated_micros: Option<i64>) -> String {
    Obj::new()
        .str("note", note)
        .opt_str("updated_at", updated_micros.map(rfc3339_nano).as_deref())
        .finish()
}

/// models.UserPreferences in struct order, as the response's `data`. pkg.JSON answers 500 when
/// the document, a RawMessage inside those two objects, is too deep to write.
fn prefs_json(user: &str, data: &str, updated_micros: Option<i64>) -> UsersResult<String> {
    if !crate::gojson::marshals_within(data.as_bytes(), 2) {
        return Err(internal("json: exceeded max depth"));
    }
    let json = Obj::new()
        .raw("schema_version", "1")
        .str("user_id", user)
        .raw("data", data)
        .str(
            "updated_at",
            &updated_micros.map(rfc3339_nano).unwrap_or_default(),
        )
        .finish();
    Ok(json)
}

impl Users {
    pub fn new(pool: PgPool) -> Self {
        Users { pool, hub: Hub }
    }

    async fn conn(&self) -> UsersResult<sqlx::pool::PoolConnection<sqlx::Postgres>> {
        Ok(self.pool.acquire().await?)
    }

    // ------------------------------------------------------------ download prompt

    /// SetDownloadPromptSeen / SetWelcomeSeen: no row-count check.
    pub async fn dismiss(&self, user: &str, welcome: bool) -> UsersResult<()> {
        let sql = if welcome {
            "UPDATE users SET has_seen_welcome = 1 WHERE id = $1"
        } else {
            "UPDATE users SET has_seen_download_prompt = 1 WHERE id = $1"
        };
        sqlx::query(sql).bind(user).execute(&self.pool).await?;
        Ok(())
    }

    // ------------------------------------------------------------ notes

    pub async fn get_note(&self, owner: &str, target: &str) -> UsersResult<String> {
        let row = sqlx::query(AssertSqlSafe(concat!(
            "SELECT note, ",
            epoch_micros!("updated_at"),
            " FROM user_notes WHERE owner_user_id = $1 AND target_user_id = $2"
        )))
        .bind(owner)
        .bind(target)
        .fetch_optional(&self.pool)
        .await
        .wrap("failed to get user note: failed to get user note")?;
        Ok(match row {
            Some(r) => note_json(&r.get::<String, _>(0), Some(r.get(1))),
            None => note_json("", None),
        })
    }

    /// userNoteService.Set: normalize, then the target must exist, then an
    /// empty note deletes and any other is stored.
    pub async fn set_note(&self, owner: &str, target: &str, note: &str) -> UsersResult<String> {
        let normalized = normalize_note(note)?;
        let mut conn = self.conn().await?;
        let exists = sqlx::query("SELECT 1 FROM users WHERE id = $1")
            .bind(target)
            .fetch_optional(&mut *conn)
            .await;
        if !matches!(exists, Ok(Some(_))) {
            return Err(GoError::new(Sentinel::NotFound, "user not found"));
        }
        if normalized.is_empty() {
            sqlx::query("DELETE FROM user_notes WHERE owner_user_id = $1 AND target_user_id = $2")
                .bind(owner)
                .bind(target)
                .execute(&mut *conn)
                .await
                .wrap("failed to clear user note: failed to delete user note")?;
            return Ok(note_json("", None));
        }
        let updated: i64 = sqlx::query_scalar(AssertSqlSafe(concat!(
            "INSERT INTO user_notes (owner_user_id, target_user_id, note, updated_at) \
             VALUES ($1, $2, $3, CURRENT_TIMESTAMP) \
             ON CONFLICT(owner_user_id, target_user_id) DO UPDATE SET \
             note = excluded.note, updated_at = excluded.updated_at RETURNING ",
            epoch_micros!("updated_at")
        )))
        .bind(owner)
        .bind(target)
        .bind(&normalized)
        .fetch_one(&mut *conn)
        .await
        .wrap("failed to store user note: failed to upsert user note")?;
        Ok(note_json(&normalized, Some(updated)))
    }

    // ------------------------------------------------------------ preferences

    /// sqlitePreferencesRepo.Get with the service's normalizePreferences: the
    /// stored document filtered (twice, as Go does), "{}" without a row.
    async fn read_preferences(
        conn: &mut sqlx::PgConnection,
        user: &str,
    ) -> UsersResult<(String, Option<i64>)> {
        let row = sqlx::query(AssertSqlSafe(concat!(
            "SELECT data, ",
            epoch_micros!("updated_at"),
            " FROM user_preferences WHERE user_id = $1"
        )))
        .bind(user)
        .fetch_optional(&mut *conn)
        .await
        .wrap("read preferences")?;
        let Some(row) = row else {
            return Ok(("{}".into(), None));
        };
        let stored: String = row.get(0);
        let data = prefs::filter(stored.as_bytes())
            .ok_or_else(|| internal("read preferences: invalid stored preferences"))?;
        Ok((data, Some(row.get(1))))
    }

    pub async fn get_preferences(&self, user: &str) -> UsersResult<String> {
        let mut conn = self.conn().await?;
        let (data, updated) = Self::read_preferences(&mut conn, user)
            .await
            .wrap("get preferences")?;
        let data = prefs::filter(data.as_bytes())
            .ok_or_else(|| internal("get preferences: invalid stored preferences"))?;
        prefs_json(user, &data, updated)
    }

    /// preferencesService.Update and the PostgreSQL upsert. The handler has
    /// already validated `partial`.
    pub async fn update_preferences(&self, user: &str, partial: &[u8]) -> UsersResult<String> {
        let filtered = prefs::filter(partial)
            .ok_or_else(|| internal("filter preferences: invalid preferences"))?;
        let mut conn = self.conn().await?;
        let mut viewers = Vec::new();
        if prefs::updates_profile_audience(&filtered) {
            // The old and the new audience must both read, or the update
            // fails before anything is written.
            let (old, _) = Self::read_preferences(&mut conn, user)
                .await
                .wrap("read profile audience before update")?;
            let old = prefs::profile_audience(old.as_bytes()).ok_or_else(|| {
                internal("read profile audience before update: invalid stored preferences")
            })?;
            let new = prefs::profile_audience(filtered.as_bytes())
                .ok_or_else(|| internal("validate profile audience update: invalid preferences"))?;
            viewers = Self::audience_viewers(&mut conn, user, &[old, new])
                .await
                .wrap("resolve profile audience invalidation recipients")?;
        }
        let (data, updated) = Self::upsert_preferences(&mut conn, user, partial)
            .await
            .wrap("update preferences")?;
        // Go's transaction has given its connection back here. PolicyChanged
        // takes one of its own: as many updates as the pool has connections
        // would each hold one and wait for another
        // (contract/parity/hold-and-wait.mjs).
        drop(conn);
        // GameActivityService.PolicyChanged, before the broadcasts.
        crate::game::policy_changed(user, crate::game::Cx::request()).await;
        let changed = Obj::new().str("user_id", user).finish();
        self.hub
            .to_user(user, "preferences_changed", || changed.clone());
        profile::audience_invalidated(&viewers, user);
        let data = prefs::filter(data.as_bytes())
            .ok_or_else(|| internal("read preferences: invalid stored preferences"))?;
        prefs_json(user, &data, Some(updated))
    }

    /// upsertPostgres.
    async fn upsert_preferences(
        conn: &mut sqlx::PgConnection,
        user: &str,
        partial: &[u8],
    ) -> UsersResult<(String, i64)> {
        let limit = || {
            GoError::chain(
                Sentinel::BadRequest,
                "preferences storage limit exceeded: bad request",
            )
        };
        if !prefs::validate(partial) {
            return Err(GoError::chain(
                Sentinel::BadRequest,
                "invalid preferences data: bad request",
            ));
        }
        let filtered = prefs::filter(partial)
            .ok_or_else(|| internal("filter preferences: invalid preferences"))?;
        if filtered.len() > prefs::MAX_STORED_BYTES {
            return Err(limit());
        }
        let patch = prefs::decode_object(filtered.as_bytes())
            .ok_or_else(|| internal("filter preferences: invalid preferences"))?;
        let mut tx = conn.begin().await.wrap("upsert preferences")?;
        sqlx::query("INSERT INTO user_preferences(user_id,data) VALUES($1,'{}') ON CONFLICT(user_id) DO NOTHING")
            .bind(user)
            .execute(&mut *tx)
            .await
            .wrap("upsert preferences")?;
        let stored: String =
            sqlx::query_scalar("SELECT data FROM user_preferences WHERE user_id=$1 FOR UPDATE")
                .bind(user)
                .fetch_one(&mut *tx)
                .await
                .wrap("upsert preferences")?;
        let mut object = prefs::decode_object(stored.as_bytes())
            .ok_or_else(|| internal("filter preferences: invalid preferences"))?;
        prefs::merge(&mut object, patch);
        let encoded = prefs::filter(prefs::marshal(&Value::Object(object)).as_bytes())
            .ok_or_else(|| internal("filter preferences: invalid preferences"))?;
        if encoded.len() > prefs::MAX_STORED_BYTES {
            return Err(GoError::chain(
                Sentinel::BadRequest,
                "upsert preferences: preferences storage limit exceeded: bad request",
            ));
        }
        let row = sqlx::query(AssertSqlSafe(concat!(
            "UPDATE user_preferences SET data=$1,updated_at=CURRENT_TIMESTAMP WHERE user_id=$2 RETURNING data, ",
            epoch_micros!("updated_at")
        )))
        .bind(&encoded)
        .bind(user)
        .fetch_one(&mut *tx)
        .await
            .wrap("upsert preferences")?;
        tx.commit().await.wrap("upsert preferences")?;
        Ok((row.get(0), row.get(1)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two objects of the response are around the document; Go's encoder
    /// follows 10000 in all.
    #[test]
    fn preferences_too_deep_to_write_are_an_error() {
        let doc = |depth: usize| {
            let arrays = depth - 1;
            format!("{{\"a\":{}{}}}", "[".repeat(arrays), "]".repeat(arrays))
        };
        assert!(prefs_json("u", &doc(9998), None).is_ok());
        let e = prefs_json("u", &doc(9999), None).unwrap_err();
        assert_eq!(e.sentinel, Sentinel::Internal);
    }

    #[test]
    fn notes_normalize_like_go() {
        assert_eq!(normalize_note(" \r\na\r\nb \u{a0}").unwrap(), "a\nb");
        assert_eq!(normalize_note("\u{3000}x\u{85}").unwrap(), "x");
        assert_eq!(normalize_note("a\tb").unwrap(), "a\tb");
        assert!(normalize_note("a\u{200b}b").is_err());
        assert!(normalize_note("a\u{1}b").is_err());
        assert_eq!(
            normalize_note(&"é".repeat(1024)).unwrap().chars().count(),
            1024
        );
        assert_eq!(
            normalize_note(&"é".repeat(1025)).unwrap_err().message(),
            "bad request: note must be at most 1024 characters"
        );
    }
}
