//! models.User: the row the auth paths read, and its JSON in struct order.

use crate::goresp::Obj;
use crate::gotime;
use sqlx::Row;
use sqlx::postgres::PgRow;

#[derive(Debug, Clone, Default)]
pub struct User {
    pub id: String,
    pub username: String,
    pub display_name: Option<String>,
    pub avatar_url: Option<String>,
    pub wallpaper_url: Option<String>,
    pub avatar_animated_url: Option<String>,
    pub banner_url: Option<String>,
    pub banner_animated_url: Option<String>,
    pub bio: Option<String>,
    pub pronouns: Option<String>,
    pub accent_color: Option<String>,
    pub password_hash: String,
    pub status: String,
    pub pref_status: String,
    pub custom_status: Option<String>,
    pub email: Option<String>,
    pub language: String,
    pub dm_privacy: String,
    pub is_platform_admin: bool,
    pub is_platform_banned: bool,
    pub has_seen_download_prompt: bool,
    pub has_seen_welcome: bool,
    /// Microseconds since the epoch; GetByUsername does not read it.
    pub last_seen_at: Option<i64>,
    pub token_version: i64,
    pub is_bot: bool,
    pub owner_user_id: Option<String>,
    /// Microseconds since the epoch; None is Go's zero time.
    pub created_at: Option<i64>,
}

/// The columns sqlite_user_lookup.go GetByID and GetByUsername scan. The
/// three platform-ban columns come last here; nothing reads their values,
/// but Go scans them, so a row they make unreadable is unreadable here too.
macro_rules! user_columns {
    () => {
        concat!(
            "id, username, display_name, avatar_url, wallpaper_url, password_hash, status, pref_status, custom_status, ",
            "email, language, dm_privacy, is_platform_admin, is_platform_banned, has_seen_download_prompt, has_seen_welcome, ",
            "token_version, ",
            crate::epoch_micros!("created_at"),
            ", is_bot, owner_user_id, ",
            "avatar_animated_url, banner_url, banner_animated_url, bio, pronouns, accent_color, ",
            "platform_ban_reason, platform_banned_by, ",
            crate::epoch_micros!("platform_banned_at")
        )
    };
}
pub(crate) use user_columns;

/// database/sql converting a BIGINT into a bool: only 0 and 1 are valid.
pub fn go_bool(v: i64) -> Result<bool, sqlx::Error> {
    match v {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(sqlx::Error::Decode(
            format!("couldn't convert {v} into type bool").into(),
        )),
    }
}

impl User {
    /// Scans user_columns!(), then last_seen_at if `with_last_seen`.
    pub fn from_row(row: &PgRow, with_last_seen: bool) -> Result<User, sqlx::Error> {
        let status: Option<String> = row.try_get(6)?;
        let created: Option<i64> = row.try_get(17)?;
        // PlatformBanReason and PlatformBannedBy are plain strings in Go
        // (NULL is a scan error) and PlatformBannedAt a *time.Time, which
        // an infinite timestamp does not fit: the cast in the query fails
        // on one, as Go's Scan does.
        let _: String = row.try_get(26)?;
        let _: String = row.try_get(27)?;
        let _: Option<i64> = row.try_get(28)?;
        Ok(User {
            id: row.try_get(0)?,
            username: row.try_get(1)?,
            display_name: row.try_get(2)?,
            avatar_url: row.try_get(3)?,
            wallpaper_url: row.try_get(4)?,
            password_hash: row.try_get(5)?,
            // Go scans these into plain strings and time.Time: NULL is an error.
            status: status.ok_or_else(|| sqlx::Error::Decode("NULL status".into()))?,
            pref_status: row.try_get(7)?,
            custom_status: row.try_get(8)?,
            email: row.try_get(9)?,
            language: row.try_get(10)?,
            dm_privacy: row.try_get(11)?,
            is_platform_admin: go_bool(row.try_get(12)?)?,
            is_platform_banned: go_bool(row.try_get(13)?)?,
            has_seen_download_prompt: go_bool(row.try_get(14)?)?,
            has_seen_welcome: go_bool(row.try_get(15)?)?,
            token_version: row.try_get(16)?,
            created_at: Some(created.ok_or_else(|| sqlx::Error::Decode("NULL created_at".into()))?),
            is_bot: go_bool(row.try_get(18)?)?,
            owner_user_id: row.try_get(19)?,
            avatar_animated_url: row.try_get(20)?,
            banner_url: row.try_get(21)?,
            banner_animated_url: row.try_get(22)?,
            bio: row.try_get(23)?,
            pronouns: row.try_get(24)?,
            accent_color: row.try_get(25)?,
            last_seen_at: if with_last_seen {
                row.try_get(29)?
            } else {
                None
            },
        })
    }

    /// json.Marshal(models.User).
    pub fn to_json(&self) -> String {
        let time = |t: Option<i64>| match t {
            Some(m) => format!("\"{}\"", gotime::rfc3339_nano(m)),
            None => "null".to_string(),
        };
        let mut o = Obj::new()
            .str("id", &self.id)
            .str("username", &self.username)
            .opt_str("display_name", self.display_name.as_deref())
            .opt_str("avatar_url", self.avatar_url.as_deref())
            .opt_str("wallpaper_url", self.wallpaper_url.as_deref())
            .opt_str("avatar_animated_url", self.avatar_animated_url.as_deref())
            .opt_str("banner_url", self.banner_url.as_deref())
            .opt_str("banner_animated_url", self.banner_animated_url.as_deref())
            .opt_str("bio", self.bio.as_deref())
            .opt_str("pronouns", self.pronouns.as_deref())
            .opt_str("accent_color", self.accent_color.as_deref())
            .str("status", &self.status)
            .str("pref_status", &self.pref_status)
            .opt_str("custom_status", self.custom_status.as_deref())
            .opt_str("email", self.email.as_deref())
            .str("language", &self.language)
            .str("dm_privacy", &self.dm_privacy)
            .bool("is_platform_admin", self.is_platform_admin)
            .bool("is_platform_banned", self.is_platform_banned)
            .bool("has_seen_download_prompt", self.has_seen_download_prompt)
            .bool("has_seen_welcome", self.has_seen_welcome)
            .raw("last_seen_at", &time(self.last_seen_at))
            .bool("is_bot", self.is_bot);
        // is_game_application (omitempty) is never read on these paths.
        if let Some(owner) = &self.owner_user_id {
            o = o.str("owner_user_id", owner);
        }
        let created = match self.created_at {
            Some(m) => gotime::rfc3339_nano(m),
            None => gotime::ZERO_TIME.to_string(),
        };
        o.str("created_at", &created).finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_in_go_struct_order() {
        let u = User {
            id: "ab".into(),
            username: "<x>".into(),
            status: "online".into(),
            language: "en".into(),
            dm_privacy: "message_request".into(),
            ..User::default()
        };
        assert_eq!(
            u.to_json(),
            concat!(
                "{\"id\":\"ab\",\"username\":\"\\u003cx\\u003e\",",
                r#""display_name":null,"avatar_url":null,"#,
                r#""wallpaper_url":null,"avatar_animated_url":null,"banner_url":null,"banner_animated_url":null,"#,
                r#""bio":null,"pronouns":null,"accent_color":null,"status":"online","pref_status":"","#,
                r#""custom_status":null,"email":null,"language":"en","dm_privacy":"message_request","#,
                r#""is_platform_admin":false,"is_platform_banned":false,"has_seen_download_prompt":false,"#,
                r#""has_seen_welcome":false,"last_seen_at":null,"is_bot":false,"created_at":"0001-01-01T00:00:00Z"}"#
            )
        );
        assert!(go_bool(2).is_err());
    }
}
