//! repository/voice_access.go (the PostgreSQL branch) and the LiveKit
//! instance reads of sqlite_livekit_*.go the voice paths use.
use crate::db::wrap;
use crate::logx::err_text;

use crate::servers::perm;
use sqlx::postgres::PgRow;
use sqlx::{PgPool, Row};

/// models.VoiceAdmission: the channel, the caller's membership and timeout
/// and the effective channel permissions.
#[derive(Clone, Debug)]
pub struct Admission {
    pub channel_id: String,
    pub server_id: String,
    pub kind: String,
    pub user_limit: i64,
    pub member: bool,
    pub timed_out: bool,
    pub permissions: i64,
}

/// models.LiveKitInstance, the fields the voice paths read.
#[derive(Clone, Debug, Default)]
pub struct Instance {
    pub id: String,
    pub url: String,
    pub api_key: String,
    pub api_secret: String,
    pub is_platform_managed: bool,
    pub auto_switch_enabled: bool,
    pub monthly_quota_minutes: i64,
    pub switch_threshold_minutes: i64,
}

const ADMISSION: &str = "SELECT c.id, c.server_id, c.type, c.user_limit,
		EXISTS (SELECT 1 FROM server_members m WHERE m.server_id=c.server_id AND m.user_id=$1) AS member,
		EXISTS (SELECT 1 FROM member_timeouts t WHERE t.server_id=c.server_id AND t.user_id=$2 AND t.expires_at>CURRENT_TIMESTAMP) AS timed_out,
		COALESCE(bit_or(r.permissions),0) AS base_bits, COALESCE(bit_or(o.allow),0) AS allow_bits, COALESCE(bit_or(o.deny),0) AS deny_bits
		FROM channels c
		LEFT JOIN user_roles ur ON ur.server_id=c.server_id AND ur.user_id=$3
		LEFT JOIN roles r ON r.id=ur.role_id AND r.server_id=c.server_id
		LEFT JOIN channel_permissions o ON o.channel_id=c.id AND o.role_id=r.id
		WHERE c.id=$4 GROUP BY c.id, c.server_id, c.type, c.user_limit";

fn scan_admission(r: &PgRow) -> Result<Admission, sqlx::Error> {
    Ok(Admission {
        channel_id: r.try_get(0)?,
        server_id: r.try_get(1)?,
        kind: r.try_get(2)?,
        user_limit: r.try_get::<Option<i64>, _>(3)?.unwrap_or(0),
        member: r.try_get(4)?,
        timed_out: r.try_get(5)?,
        permissions: perm::effective_channel(r.try_get(6)?, r.try_get(7)?, r.try_get(8)?),
    })
}

/// VoiceAdmission: None for an unknown channel (pkg.ErrNotFound).
pub async fn admission(
    pool: &PgPool,
    user: &str,
    channel: &str,
) -> Result<Option<Admission>, sqlx::Error> {
    let row = sqlx::query(ADMISSION)
        .bind(user)
        .bind(user)
        .bind(user)
        .bind(channel)
        .fetch_optional(pool)
        .await?;
    row.as_ref().map(scan_admission).transpose()
}

/// VoiceTokenAccess: the admission, the server's LiveKit instance and the
/// instance's usage this month; None when the channel or instance is
/// missing (pkg.ErrNotFound).
pub async fn token_access(
    pool: &PgPool,
    user: &str,
    channel: &str,
) -> Result<Option<(Admission, Instance, i64)>, sqlx::Error> {
    let (year, month, _) = super::localtime::today();
    let sql = format!(
        "WITH a AS ({ADMISSION})
	SELECT a.*, i.id,i.url,i.api_key,i.api_secret,i.is_platform_managed<>0,i.auto_switch_enabled<>0,
	i.monthly_quota_minutes,i.switch_threshold_minutes,COALESCE(u.used_seconds,0)
	FROM a JOIN servers s ON s.id=a.server_id
	JOIN livekit_instances i ON i.id=s.livekit_instance_id
	LEFT JOIN livekit_monthly_usage u ON u.instance_id=i.id AND u.year=$5 AND u.month=$6"
    );
    let row = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(user)
        .bind(user)
        .bind(user)
        .bind(channel)
        .bind(year)
        .bind(i64::from(month))
        .fetch_optional(pool)
        .await?;
    let Some(r) = row else { return Ok(None) };
    let a = scan_admission(&r)?;
    let inst = Instance {
        id: r.try_get(9)?,
        url: r.try_get(10)?,
        api_key: r.try_get(11)?,
        api_secret: r.try_get(12)?,
        is_platform_managed: r.try_get(13)?,
        auto_switch_enabled: r.try_get(14)?,
        monthly_quota_minutes: r.try_get(15)?,
        switch_threshold_minutes: r.try_get(16)?,
    };
    Ok(Some((a, inst, r.try_get(17)?)))
}

const INSTANCE: &str = "livekit_instances.id, livekit_instances.url, livekit_instances.api_key, livekit_instances.api_secret, livekit_instances.is_platform_managed<>0,
	livekit_instances.auto_switch_enabled<>0, livekit_instances.monthly_quota_minutes, livekit_instances.switch_threshold_minutes";

fn scan_instance(r: &PgRow) -> Result<Instance, sqlx::Error> {
    Ok(Instance {
        id: r.try_get(0)?,
        url: r.try_get(1)?,
        api_key: r.try_get(2)?,
        api_secret: r.try_get(3)?,
        is_platform_managed: r.try_get(4)?,
        auto_switch_enabled: r.try_get(5)?,
        monthly_quota_minutes: r.try_get(6)?,
        switch_threshold_minutes: r.try_get(7)?,
    })
}

/// GetByServerID: None is pkg.ErrNotFound.
pub async fn instance_by_server(
    pool: &PgPool,
    server: &str,
) -> Result<Option<Instance>, sqlx::Error> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {INSTANCE}
		FROM livekit_instances
		INNER JOIN servers s ON s.livekit_instance_id = livekit_instances.id
		WHERE s.id = $1"
    )))
    .bind(server)
    .fetch_optional(pool)
    .await
    .map_err(wrap("failed to get livekit instance by server"))?;
    row.as_ref().map(scan_instance).transpose()
}

/// GetNextAutoSwitchInstance.
pub async fn next_auto_switch(
    pool: &PgPool,
    current: &str,
) -> Result<Option<Instance>, sqlx::Error> {
    let (year, month, _) = super::localtime::today();
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {INSTANCE}, (SELECT COUNT(*) FROM servers WHERE livekit_instance_id = livekit_instances.id) AS server_count
		FROM livekit_instances
		LEFT JOIN livekit_monthly_usage u
		  ON u.instance_id = livekit_instances.id
		  AND u.year = $1
		  AND u.month = $2
		WHERE livekit_instances.id != $3
		  AND livekit_instances.is_platform_managed = 1
		  AND livekit_instances.auto_switch_enabled = 1
		  AND (
		    (monthly_quota_minutes - switch_threshold_minutes) * 60
		    > COALESCE(u.used_seconds, 0)
		  )
		  AND (
		    livekit_instances.max_servers = 0
		    OR (SELECT COUNT(*) FROM servers WHERE livekit_instance_id = livekit_instances.id) < livekit_instances.max_servers
		  )
		ORDER BY priority ASC, server_count ASC
		LIMIT 1"
    )))
    .bind(year)
    .bind(i64::from(month))
    .bind(current)
    .fetch_optional(pool)
    .await.map_err(wrap("failed to get next auto-switch instance"))?;
    row.as_ref().map(scan_instance).transpose()
}

/// voiceVisibleUsersQuery: per channel, the online members who can view it.
pub async fn visible_users_by_channel(
    pool: &PgPool,
    server: &str,
    channels: &[String],
    online: &[String],
) -> Result<std::collections::HashMap<String, Vec<String>>, sqlx::Error> {
    let mut out = std::collections::HashMap::new();
    if channels.is_empty() || online.is_empty() {
        return Ok(out);
    }
    let rows = sqlx::query(
        "SELECT c.id,v.user_id,v.base,v.allow,v.deny
	FROM channels c
	CROSS JOIN LATERAL (SELECT m.user_id,bit_or(r.permissions) AS base,COALESCE(bit_or(o.allow),0) AS allow,COALESCE(bit_or(o.deny),0) AS deny
		FROM server_members m
		JOIN user_roles ur ON ur.user_id=m.user_id AND ur.server_id=m.server_id
		JOIN roles r ON r.id=ur.role_id AND r.server_id=m.server_id
		LEFT JOIN channel_permissions o ON o.channel_id=c.id AND o.role_id=r.id
		WHERE m.server_id=$1 AND m.user_id=ANY($2) GROUP BY m.user_id) v
	WHERE c.server_id=$3 AND c.id=ANY($4) AND c.type='voice'",
    )
    .bind(server)
    .bind(online)
    .bind(server)
    .bind(channels)
    .fetch_all(pool)
    .await?;
    for r in &rows {
        let channel: String = r.try_get(0)?;
        let user: String = r.try_get(1)?;
        let p = perm::effective_channel(r.try_get(2)?, r.try_get(3)?, r.try_get(4)?);
        if perm::has(p, perm::VIEW_CHANNEL) {
            out.entry(channel).or_insert_with(Vec::new).push(user);
        }
    }
    Ok(out)
}

/// IsActive of the member timeout repository.
pub async fn timed_out(pool: &PgPool, server: &str, user: &str) -> Result<bool, sqlx::Error> {
    let row: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM member_timeouts
		 WHERE server_id = $1 AND user_id = $2
		   AND expires_at > CURRENT_TIMESTAMP
		 LIMIT 1",
    )
    .bind(server)
    .bind(user)
    .fetch_optional(pool)
    .await
    .map_err(wrap("check member_timeout active"))?;
    Ok(row.is_some())
}

/// banRepo.Exists.
pub async fn banned(pool: &PgPool, server: &str, user: &str) -> Result<bool, sqlx::Error> {
    let row: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM bans
		WHERE server_id = $1 AND user_id = $2
		  AND (expires_at IS NULL OR expires_at > CURRENT_TIMESTAMP)
		LIMIT 1",
    )
    .bind(server)
    .bind(user)
    .fetch_optional(pool)
    .await
    .map_err(wrap("failed to check ban existence"))?;
    Ok(row.is_some())
}

/// The channel facts the voice paths read: (server, type, name).
pub async fn channel(
    pool: &PgPool,
    channel: &str,
) -> Result<Option<(String, String, String)>, sqlx::Error> {
    sqlx::query_as("SELECT server_id, type, name FROM channels WHERE id = $1")
        .bind(channel)
        .fetch_optional(pool)
        .await
        .map_err(wrap("failed to get channel by id"))
}

/// ResolveChannelPermissions.
pub async fn channel_perms(pool: &PgPool, user: &str, channel: &str) -> Result<i64, String> {
    let mut conn = pool.acquire().await.map_err(|e| err_text(&e))?;
    crate::servers::overrides::resolve_channel(&mut conn, user, channel).await
}

/// currentVoicePermissions (ResolveChannelPermissionsFresh): the uncached
/// read behind Go's invalidation fence. Only for the sites where Go calls
/// currentVoicePermissions; the others keep `channel_perms`.
pub async fn channel_perms_fresh(
    pool: &PgPool,
    user: &str,
    channel: &str,
) -> Result<i64, crate::permcache::FreshError> {
    let mut conn = pool
        .acquire()
        .await
        .map_err(|e| crate::permcache::FreshError::Read(err_text(&e)))?;
    crate::permcache::channel_fresh(&mut conn, user, channel).await
}
