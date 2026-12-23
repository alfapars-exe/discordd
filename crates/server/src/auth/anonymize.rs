//! repository/sqlite_account_anonymization.go and the music-queue part of
//! repository/music_requester_privacy.go: account deletion keeps shared
//! history but retires the identity, in one transaction.

use super::repo::{DbResult, random_hex};
use crate::gojson::{Value, parse_document};
use sqlx::{PgPool, Postgres, Row, Transaction};

/// Why Anonymize refused.
#[derive(Debug)]
pub enum AnonymizeError {
    /// pkg.ErrUnauthorized: the proofs no longer hold.
    Unauthorized,
    Admin,
    OwnsServers,
    OwnsBots,
    /// A queue entry that is not a JSON object.
    BadMusicQueue,
    Db(sqlx::Error),
}

impl From<sqlx::Error> for AnonymizeError {
    fn from(e: sqlx::Error) -> Self {
        AnonymizeError::Db(e)
    }
}

/// sqliteAccountAnonymizationRepo.Anonymize on PostgreSQL.
pub async fn anonymize(
    pool: &PgPool,
    owner: &str,
    sid: &str,
    expected_hash: &str,
    expected_mfa: &str,
    now: i64,
) -> Result<(), AnonymizeError> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(7341982002)")
        .execute(&mut *tx)
        .await?;
    let row = sqlx::query(
        "SELECT u.is_platform_admin,\n\
         (SELECT COUNT(*) FROM servers WHERE owner_id=u.id),\n\
         (SELECT COUNT(*) FROM users WHERE owner_user_id=u.id)\n\
         FROM users u WHERE u.id=$1 AND u.password_hash=$2 AND u.is_bot=0 AND u.deleted_at IS NULL\n\
         AND EXISTS(SELECT 1 FROM auth_sessions a WHERE a.id=$3 AND a.user_id=u.id AND a.token_version=u.token_version AND a.revoked_at IS NULL AND a.expires_at>$4)\n\
         AND COALESCE((SELECT secret FROM account_mfa WHERE user_id=u.id),'')=$5\n\
         AND NOT EXISTS(SELECT 1 FROM account_lifecycle l WHERE l.user_id=u.id AND l.disabled_at IS NOT NULL)",
    )
    .bind(owner)
    .bind(expected_hash)
    .bind(sid)
    .bind(now)
    .bind(expected_mfa)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(row) = row else {
        return Err(AnonymizeError::Unauthorized);
    };
    let (admin, servers, bots): (i64, i64, i64) =
        (row.try_get(0)?, row.try_get(1)?, row.try_get(2)?);
    if admin != 0 {
        return Err(AnonymizeError::Admin);
    }
    if servers > 0 {
        return Err(AnonymizeError::OwnsServers);
    }
    if bots > 0 {
        return Err(AnonymizeError::OwnsBots);
    }
    anonymize_identity(&mut tx, owner, expected_hash, now).await?;
    tx.commit().await?;
    Ok(())
}

/// Runs `sql` with the owner bound to every placeholder in order.
async fn exec_owner(
    tx: &mut Transaction<'_, Postgres>,
    sql: &'static str,
    binds: usize,
    owner: &str,
) -> DbResult<()> {
    let mut q = sqlx::query(sql);
    for _ in 0..binds {
        q = q.bind(owner);
    }
    q.execute(&mut **tx).await?;
    Ok(())
}

/// anonymizationPrivateDeletes, one owner bind each.
const PRIVATE_DELETES: &[&str] = &[
    "DELETE FROM data_exports WHERE user_id=$1",
    "DELETE FROM music_operation_receipts WHERE actor_id=$1",
    "DELETE FROM bot_tokens WHERE bot_user_id=$1",
    "DELETE FROM sessions WHERE user_id=$1",
    "DELETE FROM password_reset_tokens WHERE user_id=$1",
    "DELETE FROM account_email_tokens WHERE user_id=$1",
    "DELETE FROM email_unsubscribe_tokens WHERE user_id=$1",
    "DELETE FROM account_mfa WHERE user_id=$1",
    "DELETE FROM device_one_time_prekeys WHERE user_id=$1",
    "DELETE FROM user_devices WHERE user_id=$1",
    "DELETE FROM e2ee_key_backups WHERE user_id=$1",
    "DELETE FROM channel_group_sessions WHERE sender_user_id=$1",
    "DELETE FROM channel_sender_key_envelopes WHERE recipient_user_id=$1",
    "DELETE FROM user_preferences WHERE user_id=$1",
    "DELETE FROM user_dm_settings WHERE user_id=$1",
    "DELETE FROM channel_reads WHERE user_id=$1",
    "DELETE FROM dm_reads WHERE user_id=$1",
    "DELETE FROM server_mutes WHERE user_id=$1",
    "DELETE FROM channel_mutes WHERE user_id=$1",
    "DELETE FROM saved_messages WHERE user_id=$1",
    "DELETE FROM spam_inbox WHERE user_id=$1",
    "DELETE FROM private_media_labels WHERE user_id=$1",
    "DELETE FROM application_game_grants WHERE user_id=$1",
    "DELETE FROM application_game_grants WHERE bot_user_id=$1",
    "DELETE FROM user_notes WHERE owner_user_id=$1",
    "DELETE FROM app_logs WHERE user_id=$1",
    "DELETE FROM user_roles WHERE user_id=$1",
    "DELETE FROM server_members WHERE user_id=$1",
    "DELETE FROM server_event_rsvps WHERE user_id=$1",
    "DELETE FROM server_event_deliveries WHERE user_id=$1",
    "DELETE FROM invites WHERE created_by=$1",
    "DELETE FROM user_badges WHERE user_id=$1",
    "DELETE FROM user_equipped WHERE user_id=$1",
    "DELETE FROM user_cosmetic_plain_servers WHERE user_id=$1",
    "DELETE FROM user_cosmetics WHERE user_id=$1",
    "DELETE FROM user_entrance_selection WHERE user_id=$1",
    "DELETE FROM server_entrance_mutes WHERE user_id=$1",
    "DELETE FROM user_entrance_sounds WHERE user_id=$1",
];

/// anonymizeIdentityTx.
pub(crate) async fn anonymize_identity(
    tx: &mut Transaction<'_, Postgres>,
    owner: &str,
    expected_hash: &str,
    now: i64,
) -> Result<(), AnonymizeError> {
    anonymize_music_requester(tx, owner).await?;
    let mut q = sqlx::query(
        "INSERT INTO account_asset_cleanup(file_url,requested_at)\n\
         SELECT file_url,$1 FROM (\n\
         SELECT avatar_url AS file_url FROM users WHERE id=$2 UNION SELECT avatar_animated_url FROM users WHERE id=$3\n\
         UNION SELECT banner_url FROM users WHERE id=$4 UNION SELECT banner_animated_url FROM users WHERE id=$5\n\
         UNION SELECT wallpaper_url FROM users WHERE id=$6 UNION SELECT file_url FROM user_entrance_sounds WHERE user_id=$7)\n\
         WHERE file_url IS NOT NULL AND file_url<>''\n\
         ON CONFLICT(file_url) DO NOTHING",
    )
    .bind(now);
    for _ in 0..6 {
        q = q.bind(owner);
    }
    q.execute(&mut **tx).await?;
    sqlx::query(
        "INSERT INTO account_asset_cleanup(file_url,requested_at)\n\
         SELECT a.file_url,$1 FROM group_dm_attachments a\n\
         JOIN group_dm_messages msg ON msg.id=a.group_message_id\n\
         JOIN group_dm_channels g ON g.id=msg.group_id\n\
         WHERE g.owner_id=$2 AND NOT EXISTS(\n\
          SELECT 1 FROM group_dm_members m WHERE m.group_id=g.id AND m.user_id<>$3\n\
         ) ON CONFLICT(file_url) DO NOTHING",
    )
    .bind(now)
    .bind(owner)
    .bind(owner)
    .execute(&mut **tx)
    .await?;
    for (sql, binds) in [
        (
            "DELETE FROM group_dm_channels WHERE owner_id=$1 AND NOT EXISTS(SELECT 1 FROM group_dm_members m WHERE m.group_id=group_dm_channels.id AND m.user_id<>$2)",
            2,
        ),
        (
            "UPDATE group_dm_channels SET owner_id=(SELECT user_id FROM group_dm_members m WHERE m.group_id=group_dm_channels.id AND m.user_id<>$1 ORDER BY joined_at,user_id LIMIT 1) WHERE owner_id=$2",
            2,
        ),
        (
            "UPDATE group_dm_channels SET key_epoch=key_epoch+1,updated_at=CURRENT_TIMESTAMP WHERE EXISTS(SELECT 1 FROM group_dm_members m WHERE m.group_id=group_dm_channels.id AND m.user_id=$1)",
            1,
        ),
        ("DELETE FROM group_dm_reactions WHERE user_id=$1", 1),
        ("DELETE FROM group_dm_reads WHERE user_id=$1", 1),
        ("DELETE FROM group_dm_members WHERE user_id=$1", 1),
    ] {
        exec_owner(tx, sql, binds, owner).await?;
    }
    for sql in PRIVATE_DELETES {
        exec_owner(tx, sql, 1, owner).await?;
    }
    for (sql, binds) in [
        (
            "DELETE FROM friendship_anniversary_deliveries WHERE recipient_id=$1 OR friendship_id IN (\n\t\tSELECT id FROM friendships WHERE user_id=$2 OR friend_id=$3)",
            3,
        ),
        (
            "DELETE FROM stream_start_deliveries WHERE recipient_id=$1 OR actor_id=$2",
            2,
        ),
        (
            "DELETE FROM friendships WHERE user_id=$1 OR friend_id=$2",
            2,
        ),
        (
            "DELETE FROM notifications WHERE user_id=$1 OR actor_id=$2",
            2,
        ),
        (
            "UPDATE audit_logs SET actor_snapshot=NULL,metadata='{}' WHERE actor_user_id=$1",
            1,
        ),
        (
            "UPDATE audit_logs SET target_snapshot=NULL,metadata='{}' WHERE target_user_id=$1",
            1,
        ),
    ] {
        exec_owner(tx, sql, binds, owner).await?;
    }
    sqlx::query("UPDATE auth_sessions SET revoked_at=COALESCE(revoked_at,$1),user_agent='',client_type='unknown' WHERE user_id=$2")
        .bind(now)
        .bind(owner)
        .execute(&mut **tx)
        .await?;
    exec_owner(tx, "DELETE FROM auth_sessions WHERE user_id=$1", 1, owner).await?;
    sqlx::query(
        "INSERT INTO account_lifecycle(user_id,disabled_at,version) VALUES($1,$2,1) \
         ON CONFLICT(user_id) DO UPDATE SET disabled_at=excluded.disabled_at,version=account_lifecycle.version+1",
    )
    .bind(owner)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    exec_owner(
        tx,
        "UPDATE users SET email=NULL,email_verified_at=NULL WHERE id=$1",
        1,
        owner,
    )
    .await?;
    let done = sqlx::query(
        "UPDATE users SET username='deleted_'||$1,display_name='Deleted User',\n\
         avatar_url=NULL,avatar_animated_url=NULL,banner_url=NULL,banner_animated_url=NULL,wallpaper_url=NULL,bio=NULL,pronouns=NULL,accent_color=NULL,\n\
         password_hash='!deleted!',status='offline',pref_status='offline',custom_status=NULL,owner_user_id=NULL,\n\
         last_seen_at=NULL,last_voice_activity=NULL,language='en',dm_privacy='friends_only',\n\
         created_at='1970-01-01 00:00:00',token_version=token_version+1,deleted_at=$2 WHERE id=$3 AND password_hash=$4 AND deleted_at IS NULL",
    )
    .bind(random_hex(16))
    .bind(now)
    .bind(owner)
    .bind(expected_hash)
    .execute(&mut **tx)
    .await?;
    if done.rows_affected() != 1 {
        return Err(AnonymizeError::Unauthorized);
    }
    Ok(())
}

/// anonymizeMusicRequesterTx.
async fn anonymize_music_requester(
    tx: &mut Transaction<'_, Postgres>,
    owner: &str,
) -> Result<(), AnonymizeError> {
    sqlx::query("UPDATE music_sessions SET revision=revision WHERE 0=1")
        .execute(&mut **tx)
        .await?;
    let rows = sqlx::query("SELECT channel_id,queue_json FROM music_sessions")
        .fetch_all(&mut **tx)
        .await?;
    let mut updates = Vec::new();
    for r in &rows {
        let (channel, raw): (String, String) = (r.try_get(0)?, r.try_get(1)?);
        if let Some(next) = strip_music_requester(&raw, owner)? {
            updates.push((channel, next));
        }
    }
    for (channel, raw) in updates {
        sqlx::query("UPDATE music_sessions SET queue_json=$1 WHERE channel_id=$2")
            .bind(raw)
            .bind(channel)
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}

const DELETED_NAME: &str = "Deleted User";

/// stripMusicRequesterJSON: Some(new queue) when an entry of `owner` was
/// renamed. Entries are re-encoded as json.Marshal does with RawMessage:
/// compacted, HTML-escaped, and a changed entry's keys sorted.
fn strip_music_requester(raw: &str, owner: &str) -> Result<Option<String>, AnonymizeError> {
    match parse_document(raw.as_bytes()) {
        Some(Value::Array(_)) => {}
        Some(Value::Null) => return Ok(None),
        _ => return Err(AnonymizeError::BadMusicQueue),
    }
    // A JSON string's value; None for anything else.
    let text = |v: &str| match parse_document(v.as_bytes()) {
        Some(Value::Str(s)) => Some(s),
        _ => None,
    };
    let compacted = compact(raw);
    let entries = split_top(&compacted);
    let mut changed = false;
    let mut out = Vec::with_capacity(entries.len());
    for entry in entries {
        if entry == "null" {
            out.push(entry.to_string());
            continue;
        }
        if !entry.starts_with('{') {
            return Err(AnonymizeError::BadMusicQueue);
        }
        // map[string]json.RawMessage: decoded keys, last duplicate wins.
        let mut fields: std::collections::BTreeMap<String, String> = Default::default();
        for member in split_top(entry) {
            let (k, v) = split_member(member);
            let key = text(k).ok_or(AnonymizeError::BadMusicQueue)?;
            fields.insert(key, v.to_string());
        }
        let id = fields.get("requested_by_user_id").and_then(|v| text(v));
        if id.as_deref() != Some(owner) {
            out.push(entry.to_string());
            continue;
        }
        let name = fields
            .get("requested_by_name")
            .and_then(|v| text(v))
            .unwrap_or_default();
        if name == DELETED_NAME {
            out.push(entry.to_string());
            continue;
        }
        fields.insert("requested_by_name".into(), format!("\"{DELETED_NAME}\""));
        let members: Vec<String> = fields
            .iter()
            .map(|(k, v)| format!("{}:{v}", crate::goresp::json_string(k)))
            .collect();
        out.push(format!("{{{}}}", members.join(",")));
        changed = true;
    }
    if !changed {
        return Ok(None);
    }
    Ok(Some(format!("[{}]", out.join(","))))
}

/// encoding/json compact with HTML escaping, for valid JSON.
fn compact(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let (mut in_str, mut escaped) = (false, false);
    for c in raw.chars() {
        if in_str {
            out.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_str = false;
            }
        } else if c == '"' {
            in_str = true;
            out.push(c);
        } else if !matches!(c, ' ' | '\t' | '\n' | '\r') {
            out.push(c);
        }
    }
    crate::goresp::go_escape(out)
}

/// The elements of a compacted array or the members of a compacted object.
fn split_top(s: &str) -> Vec<&str> {
    let inner = &s[1..s.len() - 1];
    let mut parts = Vec::new();
    if inner.is_empty() {
        return parts;
    }
    let (mut depth, mut in_str, mut escaped, mut start) = (0i32, false, false, 0);
    for (i, c) in inner.char_indices() {
        if in_str {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_str = false;
            }
            continue;
        }
        match c {
            '"' => in_str = true,
            '[' | '{' => depth += 1,
            ']' | '}' => depth -= 1,
            ',' if depth == 0 => {
                parts.push(&inner[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&inner[start..]);
    parts
}

/// `"key":value` of a compacted object member.
fn split_member(m: &str) -> (&str, &str) {
    let (mut in_str, mut escaped) = (false, false);
    for (i, c) in m.char_indices() {
        if in_str {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_str = false;
            }
        } else if c == '"' {
            in_str = true;
        } else if c == ':' {
            return (&m[..i], &m[i + 1..]);
        }
    }
    (m, "")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn music_queue_retirement_like_go() {
        let raw = r#"[ {"z":1, "requested_by_user_id":"u1","requested_by_name":"A<b>","t":1.50},
            {"requested_by_user_id":"u2","requested_by_name":"B"}, null ]"#;
        assert_eq!(
            strip_music_requester(raw, "u1").unwrap().as_deref(),
            Some(
                r#"[{"requested_by_name":"Deleted User","requested_by_user_id":"u1","t":1.50,"z":1},{"requested_by_user_id":"u2","requested_by_name":"B"},null]"#
            )
        );
        assert!(strip_music_requester(raw, "u3").unwrap().is_none());
        assert!(strip_music_requester("null", "u1").unwrap().is_none());
        assert!(strip_music_requester("[1]", "u1").is_err());
        // Go 1.26 output for a duplicate key and an escaped value.
        let dup = r#"[{"a":"x&y","requested_by_user_id":"u1","a":[1, 2]}]"#;
        assert_eq!(
            strip_music_requester(dup, "u1").unwrap().as_deref(),
            Some(r#"[{"a":[1,2],"requested_by_name":"Deleted User","requested_by_user_id":"u1"}]"#)
        );
        let done = r#"[{"requested_by_user_id":"u1","requested_by_name":"Deleted User"}]"#;
        assert!(strip_music_requester(done, "u1").unwrap().is_none());
    }

    /// A stored queue as deep as encoding/json reads (serde_json stops at
    /// 128), and one level deeper.
    #[test]
    fn a_deep_music_queue_is_retired_like_go() {
        use crate::gojson::tests::{nested, on_small_stack};
        for (levels, ok) in [(200, true), (9_998, true), (9_999, false)] {
            let raw = format!(
                r#"[{{"requested_by_user_id":"u1","x":{}}}]"#,
                nested("arrays", levels)
            );
            let got = on_small_stack(move || strip_music_requester(&raw, "u1"));
            assert_eq!(matches!(got, Ok(Some(_))), ok, "{levels}");
        }
    }
}
