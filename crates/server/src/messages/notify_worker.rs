//! The channel message notification worker
//! (services/channel_message_notification_worker.go) and the PostgreSQL
//! branch of its durable fan-out queue
//! (repository/sqlite_channel_message_notification_queue.go).
//!
//! A message send enqueues one job when some other server member opted in
//! (`notifications.channelMessageNotifications`, repo::enqueue_notification_job).
//! The worker takes one page of up to 100 opted-in members at a time, drops
//! those whose preferences decode otherwise, who ignore the author, or who
//! muted the channel, its parent or the server, or block or are blocked by
//! the author, then inserts the stable-id `system` rows and advances the
//! cursor in one transaction behind Go's advisory fences, rechecking the
//! channel ACL from rows read inside it. On PostgreSQL Go publishes the rows
//! through the channel outbox (the notifications trigger), so the worker
//! itself never broadcasts.
//!
//! Go also wakes the worker from a PostgreSQL LISTEN (the queue waker, not
//! ported): here the idle poll alone (200 ms, doubling to 5 s while idle)
//! picks the jobs up.

use super::prefs_decode;
use crate::goresp::json_string;
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool, Row};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::time::Duration;

/// ChannelMessageNotificationBatchSize.
pub const BATCH_SIZE: usize = 100;

const INCOMING_PAYLOAD: &str = r#"{"action":"incoming_message","source":"channel"}"#;

const NEXT_JOB: &str = "SELECT j.message_id,j.server_id,j.channel_id,j.actor_id,j.cursor_user_id,j.last_batch_at::text
 FROM channel_message_notification_jobs j JOIN messages m ON m.id=j.message_id AND m.channel_id=j.channel_id AND m.user_id=j.actor_id
 JOIN channels c ON c.id=j.channel_id AND c.server_id=j.server_id
 WHERE j.next_attempt_at<=CURRENT_TIMESTAMP
 ORDER BY j.last_batch_at ASC,j.created_at ASC,j.message_id ASC LIMIT 1";

const RECIPIENTS: &str = "SELECT sm.user_id FROM server_members sm JOIN user_preferences p ON p.user_id=sm.user_id
 JOIN users u ON u.id=sm.user_id AND u.deleted_at IS NULL
 WHERE sm.server_id=$1 AND sm.user_id>$2 AND sm.user_id<>$3 AND COALESCE((CASE WHEN pg_input_is_valid(p.data,'jsonb') THEN p.data::jsonb ELSE '{}'::jsonb END #> '{notifications,channelMessageNotifications}')='true'::jsonb,false)
 ORDER BY sm.user_id LIMIT $4";

const SUPPRESSED: &str = "SELECT sm.user_id,
 EXISTS(SELECT 1 FROM channel_mutes cm WHERE cm.user_id=sm.user_id AND cm.channel_id IN(c.id,c.parent_channel_id) AND (cm.muted_until IS NULL OR cm.muted_until>CURRENT_TIMESTAMP)),
 EXISTS(SELECT 1 FROM server_mutes mu WHERE mu.user_id=sm.user_id AND mu.server_id=c.server_id AND (mu.muted_until IS NULL OR mu.muted_until>CURRENT_TIMESTAMP)),
 EXISTS(SELECT 1 FROM friendships f WHERE f.status='blocked' AND ((f.user_id=sm.user_id AND f.friend_id=$1) OR (f.user_id=$2 AND f.friend_id=sm.user_id))),
 COALESCE((CASE WHEN pg_input_is_valid(p.data,'jsonb') THEN p.data::jsonb ELSE '{}'::jsonb END #> '{privacy,ignoredUsers}') ->> $3,'false')='true'
 FROM server_members sm JOIN channels c ON c.id=$4 JOIN user_preferences p ON p.user_id=sm.user_id
 WHERE sm.server_id=$5 AND sm.user_id IN (SELECT jsonb_array_elements_text($6::jsonb))";

const ADVANCE: &str = "UPDATE channel_message_notification_jobs SET cursor_user_id=$1,last_batch_at=CURRENT_TIMESTAMP,attempt_count=0,next_attempt_at=CURRENT_TIMESTAMP WHERE message_id=$2 AND cursor_user_id=$3 AND last_batch_at=$4::timestamptz";

const INSERT: &str = "INSERT INTO notifications(id,user_id,kind,actor_id,server_id,channel_id,message_id,payload)
 SELECT $1,$2,'system',$3,$4,$5,$6,$7 WHERE EXISTS(
 SELECT 1 FROM messages m JOIN channels c ON c.id=m.channel_id JOIN server_members sm ON sm.server_id=c.server_id AND sm.user_id=$8
 JOIN users u ON u.id=sm.user_id AND u.deleted_at IS NULL
 JOIN user_preferences p ON p.user_id=sm.user_id WHERE m.id=$9 AND m.channel_id=$10 AND m.user_id=$11
 AND COALESCE((CASE WHEN pg_input_is_valid(p.data,'jsonb') THEN p.data::jsonb ELSE '{}'::jsonb END #> '{notifications,channelMessageNotifications}')='true'::jsonb,false)
 AND NOT EXISTS(SELECT 1 FROM channel_mutes cm WHERE cm.user_id=sm.user_id AND cm.channel_id IN (c.id,c.parent_channel_id) AND (cm.muted_until IS NULL OR cm.muted_until>CURRENT_TIMESTAMP))
 AND NOT EXISTS(SELECT 1 FROM server_mutes smu WHERE smu.user_id=sm.user_id AND smu.server_id=c.server_id AND (smu.muted_until IS NULL OR smu.muted_until>CURRENT_TIMESTAMP))
 AND NOT EXISTS(SELECT 1 FROM friendships f WHERE f.status='blocked' AND ((f.user_id=sm.user_id AND f.friend_id=m.user_id) OR (f.user_id=m.user_id AND f.friend_id=sm.user_id)))
 AND COALESCE((CASE WHEN pg_input_is_valid(p.data,'jsonb') THEN p.data::jsonb ELSE '{}'::jsonb END #> '{privacy,ignoredUsers}') ->> $12,'false') <> 'true'
 AND NOT EXISTS(SELECT 1 FROM notifications old WHERE old.user_id=sm.user_id AND old.message_id=m.id AND old.kind IN ('mention','reply')))
 ON CONFLICT(id) DO NOTHING";

const FAIL: &str = "UPDATE channel_message_notification_jobs SET attempt_count=attempt_count+1,
 next_attempt_at=CURRENT_TIMESTAMP + (LEAST(300,(1::bigint << LEAST(attempt_count,8))) * INTERVAL '1 second')
 WHERE message_id=$1 AND cursor_user_id=$2 AND last_batch_at=$3::timestamptz";

/// ChannelMessageNotificationJob. `last_batch_at` is the column's text
/// form, bound back as a timestamptz for the compare-and-swap.
#[derive(Debug, Clone)]
struct Job {
    message_id: String,
    server_id: String,
    channel_id: String,
    actor_id: String,
    cursor_user_id: String,
    last_batch_at: String,
}

type DbResult<T> = Result<T, sqlx::Error>;

fn json_ids(ids: &[String]) -> String {
    let items: Vec<String> = ids.iter().map(|s| json_string(s)).collect();
    format!("[{}]", items.join(","))
}

/// The stable inbox id: "channel-message-" + sha256 of
/// json.Marshal(["channel", user, channel, message]).
fn notification_id(user: &str, channel: &str, message: &str) -> String {
    let identity = json_ids(&[
        "channel".to_string(),
        user.to_string(),
        channel.to_string(),
        message.to_string(),
    ]);
    let digest = Sha256::digest(identity.as_bytes());
    format!(
        "channel-message-{}",
        digest
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    )
}

/// NextBatch: the fairest due job and its next page of opted-in members.
async fn next_batch(conn: &mut PgConnection) -> DbResult<Option<(Job, Vec<String>)>> {
    let Some(row) = sqlx::query(NEXT_JOB).fetch_optional(&mut *conn).await? else {
        return Ok(None);
    };
    let job = Job {
        message_id: row.try_get(0)?,
        server_id: row.try_get(1)?,
        channel_id: row.try_get(2)?,
        actor_id: row.try_get(3)?,
        cursor_user_id: row.try_get(4)?,
        last_batch_at: row.try_get(5)?,
    };
    let ids: Vec<String> = sqlx::query_scalar(RECIPIENTS)
        .bind(&job.server_id)
        .bind(&job.cursor_user_id)
        .bind(&job.actor_id)
        .bind(BATCH_SIZE as i64)
        .fetch_all(&mut *conn)
        .await?;
    Ok(Some((job, ids)))
}

/// PreferencesRepository.GetMany: the filtered documents, a malformed one
/// read as "{}" (opt-out); a NULL updated_at fails the read as Go's scan
/// into a string does.
async fn preferences(conn: &mut PgConnection, ids: &[String]) -> DbResult<HashMap<String, String>> {
    let mut unique: Vec<String> = Vec::new();
    let mut seen = HashSet::new();
    for id in ids {
        if !id.is_empty() && seen.insert(id.clone()) {
            unique.push(id.clone());
        }
    }
    let mut out = HashMap::new();
    for chunk in unique.chunks(400) {
        let rows = sqlx::query(
            "SELECT user_id, data, updated_at::text FROM user_preferences WHERE user_id = ANY($1)",
        )
        .bind(chunk)
        .fetch_all(&mut *conn)
        .await?;
        for row in rows {
            let id: String = row.try_get(0)?;
            let raw: String = row.try_get(1)?;
            let updated: Option<String> = row.try_get(2)?;
            if updated.is_none() {
                return Err(sqlx::Error::Decode(
                    "scan preferences batch: converting NULL to string is unsupported".into(),
                ));
            }
            let data =
                crate::users::prefs::filter(raw.as_bytes()).unwrap_or_else(|| "{}".to_string());
            out.insert(id, data);
        }
    }
    Ok(out)
}

/// SuppressedRecipients: muted (channel, parent or server), blocked either
/// way, or ignoring the author.
async fn suppressed(
    conn: &mut PgConnection,
    job: &Job,
    ids: &[String],
) -> DbResult<HashMap<String, bool>> {
    let mut out = HashMap::new();
    if ids.is_empty() {
        return Ok(out);
    }
    let rows = sqlx::query(SUPPRESSED)
        .bind(&job.actor_id)
        .bind(&job.actor_id)
        .bind(&job.actor_id)
        .bind(&job.channel_id)
        .bind(&job.server_id)
        .bind(json_ids(ids))
        .fetch_all(conn)
        .await?;
    for row in rows {
        let id: String = row.try_get(0)?;
        let mut any = false;
        for i in 1..=4 {
            any |= row.try_get::<bool, _>(i)?;
        }
        out.insert(id, any);
    }
    Ok(out)
}

/// channelReadAccessInTx: who of `eligible` may read the channel (a
/// thread's parent), from the roles and overrides inside the transaction.
async fn readable(
    tx: &mut PgConnection,
    job: &Job,
    eligible: &[String],
) -> DbResult<HashSet<String>> {
    let mut out = HashSet::new();
    if eligible.is_empty() {
        return Ok(out);
    }
    let row =
        sqlx::query("SELECT type,parent_channel_id FROM channels WHERE id=$1 AND server_id=$2")
            .bind(&job.channel_id)
            .bind(&job.server_id)
            .fetch_one(&mut *tx)
            .await?;
    let kind: String = row.try_get(0)?;
    let parent: Option<String> = row.try_get(1)?;
    let mut policy = job.channel_id.clone();
    if kind == "thread" {
        let Some(parent) = parent.filter(|p| !p.is_empty()) else {
            return Ok(out);
        };
        let row = sqlx::query("SELECT type,server_id FROM channels WHERE id=$1")
            .bind(&parent)
            .fetch_one(&mut *tx)
            .await?;
        let parent_kind: String = row.try_get(0)?;
        let parent_server: Option<String> = row.try_get(1)?;
        let parent_server = parent_server.ok_or_else(|| {
            sqlx::Error::Decode("converting NULL to string is unsupported".into())
        })?;
        if parent_kind != "text" || parent_server != job.server_id {
            return Ok(out);
        }
        policy = parent;
    }
    let rows = sqlx::query(
        "SELECT ur.user_id,r.id,r.permissions FROM user_roles ur JOIN roles r ON r.id=ur.role_id \
         WHERE ur.server_id=$1 AND ur.user_id IN (SELECT jsonb_array_elements_text($2::jsonb))",
    )
    .bind(&job.server_id)
    .bind(json_ids(eligible))
    .fetch_all(&mut *tx)
    .await?;
    let mut roles: HashMap<String, Vec<(String, i64)>> = HashMap::new();
    for row in rows {
        roles
            .entry(row.try_get(0)?)
            .or_default()
            .push((row.try_get(1)?, row.try_get(2)?));
    }
    let rows =
        sqlx::query("SELECT role_id,allow,deny FROM channel_permissions WHERE channel_id=$1")
            .bind(&policy)
            .fetch_all(&mut *tx)
            .await?;
    let mut overrides: HashMap<String, (i64, i64)> = HashMap::new();
    for row in rows {
        let b = overrides.entry(row.try_get(0)?).or_default();
        b.0 |= row.try_get::<i64, _>(1)?;
        b.1 |= row.try_get::<i64, _>(2)?;
    }
    for user in eligible {
        let (mut base, mut allow, mut deny) = (0i64, 0i64, 0i64);
        for (role, bits) in roles.get(user).map(Vec::as_slice).unwrap_or(&[]) {
            base |= bits;
            let (a, d) = overrides.get(role).copied().unwrap_or((0, 0));
            allow |= a;
            deny |= d;
        }
        let p = crate::servers::perm::effective_channel(base, allow, deny);
        if super::service::can_read(p) {
            out.insert(user.clone());
        }
    }
    Ok(out)
}

/// CommitBatch: the fences, the cursor compare-and-swap, the ACL recheck,
/// the inbox rows and, on the last page, the job's removal, all in one
/// READ COMMITTED transaction. Ok(false) when another worker moved the
/// cursor first.
async fn commit_batch(
    conn: &mut PgConnection,
    job: &Job,
    next: &str,
    done: bool,
    eligible: &[String],
) -> DbResult<bool> {
    let mut tx = sqlx::Connection::begin(conn).await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL READ COMMITTED")
        .execute(&mut *tx)
        .await?;
    sqlx::query("SELECT pg_advisory_xact_lock_shared(7341982002)")
        .execute(&mut *tx)
        .await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(&job.server_id)
        .execute(&mut *tx)
        .await?;
    let mut users: BTreeSet<String> = eligible.iter().cloned().collect();
    users.insert(job.actor_id.clone());
    let ordered: Vec<String> = users.into_iter().collect();
    sqlx::query(
        "WITH sorted_users AS MATERIALIZED (SELECT user_id FROM jsonb_array_elements_text($1::jsonb) AS policy(user_id) ORDER BY user_id) \
         SELECT pg_advisory_xact_lock(hashtextextended('user:' || sorted_users.user_id,0)) FROM sorted_users",
    )
    .bind(json_ids(&ordered))
    .fetch_all(&mut *tx)
    .await?;
    let changed = sqlx::query(ADVANCE)
        .bind(next)
        .bind(&job.message_id)
        .bind(&job.cursor_user_id)
        .bind(&job.last_batch_at)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    if changed != 1 {
        return Ok(false);
    }
    let can_read = readable(&mut tx, job, eligible).await?;
    for user in eligible {
        if !can_read.contains(user) {
            continue;
        }
        let id = notification_id(user, &job.channel_id, &job.message_id);
        let inserted = sqlx::query(INSERT)
            .bind(&id)
            .bind(user)
            .bind(&job.actor_id)
            .bind(&job.server_id)
            .bind(&job.channel_id)
            .bind(&job.message_id)
            .bind(INCOMING_PAYLOAD)
            .bind(user)
            .bind(&job.message_id)
            .bind(&job.channel_id)
            .bind(&job.actor_id)
            .bind(&job.actor_id)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if inserted == 1 {
            // The created_at read-back Go makes for its broadcast.
            sqlx::query("SELECT created_at FROM notifications WHERE id=$1")
                .bind(&id)
                .fetch_one(&mut *tx)
                .await?;
        }
    }
    if done {
        sqlx::query("DELETE FROM channel_message_notification_jobs WHERE message_id=$1 AND cursor_user_id=$2")
            .bind(&job.message_id)
            .bind(next)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(true)
}

/// FailBatch: bounded exponential backoff, cursor untouched.
async fn fail_batch(conn: &mut PgConnection, job: &Job) -> DbResult<()> {
    sqlx::query(FAIL)
        .bind(&job.message_id)
        .bind(&job.cursor_user_id)
        .bind(&job.last_batch_at)
        .execute(conn)
        .await?;
    Ok(())
}

/// The batch's context (workCtx: the worker's, cancelled by the stop,
/// with a 15 s deadline). Every repository call runs under it
/// (`pgcancel::under`): once it has ended, the call in flight fails with
/// pgconn's text ("context canceled", "timeout: context deadline
/// exceeded") and its statement is cancelled on the server, and every later
/// call fails at once with ctx.Err(), as database/sql refuses an ended
/// context. ProcessNextBatch's own error paths then build Go's text.
pub struct BatchCtx<'a> {
    pool: &'a PgPool,
    cancel: &'a mut crate::shutdown::Cancel,
    deadline: tokio::time::Instant,
}

impl BatchCtx<'_> {
    async fn call<T>(
        &mut self,
        work: impl AsyncFnOnce(&mut PgConnection) -> DbResult<T>,
    ) -> Result<T, String> {
        match crate::export::pgcancel::under(self.pool, self.cancel, Some(self.deadline), work)
            .await
        {
            Ok(done) => done.map_err(|e| e.to_string()),
            Err(text) => Err(text),
        }
    }
}

/// failBatch (channel_message_notification_worker.go:107-112): the retry
/// is scheduled under the same context; its failure is appended.
async fn failed(ctx: &mut BatchCtx<'_>, job: &Job, cause: String) -> String {
    match ctx.call(async |c| fail_batch(c, job).await).await {
        Ok(()) => cause,
        Err(e) => format!("{cause} (also failed to schedule retry: {e})"),
    }
}

/// ProcessNextBatch (channel_message_notification_worker.go:44-105): one
/// bounded page. Ok(true) when there was a job.
pub async fn process_next_batch(ctx: &mut BatchCtx<'_>) -> Result<bool, String> {
    let Some((job, ids)) = ctx.call(async |c| next_batch(c).await).await? else {
        return Ok(false);
    };
    let next = ids
        .last()
        .cloned()
        .unwrap_or_else(|| job.cursor_user_id.clone());
    let done = ids.len() < BATCH_SIZE;
    let mut eligible = Vec::with_capacity(ids.len());
    if !ids.is_empty() {
        let prefs = match ctx.call(async |c| preferences(c, &ids).await).await {
            Ok(p) => p,
            Err(e) => {
                return Err(failed(
                    ctx,
                    &job,
                    format!("read channel notification preferences: {e}"),
                )
                .await);
            }
        };
        let quiet = match ctx.call(async |c| suppressed(c, &job, &ids).await).await {
            Ok(s) => s,
            Err(e) => {
                return Err(failed(
                    ctx,
                    &job,
                    format!("read channel notification suppression state: {e}"),
                )
                .await);
            }
        };
        for id in &ids {
            // A missing preference row is opt-out.
            let Some(data) = prefs.get(id) else {
                continue;
            };
            let Some((true, ignored)) = prefs_decode::channel_notifications(data) else {
                continue;
            };
            if ignored.is_some_and(|m| m.get(&job.actor_id).copied().unwrap_or(false)) {
                continue;
            }
            if quiet.get(id).copied().unwrap_or(false) {
                continue;
            }
            eligible.push(id.clone());
        }
    }
    let committed = ctx
        .call(async |c| commit_batch(c, &job, &next, done, &eligible).await)
        .await;
    match committed {
        Ok(_) => Ok(true),
        Err(e) => Err(failed(ctx, &job, e).await),
    }
}

/// idlePoll: the base delay after work (or a wake), doubling to the max
/// while idle.
struct IdlePoll {
    base: Duration,
    max: Duration,
    cur: Duration,
}

impl IdlePoll {
    fn after(&mut self, worked: bool) -> Duration {
        if worked {
            self.cur = self.base;
        } else if self.cur < self.max {
            self.cur = (self.cur * 2).min(self.max);
        }
        self.cur
    }
}

/// ChannelMessageNotificationWorker.Start: one batch per tick, each within
/// 15 seconds. `wake` is the queue waker's hint for
/// channel_message_notification_jobs; it resets the idle poll.
pub fn start(
    pool: PgPool,
    wake: std::sync::Arc<tokio::sync::Notify>,
    mut cancel: crate::shutdown::Cancel,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut poll = IdlePoll {
            base: Duration::from_millis(200),
            max: Duration::from_secs(5),
            cur: Duration::from_millis(200),
        };
        let mut delay = poll.base;
        loop {
            // channel_message_notification_worker.go:121-134: the stop ends
            // the wait; a batch it cuts off fails under the cancelled
            // context and is logged before the loop sees the stop.
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return,
                _ = tokio::time::sleep(delay) => {}
                _ = wake.notified() => { poll.cur = poll.base; }
            }
            // workCtx: the worker's context with a 15 s deadline.
            let mut ctx = BatchCtx {
                pool: &pool,
                cancel: &mut cancel,
                deadline: tokio::time::Instant::now() + Duration::from_secs(15),
            };
            let outcome = process_next_batch(&mut ctx).await;
            let worked = match outcome {
                Ok(worked) => worked,
                Err(e) => {
                    // The record's console line quotes its value, as
                    // slog's does.
                    crate::logx::Rec::error(
                        "service.channel_message_notification",
                        "channel notification batch failed",
                    )
                    .err("err", &e)
                    .log();
                    false
                }
            };
            delay = poll.after(worked);
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_marshal_like_go() {
        assert_eq!(json_ids(&["a<".into(), "b".into()]), r#"["a\u003c","b"]"#);
        let want: String = Sha256::digest(br#"["channel","u","c","m"]"#)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(
            notification_id("u", "c", "m"),
            format!("channel-message-{want}")
        );
    }

    #[test]
    fn idle_poll_doubles_to_the_max() {
        let mut p = IdlePoll {
            base: Duration::from_millis(200),
            max: Duration::from_secs(5),
            cur: Duration::from_millis(200),
        };
        let seq: Vec<u128> = (0..6).map(|_| p.after(false).as_millis()).collect();
        assert_eq!(seq, [400, 800, 1600, 3200, 5000, 5000]);
        assert_eq!(p.after(true).as_millis(), 200);
    }
}
