//! repository/sqlite_friendship.go, sqlite_friendship_block.go, the
//! notification and e-mail-queue writes a friendship makes, and the pending
//! DM acceptance of sqlite_dm_channels.go, on PostgreSQL.

use crate::auth::repo::{DbResult, random_hex};
use crate::db::wrap;
use crate::epoch_micros;
use crate::goresp::{Obj, json_string};
use crate::gotime::rfc3339_nano;
use sha2::{Digest, Sha256};
use sqlx::postgres::PgRow;
use sqlx::{AssertSqlSafe, Connection, PgConnection, Row};

/// A microsecond epoch value bound as a timestamptz, exactly.
macro_rules! at_micros {
    ($n:literal) => {
        concat!(
            "(TIMESTAMPTZ 'epoch' + $",
            $n,
            "::bigint * INTERVAL '1 microsecond')"
        )
    };
}

/// models.Friendship.
pub struct Friendship {
    pub id: String,
    pub user_id: String,
    pub friend_id: String,
    pub status: String,
    /// Microseconds since the epoch.
    pub created_at: i64,
}

impl Friendship {
    fn from_row(r: &PgRow) -> DbResult<Self> {
        Ok(Friendship {
            id: r.try_get(0)?,
            user_id: r.try_get(1)?,
            friend_id: r.try_get(2)?,
            status: r.try_get(3)?,
            created_at: r.try_get(4)?,
        })
    }
}

/// models.FriendshipWithUser.
pub struct FriendView {
    pub id: String,
    pub status: String,
    /// time.Time JSON content.
    pub created_at: String,
    pub user_id: String,
    pub username: String,
    pub display_name: Option<String>,
    pub avatar_url: Option<String>,
    pub user_status: String,
    pub user_custom_status: Option<String>,
}

impl FriendView {
    pub fn to_json(&self) -> String {
        Obj::new()
            .str("id", &self.id)
            .str("status", &self.status)
            .str("created_at", &self.created_at)
            .str("user_id", &self.user_id)
            .str("username", &self.username)
            .opt_str("display_name", self.display_name.as_deref())
            .opt_str("avatar_url", self.avatar_url.as_deref())
            .str("user_status", &self.user_status)
            .opt_str("user_custom_status", self.user_custom_status.as_deref())
            .finish()
    }

    /// The rows of the list queries: display_name "" becomes null.
    fn from_row(r: &PgRow) -> DbResult<Self> {
        let display: String = r.try_get(5)?;
        Ok(FriendView {
            id: r.try_get(0)?,
            status: r.try_get(1)?,
            created_at: rfc3339_nano(r.try_get(2)?),
            user_id: r.try_get(3)?,
            username: r.try_get(4)?,
            display_name: (!display.is_empty()).then_some(display),
            avatar_url: r.try_get(6)?,
            user_status: r.try_get(7)?,
            user_custom_status: r.try_get(8)?,
        })
    }
}

pub fn list_json(items: &[FriendView]) -> String {
    let parts: Vec<String> = items.iter().map(FriendView::to_json).collect();
    format!("[{}]", parts.join(","))
}

const FRIENDSHIP_COLUMNS: &str = concat!(
    "id, user_id, friend_id, status, ",
    epoch_micros!("created_at")
);

pub async fn by_id(db: &mut PgConnection, id: &str) -> DbResult<Option<Friendship>> {
    let sql = format!("SELECT {FRIENDSHIP_COLUMNS} FROM friendships WHERE id = $1");
    let row = sqlx::query(AssertSqlSafe(sql))
        .bind(id)
        .fetch_optional(db)
        .await
        .map_err(wrap("friendship get by id"))?;
    row.as_ref().map(Friendship::from_row).transpose()
}

/// GetByPair: direction-agnostic, a block first, then the caller's own row.
pub async fn by_pair(db: &mut PgConnection, a: &str, b: &str) -> DbResult<Option<Friendship>> {
    let sql = format!(
        "SELECT {FRIENDSHIP_COLUMNS} FROM friendships \
         WHERE (user_id = $1 AND friend_id = $2) OR (user_id = $3 AND friend_id = $4) \
         ORDER BY CASE WHEN status = 'blocked' THEN 0 ELSE 1 END, \
         CASE WHEN user_id = $5 THEN 0 ELSE 1 END, id LIMIT 1"
    );
    let row = sqlx::query(AssertSqlSafe(sql))
        .bind(a)
        .bind(b)
        .bind(b)
        .bind(a)
        .bind(a)
        .fetch_optional(db)
        .await
        .map_err(wrap("friendship get by pair"))?;
    row.as_ref().map(Friendship::from_row).transpose()
}

const VIEW_COLUMNS: &str = concat!(
    "f.id, f.status, ",
    epoch_micros!("f.created_at"),
    " AS created_at, u.id, u.username, COALESCE(u.display_name, ''), u.avatar_url, u.status, u.custom_status"
);

async fn views(
    db: &mut PgConnection,
    sql: &str,
    user: &str,
    binds: usize,
    context: &'static str,
) -> DbResult<Vec<FriendView>> {
    let mut q = sqlx::query(AssertSqlSafe(sql.to_string()));
    for _ in 0..binds {
        q = q.bind(user);
    }
    q.fetch_all(db)
        .await
        .map_err(wrap(context))?
        .iter()
        .map(FriendView::from_row)
        .collect()
}

pub async fn list_friends(db: &mut PgConnection, user: &str) -> DbResult<Vec<FriendView>> {
    let sql = format!(
        "SELECT {VIEW_COLUMNS} FROM friendships f JOIN users u ON u.id = f.friend_id \
         WHERE f.user_id = $1 AND f.status = 'accepted' \
         UNION \
         SELECT {VIEW_COLUMNS} FROM friendships f JOIN users u ON u.id = f.user_id \
         WHERE f.friend_id = $2 AND f.status = 'accepted' \
         ORDER BY created_at DESC"
    );
    views(db, &sql, user, 2, "friendship list friends").await
}

/// ListIncoming, ListOutgoing and ListBlocked.
pub async fn list_by(
    db: &mut PgConnection,
    user: &str,
    join_on: &str,
    match_col: &str,
    status: &str,
) -> DbResult<Vec<FriendView>> {
    let sql = format!(
        "SELECT {VIEW_COLUMNS} FROM friendships f JOIN users u ON u.id = f.{join_on} \
         WHERE f.{match_col} = $1 AND f.status = '{status}' ORDER BY f.created_at DESC"
    );
    views(db, &sql, user, 1, "friendship list").await
}

pub async fn create(db: &mut PgConnection, f: &Friendship, now_micros: i64) -> DbResult<()> {
    sqlx::query(concat!(
        "INSERT INTO friendships (id, user_id, friend_id, status, created_at, updated_at) VALUES ($1, $2, $3, $4, ",
        at_micros!("5"),
        ", ",
        at_micros!("5"),
        ")"
    ))
    .bind(&f.id)
    .bind(&f.user_id)
    .bind(&f.friend_id)
    .bind(&f.status)
    .bind(now_micros)
    .execute(db)
    .await.map_err(wrap("friendship create"))?;
    Ok(())
}

/// UpdateStatus: false is pkg.ErrNotFound. `accepted_text` is Go's
/// RFC3339Nano string, which PostgreSQL parses itself.
pub async fn update_status(
    db: &mut PgConnection,
    id: &str,
    status: &str,
    now_micros: i64,
    accepted_text: &str,
    day: &str,
) -> DbResult<bool> {
    let done = sqlx::query(concat!(
        "UPDATE friendships SET status = $1, updated_at = ",
        at_micros!("2"),
        ", accepted_at = CASE WHEN $3 = 'accepted' THEN COALESCE(accepted_at, $4::timestamptz) ELSE accepted_at END, \
         anniversary_day = CASE WHEN $5 = 'accepted' THEN COALESCE(anniversary_day, $6) ELSE anniversary_day END \
         WHERE id = $7"
    ))
    .bind(status)
    .bind(now_micros)
    .bind(status)
    .bind(accepted_text)
    .bind(status)
    .bind(day)
    .bind(id)
    .execute(db)
    .await.map_err(wrap("friendship update status"))?;
    Ok(done.rows_affected() > 0)
}

/// Delete: false is pkg.ErrNotFound.
pub async fn delete(db: &mut PgConnection, id: &str) -> DbResult<bool> {
    let mut tx = db.begin().await?;
    sqlx::query("DELETE FROM friendship_anniversary_deliveries WHERE friendship_id=$1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    let n = sqlx::query("DELETE FROM friendships WHERE id=$1")
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(wrap("friendship delete"))?
        .rows_affected();
    tx.commit().await?;
    Ok(n > 0)
}

/// DeleteByPair: false is pkg.ErrNotFound.
pub async fn delete_by_pair(db: &mut PgConnection, a: &str, b: &str) -> DbResult<bool> {
    let mut tx = db.begin().await?;
    sqlx::query(
        "DELETE FROM friendship_anniversary_deliveries WHERE friendship_id IN (\
         SELECT id FROM friendships WHERE (user_id=$1 AND friend_id=$2) OR (user_id=$3 AND friend_id=$4))",
    )
    .bind(a)
    .bind(b)
    .bind(b)
    .bind(a)
    .execute(&mut *tx)
    .await?;
    let n = sqlx::query("DELETE FROM friendships WHERE (user_id=$1 AND friend_id=$2) OR (user_id=$3 AND friend_id=$4)")
        .bind(a)
        .bind(b)
        .bind(b)
        .bind(a)
        .execute(&mut *tx)
        .await.map_err(wrap("friendship delete by pair"))?
        .rows_affected();
    tx.commit().await?;
    Ok(n > 0)
}

/// lockDMCreationPair's PostgreSQL key: the first eight bytes of
/// sha256(json ["hichat.dm.create-block.v1", low, high]) as a signed int.
pub fn dm_pair_lock_key(a: &str, b: &str) -> i64 {
    let (lo, hi) = if a > b { (b, a) } else { (a, b) };
    let encoded = format!(
        "[\"hichat.dm.create-block.v1\",{},{}]",
        json_string(lo),
        json_string(hi)
    );
    let hash = Sha256::digest(encoded.as_bytes());
    i64::from_be_bytes(hash[..8].try_into().expect("eight bytes"))
}

pub enum BlockOutcome {
    /// Committed; true when a friendship or request was removed.
    Blocked(bool),
    /// The insert hit an existing directed row: "user already blocked".
    AlreadyBlocked,
}

/// CreateBlockAtomic.
pub async fn create_block(
    db: &mut PgConnection,
    id: &str,
    blocker: &str,
    target: &str,
    now_micros: i64,
) -> DbResult<BlockOutcome> {
    let mut tx = db.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(dm_pair_lock_key(blocker, target))
        .execute(&mut *tx)
        .await?;
    let pair = "(user1_id = $1 AND user2_id = $2) OR (user1_id = $3 AND user2_id = $4)";
    sqlx::query(AssertSqlSafe(format!(
        "UPDATE dm_channels SET status = status WHERE {pair}"
    )))
    .bind(blocker)
    .bind(target)
    .bind(target)
    .bind(blocker)
    .execute(&mut *tx)
    .await?;
    let rel = "status <> 'blocked' AND ((user_id = $1 AND friend_id = $2) OR (user_id = $3 AND friend_id = $4))";
    sqlx::query(AssertSqlSafe(format!(
        "DELETE FROM friendship_anniversary_deliveries WHERE friendship_id IN (SELECT id FROM friendships WHERE {rel})"
    )))
    .bind(blocker)
    .bind(target)
    .bind(target)
    .bind(blocker)
    .execute(&mut *tx)
    .await?;
    let removed = sqlx::query(AssertSqlSafe(format!(
        "DELETE FROM friendships WHERE {rel}"
    )))
    .bind(blocker)
    .bind(target)
    .bind(target)
    .bind(blocker)
    .execute(&mut *tx)
    .await?
    .rows_affected()
        > 0;
    let inserted = sqlx::query(concat!(
        "INSERT INTO friendships (id, user_id, friend_id, status, created_at, updated_at) VALUES ($1, $2, $3, 'blocked', ",
        at_micros!("4"),
        ", ",
        at_micros!("4"),
        ") ON CONFLICT(user_id, friend_id) DO NOTHING"
    ))
    .bind(id)
    .bind(blocker)
    .bind(target)
    .bind(now_micros)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if inserted != 1 {
        return Ok(BlockOutcome::AlreadyBlocked);
    }
    tx.commit().await?;
    Ok(BlockOutcome::Blocked(removed))
}

/// NotificationRepository.Create for a friend_request row; its id and
/// payload.
pub async fn create_friend_request_notification(
    db: &mut PgConnection,
    target: &str,
    actor: &str,
    friendship_id: &str,
) -> DbResult<(String, String)> {
    // fmt.Sprintf(`{"friendship_id":%q}`, id) over a uuid.
    let payload = format!("{{\"friendship_id\":\"{friendship_id}\"}}");
    let id = random_hex(8);
    sqlx::query(
        "INSERT INTO notifications (id, user_id, kind, actor_id, server_id, channel_id, message_id, dm_channel_id, payload) \
         VALUES ($1, $2, 'friend_request', $3, NULL, NULL, NULL, NULL, $4)",
    )
    .bind(&id)
    .bind(target)
    .bind(actor)
    .bind(&payload)
    .execute(db)
    .await.map_err(wrap("failed to create notification"))?;
    Ok((id, payload))
}

/// markUnreadByRef for one kind and reference column; the ids it settled.
pub async fn mark_request_read(
    db: &mut PgConnection,
    user: &str,
    kind: &str,
    ref_col: &str,
    reference: &str,
) -> DbResult<Vec<String>> {
    let ids: Vec<String> = sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT id FROM notifications WHERE user_id = $1 AND kind = '{kind}' AND {ref_col} = $2 AND read_at IS NULL"
    )))
    .bind(user)
    .bind(reference)
    .fetch_all(&mut *db)
    .await.map_err(wrap("failed to find request notifications"))?;
    if ids.is_empty() {
        return Ok(ids);
    }
    let placeholders: Vec<String> = (1..=ids.len()).map(|i| format!("${i}")).collect();
    let sql = format!(
        "UPDATE notifications SET read_at = CURRENT_TIMESTAMP WHERE read_at IS NULL AND id IN ({})",
        placeholders.join(",")
    );
    let mut q = sqlx::query(AssertSqlSafe(sql));
    for id in &ids {
        q = q.bind(id);
    }
    q.execute(db)
        .await
        .map_err(wrap("failed to mark request notifications as read"))?;
    Ok(ids)
}

/// EnqueueIfEligible for a friendship e-mail: Ok(false) when the recipient
/// is not eligible or the job already exists.
pub async fn enqueue_friend_email(
    db: &mut PgConnection,
    user: &str,
    friendship_id: &str,
    event: &str,
    subject: &str,
    body: &str,
) -> DbResult<bool> {
    let row = sqlx::query(
        "SELECT u.email,u.email_verified_at,p.data FROM users u LEFT JOIN user_preferences p ON p.user_id=u.id \
         WHERE u.id=$1 AND u.deleted_at IS NULL AND u.is_bot=0 \
         AND NOT EXISTS(SELECT 1 FROM account_lifecycle l WHERE l.user_id=u.id AND l.disabled_at IS NOT NULL)",
    )
    .bind(user)
    .fetch_optional(&mut *db)
    .await?;
    let Some(row) = row else { return Ok(false) };
    let address: Option<String> = row.try_get(0)?;
    let verified: Option<i64> = row.try_get(1)?;
    let raw: Option<String> = row.try_get(2)?;
    if address.is_none_or(|a| a.is_empty()) || verified.is_none() {
        return Ok(false);
    }
    if !super::policy::social_email_allowed(raw.as_deref()) {
        return Ok(false);
    }
    let done = sqlx::query(
        "INSERT INTO email_delivery_jobs(id,user_id,category,dedupe_key,subject,body_html,server_event_id,server_event_starts_at,expires_at,dm_message_id,friendship_id,friendship_event,next_attempt_at) \
         VALUES($1,$2,'social',$3,$4,$5,NULL,NULL,NULL,NULL,$6,$7,COALESCE(NULL,CURRENT_TIMESTAMP)) \
         ON CONFLICT(user_id,category,dedupe_key) DO NOTHING",
    )
    .bind(random_hex(8))
    .bind(user)
    .bind(format!("friend-{event}:{friendship_id}"))
    .bind(subject)
    .bind(body)
    .bind(friendship_id)
    .bind(event)
    .execute(db)
    .await?;
    Ok(done.rows_affected() > 0)
}

/// The raw stored preferences of sqlitePreferencesRepo.Get: "{}" without a row.
pub async fn preferences_raw(db: &mut PgConnection, user: &str) -> DbResult<String> {
    let raw: Option<String> =
        sqlx::query_scalar("SELECT data FROM user_preferences WHERE user_id = $1")
            .bind(user)
            .fetch_optional(db)
            .await
            .map_err(wrap("read preferences"))?;
    Ok(raw.unwrap_or_else(|| "{}".into()))
}

pub async fn member_server_ids(db: &mut PgConnection, user: &str) -> DbResult<Vec<String>> {
    sqlx::query_scalar("SELECT server_id FROM server_members WHERE user_id = $1")
        .bind(user)
        .fetch_all(db)
        .await
        .map_err(wrap("failed to get member server ids"))
}

/// GetUserServers, for the ids alone.
pub async fn user_server_ids(db: &mut PgConnection, user: &str) -> DbResult<Vec<String>> {
    sqlx::query_scalar(
        "SELECT s.id FROM servers s INNER JOIN server_members sm ON s.id = sm.server_id \
         WHERE sm.user_id = $1 ORDER BY sm.position ASC",
    )
    .bind(user)
    .fetch_all(db)
    .await
    .map_err(wrap("failed to get user servers"))
}

/// A pending DM channel of the pair: (id, user1, user2).
pub async fn pending_dm(
    db: &mut PgConnection,
    u1: &str,
    u2: &str,
) -> DbResult<Option<(String, String, String)>> {
    let row = sqlx::query("SELECT id, user1_id, user2_id, status FROM dm_channels WHERE user1_id = $1 AND user2_id = $2")
        .bind(u1)
        .bind(u2)
        .fetch_optional(db)
        .await.map_err(wrap("failed to get DM channel"))?;
    let Some(r) = row else { return Ok(None) };
    let status: String = r.try_get(3)?;
    if status != "pending" {
        return Ok(None);
    }
    Ok(Some((r.try_get(0)?, r.try_get(1)?, r.try_get(2)?)))
}

/// IsBlocked: a block in either direction.
pub async fn is_blocked(db: &mut PgConnection, a: &str, b: &str) -> DbResult<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM friendships WHERE status = 'blocked' \
         AND ((user_id = $1 AND friend_id = $2) OR (user_id = $3 AND friend_id = $4)))",
    )
    .bind(a)
    .bind(b)
    .bind(b)
    .bind(a)
    .fetch_one(db)
    .await
    .map_err(wrap("friendship is blocked check"))
}

/// AcceptPendingUnblocked.
pub async fn accept_pending_unblocked(db: &mut PgConnection, channel: &str) -> DbResult<bool> {
    let mut tx = db.begin().await?;
    sqlx::query("UPDATE dm_channels SET status = status WHERE id = $1")
        .bind(channel)
        .execute(&mut *tx)
        .await?;
    let n = sqlx::query(
        "UPDATE dm_channels SET status = 'accepted' WHERE id = $1 AND status = 'pending' AND NOT EXISTS (\
         SELECT 1 FROM friendships f WHERE f.status = 'blocked' AND \
         ((f.user_id = dm_channels.user1_id AND f.friend_id = dm_channels.user2_id) \
         OR (f.user_id = dm_channels.user2_id AND f.friend_id = dm_channels.user1_id)))",
    )
    .bind(channel)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    tx.commit().await?;
    Ok(n == 1)
}

/// uuid.New().String().
pub fn new_uuid() -> String {
    uuid::Uuid::new_v4().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dm_pair_lock_key_like_go() {
        // lockDMCreationPair's keys, printed by Go 1.26.
        assert_eq!(dm_pair_lock_key("b<", "a&"), -3_079_185_980_568_237_161);
        assert_eq!(dm_pair_lock_key("a&", "b<"), -3_079_185_980_568_237_161);
        assert_eq!(
            dm_pair_lock_key("5bdc7799500c38af", "099747933b8447c6"),
            -4_700_239_403_769_929_986
        );
    }
}
