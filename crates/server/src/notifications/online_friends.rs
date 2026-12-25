//! The online-friend notifier: services/online_friend_notifier.go, the
//! PostgreSQL path of repository/online_friend_candidates.go and
//! repository/online_friend_notification_repository.go, and
//! logOnlineFriendFailure of init_callbacks.go.
//!
//! When a user becomes visibly online, each accepted friend who turned
//! `notifications.onlineFriendNotifications` on gets one `system` inbox row
//! (`{"action":"friend_online",…}`) and a `notification_create` frame. The
//! hub's presence callbacks (`hub/presence.rs`) decide when: a first
//! connection that is not a reconnect inside the offline grace, and every
//! manual presence change to a visible status. One recipient is notified at
//! most once per online epoch of the actor; the epoch ends when the offline
//! status is persisted or the user goes invisible by hand, and an idle epoch
//! is forgotten after 30 minutes.
use crate::logx::err_text;

use crate::export::pgcancel::Session;
use crate::gojson::{self, Value};
use crate::goresp::json_string;
use sqlx::{PgConnection, PgPool, Row};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// onlineFriendStateTTL.
const STATE_TTL: Duration = Duration::from_secs(30 * 60);
/// maxOnlineFriendTrackedUsers.
const MAX_TRACKED_USERS: usize = 10_000;
/// NotifyOnlinePresence's bound on one run.
const NOTIFY_TIMEOUT: Duration = Duration::from_secs(5);

/// onlineFriendEpoch: the recipients already decided for the actor's
/// current online epoch. The async mutex is `epoch.mu`: one run per actor.
#[derive(Default)]
struct Epoch {
    sent_to: tokio::sync::Mutex<HashSet<String>>,
}

struct Entry {
    epoch: Arc<Epoch>,
    refs: usize,
    last_used: Instant,
}

#[derive(Default)]
struct Epochs {
    map: Mutex<HashMap<String, Entry>>,
}

impl Epochs {
    fn lock(&self) -> MutexGuard<'_, HashMap<String, Entry>> {
        self.map.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// acquireEpoch: prunes first, so an actor's own idle gate older than
    /// the TTL is replaced by a fresh one.
    fn acquire(&self, actor: &str, now: Instant) -> Arc<Epoch> {
        let mut map = self.lock();
        prune(&mut map, now);
        let entry = map.entry(actor.to_string()).or_insert_with(|| Entry {
            epoch: Arc::new(Epoch::default()),
            refs: 0,
            last_used: now,
        });
        entry.refs += 1;
        entry.last_used = now;
        entry.epoch.clone()
    }

    /// releaseEpoch: a gate that was replaced meanwhile is left alone.
    fn release(&self, actor: &str, epoch: &Arc<Epoch>, now: Instant) {
        let mut map = self.lock();
        if let Some(entry) = map.get_mut(actor)
            && Arc::ptr_eq(&entry.epoch, epoch)
        {
            entry.refs = entry.refs.saturating_sub(1);
            entry.last_used = now;
        }
    }
}

/// pruneEpochsLocked: idle gates past the TTL go; at the cap the least
/// recently used idle gate goes too. A gate in use is never evicted.
fn prune(map: &mut HashMap<String, Entry>, now: Instant) {
    map.retain(|_, e| !(e.refs == 0 && now.saturating_duration_since(e.last_used) >= STATE_TTL));
    if map.len() < MAX_TRACKED_USERS {
        return;
    }
    let oldest = map
        .iter()
        .filter(|(_, e)| e.refs == 0)
        .min_by_key(|(_, e)| e.last_used)
        .map(|(id, _)| id.clone());
    if let Some(id) = oldest {
        map.remove(&id);
    }
}

/// Holds one reference on an actor's gate; dropping it is releaseEpoch, also
/// when the run is cut off by its deadline or by `stop`.
struct Held<'a> {
    epochs: &'a Epochs,
    actor: &'a str,
    epoch: Arc<Epoch>,
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        self.epochs.release(self.actor, &self.epoch, Instant::now());
    }
}

static EPOCHS: LazyLock<Epochs> = LazyLock::new(Epochs::default);
/// The notifier's lifecycle context: `true` once Stop ran.
static STOPPED: LazyLock<tokio::sync::watch::Sender<bool>> =
    LazyLock::new(|| tokio::sync::watch::channel(false).0);

/// onlineFriendNotifier.Stop: later runs do nothing and a run in progress
/// is cut off (both end in context.Canceled, which is not logged).
pub fn stop() {
    STOPPED.send_replace(true);
}

/// What one run counted (OnlineFriendNotificationError's fields).
#[derive(Default, Debug, PartialEq, Eq)]
struct Counts {
    processed: u64,
    delivered: u64,
    skipped: u64,
    failed: u64,
}

/// The hub's visible-presence check (containsOnlineID(
/// GetVisibleOnlineUserIDs(), actor)), given by the presence callbacks.
pub type Visible = fn(&str) -> bool;

/// notifyOnlineAfterPresence and logOnlineFriendFailure: one bounded run
/// for a user whose visible presence was just committed and broadcast. A
/// failure is logged once, with the run's counters.
pub async fn notify_online_presence(pool: &PgPool, actor: &str, visible: Visible) {
    let start = Instant::now();
    let mut counts = Counts::default();
    let mut stopped = STOPPED.subscribe();
    // context.WithTimeout(n.lifecycle, 5*time.Second): every step of the run
    // looks at this deadline itself, as Go's do at theirs.
    let deadline = tokio::time::Instant::now() + NOTIFY_TIMEOUT;
    let outcome = if *stopped.borrow() {
        Err(None)
    } else {
        tokio::select! {
            r = notify_online(pool, actor, &mut counts, deadline, visible) => r.map_err(Some),
            _ = stopped.wait_for(|s| *s) => Err(None),
        }
    };
    // Stop is context.Canceled, which is not logged.
    let Err(Some(fail)) = outcome else {
        return;
    };
    let (level, kind) = if fail.deadline {
        (crate::admin::applog::Level::Warn, "timeout")
    } else {
        (crate::admin::applog::Level::Error, "internal")
    };
    let err = format!(
        "online friend notifications failed (processed={} delivered={} skipped={} failed={}): {}",
        counts.processed, counts.delivered, counts.skipped, counts.failed, fail.text
    );
    crate::logx::Rec::new(level, "server", "online friend notification failed")
        .str("area", "presence")
        .str("user_id", actor)
        .str("event_code", "PRESENCE_NOTIFY_FAILED")
        .str("error_kind", kind)
        .err("err", &err)
        .raw("processed", counts.processed)
        .raw("delivered", counts.delivered)
        .raw("skipped", counts.skipped)
        .raw("failed", counts.failed)
        .raw("duration_ms", start.elapsed().as_millis())
        .log();
}

/// A run's error: its text, and whether it wraps the run's
/// context.DeadlineExceeded (errors.Is), which makes the record a warning
/// of kind "timeout".
#[derive(Debug, PartialEq, Eq)]
struct Fail {
    text: String,
    deadline: bool,
}

impl From<String> for Fail {
    fn from(text: String) -> Fail {
        Fail {
            text,
            deadline: false,
        }
    }
}

impl From<&str> for Fail {
    fn from(text: &str) -> Fail {
        Fail::from(text.to_string())
    }
}

impl Fail {
    /// fmt.Errorf("prefix: %w", err): the deadline still shows through.
    fn wrap(self, prefix: &str) -> Fail {
        Fail {
            text: format!("{prefix}{}", self.text),
            deadline: self.deadline,
        }
    }
}

/// context.DeadlineExceeded's text.
const DEADLINE: &str = "context deadline exceeded";
/// What pgx answers for a statement the context ended while it ran.
const CUT: &str = "timeout: context deadline exceeded";

/// errors.Join(firstErr, ctx.Err()) when the run finds its deadline passed
/// at a recipient: an earlier failure keeps its line.
fn join_deadline(first: Option<Fail>) -> Fail {
    Fail {
        text: match first {
            None => DEADLINE.to_string(),
            Some(f) => format!("{}\n{DEADLINE}", f.text),
        },
        deadline: true,
    }
}

/// How the run's context ends a database call. `waits` is a call that only
/// waits for a pooled connection (database/sql answers ctx.Err() as it
/// is); a statement cut while it runs is pgx's "timeout: …". One whose
/// deadline had already passed never starts.
async fn bounded<T>(
    deadline: tokio::time::Instant,
    waits: bool,
    step: impl std::future::Future<Output = Result<T, String>>,
) -> Result<T, Fail> {
    if tokio::time::Instant::now() >= deadline {
        return Err(join_deadline(None));
    }
    match tokio::time::timeout_at(deadline, step).await {
        Ok(r) => r.map_err(Fail::from),
        Err(_) => Err(Fail {
            text: if waits {
                DEADLINE.to_string()
            } else {
                CUT.to_string()
            },
            deadline: true,
        }),
    }
}

/// database/sql's connection for one call, waited for under the run's
/// deadline, as a `pgcancel::Session`: taking it costs one
/// `SELECT pg_backend_pid()` that Go does not send, which is how a
/// statement the deadline cuts can be cancelled on the server (`settle`).
async fn session(pool: &PgPool, deadline: tokio::time::Instant) -> Result<Live, Fail> {
    let mut sess = Live(Some(Session::new(pool)));
    bounded(deadline, true, async {
        sess.conn()
            .await
            .map(|_| ())
            .map_err(|e| crate::logx::db_err_text(&e))
    })
    .await?;
    Ok(sess)
}

/// A step's session while the step runs. Stop cuts a run by dropping it
/// where it stands (the select in `notify_online_presence`); Go's Stop
/// cancels the run's context (online_friend_notifier.go:110,118,123), and
/// pgx's asyncClose cancels the statement in flight on the server
/// (pgconn.go:830-866), so its transaction lets go of its SHARE locks at
/// once. A `Live` dropped before `settle` therefore aborts its session the
/// same way; one that reaches `settle` is decided there.
struct Live(Option<Session>);

impl std::ops::Deref for Live {
    type Target = Session;
    fn deref(&self) -> &Session {
        self.0.as_ref().expect("a live session until settled")
    }
}

impl std::ops::DerefMut for Live {
    fn deref_mut(&mut self) -> &mut Session {
        self.0.as_mut().expect("a live session until settled")
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        if let Some(sess) = self.0.take() {
            sess.abort();
        }
    }
}

/// The end of a step that ran on `sess`. When the deadline cut one of its
/// statements while it ran, pgx's asyncClose cancels it on the server
/// (pgconn.go:830-866), so its transaction rolls back and lets go of its
/// locks at once; `Session::abort` does the same. Otherwise the connection
/// goes back to the pool.
fn settle<T>(out: Result<T, Fail>, mut live: Live) -> Result<T, Fail> {
    let sess = live.0.take().expect("settled once");
    if matches!(&out, Err(f) if f.deadline && f.text.ends_with(CUT)) {
        sess.abort();
    } else {
        sess.finish();
    }
    out
}

/// The NULL that Go's prefs.Get cannot scan into its string field.
const NULL_UPDATED_AT: &str = "sql: Scan error on column index 2, name \"updated_at\": converting NULL to string is unsupported";

/// onlineFriendNotifier.ObserveOffline: a real offline transition ends the
/// epoch, so the next visible connection notifies again.
pub async fn observe_offline(actor: &str) {
    if actor.is_empty() {
        return;
    }
    let held = Held {
        epochs: &EPOCHS,
        actor,
        epoch: EPOCHS.acquire(actor, Instant::now()),
    };
    held.epoch.sent_to.lock().await.clear();
}

/// onlineFriendNotifier.NotifyOnline (the bulk-candidate path, which is the
/// only one production wires). `Err` is the first failure; recipients after
/// a failed one are still tried, until the deadline, which is looked at
/// before each recipient and before each guarded write. Every query takes
/// its own pooled connection, as database/sql gives Go one per call.
async fn notify_online(
    pool: &PgPool,
    actor_id: &str,
    counts: &mut Counts,
    deadline: tokio::time::Instant,
    visible: Visible,
) -> Result<(), Fail> {
    if actor_id.is_empty() {
        return Err("online friend notifier: actor ID is required".into());
    }
    let db = |e: sqlx::Error| crate::logx::db_err_text(&e);
    let load = "online friend notifier: load actor: failed to get user by id: ";
    let actor = {
        let mut sess = session(pool, deadline).await.map_err(|f| f.wrap(load))?;
        let out = bounded(deadline, false, async {
            let conn = sess.conn().await.map_err(db)?;
            crate::auth::repo::user_by_id(conn, actor_id)
                .await
                .map_err(db)
        })
        .await;
        settle(out, sess)
            .map_err(|f| f.wrap(load))?
            .ok_or("online friend notifier: load actor: not found")?
    };
    if actor.id != actor_id || actor.status == "offline" || !visible(actor_id) {
        return Ok(());
    }

    let held = Held {
        epochs: &EPOCHS,
        actor: actor_id,
        epoch: EPOCHS.acquire(actor_id, Instant::now()),
    };
    let mut sent_to = held.epoch.sent_to.lock().await;

    // prefs.Get: no row reads as '{}'; a NULL updated_at fails its scan;
    // stored data passes the device-local filter (which refuses anything
    // but an object).
    let prefs_err = "online friend notifier: load actor preferences: read preferences: ";
    let mut sess = session(pool, deadline)
        .await
        .map_err(|f| f.wrap(prefs_err))?;
    let out = bounded(deadline, false, async {
        let conn = sess.conn().await.map_err(db)?;
        sqlx::query_as("SELECT data, updated_at::text FROM user_preferences WHERE user_id = $1")
            .bind(actor_id)
            .fetch_optional(conn)
            .await
            .map_err(db)
    })
    .await;
    let stored: Option<(String, Option<String>)> =
        settle(out, sess).map_err(|f| f.wrap(prefs_err))?;
    let actor_prefs = match stored {
        None => "{}".to_string(),
        Some((_, None)) => return Err(format!("{prefs_err}{NULL_UPDATED_AT}").into()),
        Some((raw, Some(_))) => crate::users::prefs::filter(raw.as_bytes())
            .ok_or_else(|| format!("{prefs_err}invalid stored preferences"))?,
    };
    let share = SHARES.decode(actor_prefs.as_bytes()).map_err(|e| {
        format!(
            "online friend notifier: read actor privacy preferences: {e}",
            e = err_text(&e)
        )
    })?;
    if share == Some(false) {
        return Ok(());
    }

    let mut sess = session(pool, deadline)
        .await
        .map_err(|f| f.wrap("online friend candidates: "))?;
    let out = bounded(deadline, false, async {
        let conn = sess
            .conn()
            .await
            .map_err(|e| format!("online friend candidates: {}", db(e)))?;
        list_candidates(conn, actor_id).await
    })
    .await;
    let candidates = settle(out, sess).map_err(|f| {
        if f.deadline {
            f.wrap("online friend candidates: ")
        } else {
            f
        }
    })?;
    let actor_name = match actor.display_name.as_deref() {
        Some(d) if !d.is_empty() => d,
        _ => actor.username.as_str(),
    };
    // json.Marshal(map[string]string{…}): sorted keys.
    let payload = format!(
        "{{\"action\":\"friend_online\",\"body\":{},\"title\":\"Friend is online\"}}",
        json_string(&format!("{actor_name} is now online."))
    );

    let mut first_err: Option<Fail> = None;
    for candidate in candidates {
        if tokio::time::Instant::now() >= deadline {
            return Err(join_deadline(first_err));
        }
        counts.processed += 1;
        let recipient = candidate.user_id.as_str();
        if recipient.is_empty() || recipient == actor_id || sent_to.contains(recipient) {
            continue;
        }
        if candidate.blocked {
            counts.skipped += 1;
            continue;
        }
        let enabled = match notifications_enabled(candidate.preferences.as_bytes()) {
            Ok(enabled) => enabled,
            Err(e) => {
                counts.failed += 1;
                first_err.get_or_insert(
                    format!(
                        "online friend notifier: recipient preferences: {e}",
                        e = err_text(&e)
                    )
                    .into(),
                );
                continue;
            }
        };
        if !enabled {
            counts.skipped += 1;
            // A completed decision for this epoch: a later duplicate
            // callback must not deliver after a preference change.
            sent_to.insert(recipient.to_string());
            continue;
        }
        // The hub stays authoritative for visibility; the guarded write
        // owns the persisted checks.
        if !visible(actor_id) {
            return first_err.map_or(Ok(()), Err);
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(join_deadline(first_err));
        }
        match create_if_eligible(pool, actor_id, recipient, &payload, deadline).await {
            Err(e) => {
                counts.failed += 1;
                first_err.get_or_insert(e.wrap(
                    "online friend notifier: create notification: create guarded online friend notification: ",
                ));
            }
            // The transaction saw a stale candidate: nothing is broadcast
            // and the recipient is not marked.
            Ok(None) => {}
            Ok(Some(frame)) => {
                sent_to.insert(recipient.to_string());
                counts.delivered += 1;
                super::push::create(recipient, &frame);
            }
        }
    }
    first_err.map_or(Ok(()), Err)
}

/// repository.OnlineFriendCandidate: a prefilter snapshot, not a grant.
struct Candidate {
    user_id: String,
    /// The stored preferences as they are ('{}' without a row), unfiltered.
    preferences: String,
    blocked: bool,
}

/// ListOnlineFriendCandidates. The statement has no ORDER BY in Go either:
/// recipients are notified in the order PostgreSQL returns them.
async fn list_candidates(conn: &mut PgConnection, actor: &str) -> Result<Vec<Candidate>, String> {
    let rows = sqlx::query(
        "WITH candidates AS (
	 SELECT DISTINCT CASE WHEN f.user_id=$1 THEN f.friend_id ELSE f.user_id END AS user_id
	 FROM friendships f WHERE f.status='accepted' AND (f.user_id=$2 OR f.friend_id=$3)
	) SELECT c.user_id,COALESCE(p.data,'{}'),EXISTS(SELECT 1 FROM friendships b
	 WHERE b.status='blocked' AND ((b.user_id=$4 AND b.friend_id=c.user_id) OR (b.friend_id=$5 AND b.user_id=c.user_id)))
	 FROM candidates c LEFT JOIN user_preferences p ON p.user_id=c.user_id",
    )
    .bind(actor)
    .bind(actor)
    .bind(actor)
    .bind(actor)
    .bind(actor)
    .fetch_all(&mut *conn)
    .await
    .map_err(|e| format!("online friend candidates: {}", crate::logx::db_err_text(&e)))?;
    let mut out = Vec::with_capacity(rows.len());
    for row in &rows {
        let scan = |e: sqlx::Error| crate::logx::db_err_text(&e);
        out.push(Candidate {
            user_id: row.try_get(0).map_err(scan)?,
            preferences: row.try_get(1).map_err(scan)?,
            blocked: row.try_get(2).map_err(scan)?,
        });
    }
    Ok(out)
}

/// CreateIfOnlineFriendEligible: the authorization reads and the insert in
/// one transaction, under NOWAIT locks, so a stale candidate cannot notify
/// after an unfriend, block or preference change has committed. `Ok(None)`
/// is an ineligible pair; `Ok(Some)` is the committed notification as the
/// frame carries it. The transaction has a pooled connection of its own
/// (database.WithTx on the raw *sql.DB), under the run's deadline; a
/// statement the deadline cuts is cancelled on the server, so the SHARE
/// locks the transaction holds are let go of then, not when the statement
/// it waits behind ends (`settle`).
async fn create_if_eligible(
    pool: &PgPool,
    actor: &str,
    recipient: &str,
    payload: &str,
    deadline: tokio::time::Instant,
) -> Result<Option<String>, Fail> {
    let begin = "failed to begin transaction: ";
    let mut sess = session(pool, deadline).await.map_err(|f| f.wrap(begin))?;
    let out = eligible_on(&mut sess, actor, recipient, payload, deadline).await;
    settle(out, sess)
}

/// create_if_eligible's transaction on the session's connection. A cut
/// statement leaves the transaction dropped here: its ROLLBACK is queued
/// behind the statement and read when the session is aborted.
async fn eligible_on(
    sess: &mut Session,
    actor: &str,
    recipient: &str,
    payload: &str,
    deadline: tokio::time::Instant,
) -> Result<Option<String>, Fail> {
    use sqlx::Connection;
    let db = |e: sqlx::Error| crate::logx::db_err_text(&e);
    let id = crate::auth::repo::random_hex(8);
    let begin = "failed to begin transaction: ";
    let conn = sess
        .conn()
        .await
        .map_err(|e| Fail::from(db(e)).wrap(begin))?;
    let mut tx = bounded(
        deadline,
        false,
        async move { conn.begin().await.map_err(db) },
    )
    .await
    .map_err(|f| f.wrap(begin))?;
    match bounded(
        deadline,
        false,
        guarded_insert(&mut tx, &id, actor, recipient, payload),
    )
    .await
    {
        // A statement the deadline cut: database/sql has rolled the
        // transaction back for the cancelled context, and WithTx drops the
        // rollback's ErrTxDone. The connection goes back with its
        // transaction dropped.
        Err(e) if e.deadline => Err(e),
        Err(e) => {
            // database.WithTx: the rollback's own failure is appended.
            match tx.rollback().await {
                Ok(()) => Err(e),
                Err(rb) => Err(format!("{} (rollback also failed: {})", e.text, db(rb)).into()),
            }
        }
        Ok(created) => {
            bounded(deadline, false, async { tx.commit().await.map_err(db) })
                .await
                .map_err(|f| f.wrap("failed to commit transaction: "))?;
            Ok(created.map(|created_at| {
                super::push::Built {
                    id: &id,
                    user_id: recipient,
                    kind: "system",
                    actor_id: Some(actor),
                    payload,
                    created_at: &created_at,
                    ..Default::default()
                }
                .to_json()
            }))
        }
    }
}

/// The body of CreateIfOnlineFriendEligible's transaction. `Ok(Some)` is
/// the new row's created_at as the frame prints it.
async fn guarded_insert(
    tx: &mut PgConnection,
    id: &str,
    actor: &str,
    recipient: &str,
    payload: &str,
) -> Result<Option<String>, String> {
    let db = |e: sqlx::Error| crate::logx::db_err_text(&e);
    // lockStreamStartUserRows.
    sqlx::query("SELECT id FROM users WHERE id IN ($1,$2) ORDER BY id FOR SHARE NOWAIT")
        .bind(actor)
        .bind(recipient)
        .fetch_all(&mut *tx)
        .await
        .map_err(db)?;
    // NOWAIT: a writer on one of these tables makes this delivery fail
    // instead of waiting with a partial lock set.
    sqlx::query("LOCK TABLE account_lifecycle, friendships, user_preferences IN SHARE MODE NOWAIT")
        .execute(&mut *tx)
        .await
        .map_err(db)?;

    let active: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM users u
			WHERE u.id IN ($1,$2) AND u.deleted_at IS NULL AND u.is_bot=0 AND u.is_platform_banned=0
			AND (u.id<>$3 OR u.status<>'offline')
			AND NOT EXISTS(SELECT 1 FROM account_lifecycle l WHERE l.user_id=u.id AND l.disabled_at IS NOT NULL)",
    )
    .bind(actor)
    .bind(recipient)
    .bind(actor)
    .fetch_one(&mut *tx)
    .await
    .map_err(db)?;
    if active != 2 {
        return Ok(None);
    }
    let (accepted, blocked): (bool, bool) = sqlx::query_as(
        "SELECT
			EXISTS(SELECT 1 FROM friendships f WHERE f.status='accepted' AND
				((f.user_id=$1 AND f.friend_id=$2) OR (f.user_id=$3 AND f.friend_id=$4))),
			EXISTS(SELECT 1 FROM friendships b WHERE b.status='blocked' AND
				((b.user_id=$5 AND b.friend_id=$6) OR (b.user_id=$7 AND b.friend_id=$8)))",
    )
    .bind(actor)
    .bind(recipient)
    .bind(recipient)
    .bind(actor)
    .bind(actor)
    .bind(recipient)
    .bind(recipient)
    .bind(actor)
    .fetch_one(&mut *tx)
    .await
    .map_err(db)?;
    if !accepted || blocked {
        return Ok(None);
    }

    let mut prefs: [Option<String>; 2] = [None, None];
    for (slot, user) in prefs.iter_mut().zip([actor, recipient]) {
        *slot = sqlx::query_scalar("SELECT data FROM user_preferences WHERE user_id=$1")
            .bind(user)
            .fetch_optional(&mut *tx)
            .await
            .map_err(db)?;
    }
    let sharing = SHARES.stored(prefs[0].as_deref(), true).map_err(|e| {
        format!(
            "decode actor online-sharing preference: {e}",
            e = err_text(&e)
        )
    })?;
    let enabled = WANTS.stored(prefs[1].as_deref(), false).map_err(|e| {
        format!(
            "decode recipient online-notification preference: {e}",
            e = err_text(&e)
        )
    })?;
    if !sharing || !enabled {
        return Ok(None);
    }

    sqlx::query(
        "INSERT INTO notifications(id,user_id,kind,actor_id,server_id,channel_id,message_id,dm_channel_id,payload)
			VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9)",
    )
    .bind(id)
    .bind(recipient)
    .bind("system")
    .bind(actor)
    .bind(None::<String>)
    .bind(None::<String>)
    .bind(None::<String>)
    .bind(None::<String>)
    .bind(payload)
    .execute(&mut *tx)
    .await
    .map_err(db)?;
    let created: String =
        sqlx::query_scalar("SELECT CAST(created_at AS TEXT) FROM notifications WHERE id=$1")
            .bind(id)
            .fetch_one(&mut *tx)
            .await
            .map_err(db)?;
    Ok(Some(super::push::db_text_to_rfc3339(&created)))
}

/// The JSON kind encoding/json names in an UnmarshalTypeError.
fn kind(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Str(_) => "string",
        Value::Num(_) => "number",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// What is left if the document passed Go's syntax check and still does
/// not parse here: not expected to happen.
const SYNTAX: &str = "invalid character in preferences JSON";

/// json.Unmarshal's syntax check, as Go 1.27.5 runs it (encoding/json on
/// json/v2 with the v1 options: the whole value is checked before it is
/// decoded): the first syntax error of `data` in v1's words, None for a
/// valid document. Bytes that are not UTF-8 pass inside strings, as v1's
/// AllowInvalidUTF8 lets them; containers nest at most 10000 deep.
fn unmarshal_syntax(data: &[u8]) -> Option<String> {
    let b = data;
    let ws = |mut i: usize| {
        while matches!(b.get(i), Some(b' ' | b'\t' | b'\r' | b'\n')) {
            i += 1;
        }
        i
    };
    let mut stack: Vec<bool> = Vec::new(); // true: an object
    let mut i = ws(0);
    let Some(&first) = b.get(i) else {
        return Some(SHORT.into());
    };
    if first == b',' || first == b':' {
        return Some(bad_char(b, i, "looking for beginning of value"));
    }
    // A value starts at i, which is not past the end.
    'value: loop {
        let Some(&c) = b.get(i) else {
            return Some(SHORT.into());
        };
        match c {
            b'n' | b't' | b'f' => {
                let word: &str = match c {
                    b'n' => "null",
                    b't' => "true",
                    _ => "false",
                };
                for (k, want) in word.bytes().enumerate() {
                    match b.get(i + k) {
                        None => return Some(SHORT.into()),
                        Some(&got) if got != want => {
                            let wher = format!("in literal {word} (expecting '{}')", want as char);
                            return Some(bad_char(b, i + k, &wher));
                        }
                        Some(_) => {}
                    }
                }
                i += word.len();
            }
            b'"' => match scan_string(b, i) {
                Ok(end) => i = end,
                Err(e) => return Some(e),
            },
            b'-' | b'0'..=b'9' => match scan_number(b, i) {
                Ok(end) => i = end,
                Err(e) => return Some(e),
            },
            b'{' | b'[' => {
                // consumeObject / consumeArray at depth maxNestingDepth+1.
                if stack.len() >= MAX_DEPTH {
                    return Some("exceeded max depth".into());
                }
                let object = c == b'{';
                stack.push(object);
                i = ws(i + 1);
                match b.get(i) {
                    None => return Some(SHORT.into()),
                    Some(b'}') if object => {
                        stack.pop();
                        i += 1;
                    }
                    Some(b']') if !object => {
                        stack.pop();
                        i += 1;
                    }
                    Some(_) if object => match scan_member_name(b, i, ws) {
                        Ok(next) => {
                            i = next;
                            continue 'value;
                        }
                        Err(e) => return Some(e),
                    },
                    Some(_) => continue 'value,
                }
            }
            _ => return Some(bad_char(b, i, "looking for beginning of value")),
        }
        // After a value: close what ends here, or go on to the next value.
        loop {
            i = ws(i);
            let Some(&object) = stack.last() else {
                return (i < b.len()).then(|| bad_char(b, i, "after top-level value"));
            };
            let Some(&c) = b.get(i) else {
                return Some(SHORT.into());
            };
            match (object, c) {
                (_, b',') => {
                    i = ws(i + 1);
                    if object {
                        match scan_member_name(b, i, ws) {
                            Ok(next) => i = next,
                            Err(e) => return Some(e),
                        }
                    }
                    continue 'value;
                }
                (true, b'}') | (false, b']') => {
                    stack.pop();
                    i += 1;
                }
                (true, _) => return Some(bad_char(b, i, "after object key:value pair")),
                (false, _) => return Some(bad_char(b, i, "after array element")),
            }
        }
    }
}

/// maxNestingDepth.
const MAX_DEPTH: usize = 10_000;
/// io.ErrUnexpectedEOF as Unmarshal words it.
const SHORT: &str = "unexpected end of JSON input";

/// A member name, the colon and the white space before its value; returns
/// where the value starts.
fn scan_member_name(b: &[u8], i: usize, ws: impl Fn(usize) -> usize) -> Result<usize, String> {
    let i = ws(i);
    match b.get(i) {
        None => return Err(SHORT.into()),
        Some(b'"') => {}
        Some(_) => return Err(bad_char(b, i, "looking for beginning of object key string")),
    }
    let i = ws(scan_string(b, i)?);
    match b.get(i) {
        None => Err(SHORT.into()),
        Some(b':') => Ok(ws(i + 1)),
        Some(_) => Err(bad_char(b, i, "after object key")),
    }
}

/// jsonwire.ConsumeNumber from `i`; returns the end.
fn scan_number(b: &[u8], mut i: usize) -> Result<usize, String> {
    let digits = |i: usize| -> Result<usize, String> {
        match b.get(i) {
            None => Err(SHORT.into()),
            Some(c) if !c.is_ascii_digit() => Err(bad_char(b, i, "in numeric literal")),
            Some(_) => {
                let mut j = i;
                while b.get(j).is_some_and(u8::is_ascii_digit) {
                    j += 1;
                }
                Ok(j)
            }
        }
    };
    if b[i] == b'-' {
        i += 1;
    }
    i = if b.get(i) == Some(&b'0') {
        i + 1
    } else {
        digits(i)?
    };
    if b.get(i) == Some(&b'.') {
        i = digits(i + 1)?;
    }
    if matches!(b.get(i), Some(b'e' | b'E')) {
        i += 1;
        if matches!(b.get(i), Some(b'+' | b'-')) {
            i += 1;
        }
        i = digits(i)?;
    }
    Ok(i)
}

/// jsonwire.ConsumeString from the opening quote at `i`, without UTF-8
/// validation; returns the end past the closing quote.
fn scan_string(b: &[u8], i: usize) -> Result<usize, String> {
    let mut n = i + 1;
    loop {
        let Some(&c) = b.get(n) else {
            return Err(SHORT.into());
        };
        match c {
            b'"' => return Ok(n + 1),
            b'\\' => {
                let Some(&e) = b.get(n + 1) else {
                    return Err(SHORT.into());
                };
                match e {
                    b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't' => n += 2,
                    b'u' => {
                        let rest = &b[n..];
                        if rest.len() < 6 {
                            // hasEscapedUTF16Prefix: more input could
                            // complete it.
                            if rest[2..].iter().all(u8::is_ascii_hexdigit) {
                                return Err(SHORT.into());
                            }
                            return Err(bad_escape(rest));
                        }
                        if !rest[2..6].iter().all(u8::is_ascii_hexdigit) {
                            return Err(bad_escape(&rest[..6]));
                        }
                        n += 6;
                    }
                    _ => return Err(bad_escape(&b[n..n + 2])),
                }
            }
            c if c < 0x20 => return Err(bad_char(b, n, "in string")),
            c if c < 0x80 => n += 1,
            _ => match rune_len(&b[n..]) {
                // A rune the end of the input cut is waited for.
                0 if !full_rune(&b[n..]) => return Err(SHORT.into()),
                0 => n += 1,
                len => n += len,
            },
        }
    }
}

/// The length of the valid UTF-8 sequence `b` starts with, 0 for none.
fn rune_len(b: &[u8]) -> usize {
    (1..=4.min(b.len()))
        .find(|&n| std::str::from_utf8(&b[..n]).is_ok())
        .unwrap_or(0)
}

/// utf8.FullRune: false only when `b` starts a sequence more bytes could
/// complete.
fn full_rune(b: &[u8]) -> bool {
    match std::str::from_utf8(&b[..4.min(b.len())]) {
        Ok(_) => true,
        Err(e) => e.valid_up_to() > 0 || e.error_len().is_some(),
    }
}

/// strconv's escape of one character inside the quote `q`.
fn quoted_in(c: char, q: char) -> String {
    if c == '"' || c == '\'' {
        return if c == q {
            format!("\\{c}")
        } else {
            c.to_string()
        };
    }
    let whole = crate::social::go_quote(c.encode_utf8(&mut [0; 4]));
    whole[1..whole.len() - 1].to_string()
}

/// "invalid character X where", X being jsonwire.QuoteRune of the rune at
/// `at`.
fn bad_char(b: &[u8], at: usize, wher: &str) -> String {
    let rest = &b[at..];
    let quoted = match rune_len(rest) {
        0 => format!("'\\x{:x}'", rest[0]),
        n => {
            let c = std::str::from_utf8(&rest[..n])
                .ok()
                .and_then(|s| s.chars().next())
                .unwrap_or('\u{fffd}');
            format!("'{}'", quoted_in(c, '\''))
        }
    };
    format!("invalid character {quoted} {wher}")
}

/// jsonwire's "invalid escape sequence" for the bytes `what`: back quotes,
/// or strconv.Quote when one of them is a back quote, U+FFFD, white space,
/// not printable or not UTF-8.
fn bad_escape(what: &[u8]) -> String {
    let mut plain = String::new();
    let mut escaped = String::from("\"");
    let mut need = false;
    let mut i = 0;
    while i < what.len() {
        match rune_len(&what[i..]) {
            0 => {
                need = true;
                escaped.push_str(&format!("\\x{:02x}", what[i]));
                i += 1;
            }
            n => {
                let c = std::str::from_utf8(&what[i..i + n])
                    .ok()
                    .and_then(|s| s.chars().next())
                    .unwrap_or('\u{fffd}');
                let q = quoted_in(c, '"');
                let unprintable = q != c.to_string() && c != '\\' && c != '"';
                need |= c == '`' || c == '\u{fffd}' || c.is_whitespace() || unprintable;
                plain.push(c);
                escaped.push_str(&q);
                i += n;
            }
        }
    }
    escaped.push('"');
    let what = if need { escaped } else { format!("`{plain}`") };
    format!("invalid escape sequence {what} in string")
}

/// One boolean preference, `data[section][name]`, and the Go names of the
/// anonymous struct fields the notifier decodes it into.
struct Flag {
    section: &'static str,
    name: &'static str,
    go_section: &'static str,
    go_name: &'static str,
}

/// `notifications.onlineFriendNotifications`: the recipient's opt-in.
const WANTS: Flag = Flag {
    section: "notifications",
    name: "onlineFriendNotifications",
    go_section: "Notifications",
    go_name: "OnlineFriendNotifications",
};
/// `privacy.shareOnlineUpdates`: the actor's opt-out.
const SHARES: Flag = Flag {
    section: "privacy",
    name: "shareOnlineUpdates",
    go_section: "Privacy",
    go_name: "ShareOnlineUpdates",
};

/// strconv.Quote for the ASCII tags below.
fn go_quote(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

impl Flag {
    /// reflect's name of the inner anonymous struct.
    fn inner_type(&self) -> String {
        format!(
            "struct {{ {} *bool {} }}",
            self.go_name,
            go_quote(&format!("json:{}", go_quote(self.name)))
        )
    }

    /// reflect's name of the struct the document is decoded into.
    fn outer_type(&self) -> String {
        format!(
            "struct {{ {} {} {} }}",
            self.go_section,
            self.inner_type(),
            go_quote(&format!("json:{}", go_quote(self.section)))
        )
    }

    /// json.Unmarshal(data, &struct{Section struct{Name *bool}}): field
    /// names match case-insensitively, a later duplicate overrides an
    /// earlier one, null leaves a field as it is, and the first value of
    /// another type is the error (the decode still finishes, as
    /// encoding/json's does).
    fn decode(&self, data: &[u8]) -> Result<Option<bool>, String> {
        if let Some(e) = unmarshal_syntax(data) {
            return Err(e);
        }
        let doc = gojson::parse_document(data).ok_or(SYNTAX)?;
        let members = match doc {
            Value::Null => return Ok(None),
            Value::Object(members) => members,
            other => {
                return Err(format!(
                    "json: cannot unmarshal {} into Go value of type {}",
                    kind(&other),
                    self.outer_type()
                ));
            }
        };
        let (fo, fi) = (gojson::fold(self.section), gojson::fold(self.name));
        let mut flag = None;
        let mut err: Option<String> = None;
        for (key, value) in members {
            if gojson::fold(&key) != fo {
                continue;
            }
            match value {
                Value::Null => {}
                Value::Object(fields) => {
                    for (k, v) in fields {
                        if gojson::fold(&k) != fi {
                            continue;
                        }
                        match v {
                            Value::Null => flag = None,
                            Value::Bool(b) => flag = Some(b),
                            other => {
                                err.get_or_insert(format!(
                                    "json: cannot unmarshal {} into Go struct field .{}.{} of type bool",
                                    kind(&other),
                                    self.section,
                                    self.name
                                ));
                            }
                        }
                    }
                }
                other => {
                    err.get_or_insert(format!(
                        "json: cannot unmarshal {} into Go struct field .{} of type {}",
                        kind(&other),
                        self.section,
                        self.inner_type()
                    ));
                }
            }
        }
        err.map_or(Ok(flag), Err)
    }

    /// onlineShareEnabled / onlineNotificationEnabled, the transaction's
    /// own reading of a stored preferences row. A missing row, section or
    /// key gives `default`. Unlike the struct decode above, the keys match
    /// exactly (map[string]json.RawMessage), a null section is an error,
    /// and a null value reads as false whatever the default (json.Unmarshal
    /// of null into a bool leaves it false).
    fn stored(&self, raw: Option<&str>, default: bool) -> Result<bool, String> {
        let Some(raw) = raw else {
            return Ok(default);
        };
        let what = if self.section == "privacy" {
            "privacy preferences"
        } else {
            "notification preferences"
        };
        let not_a_map = |v: &Value| {
            format!(
                "json: cannot unmarshal {} into Go value of type map[string]json.RawMessage",
                kind(v)
            )
        };
        if let Some(e) = unmarshal_syntax(raw.as_bytes()) {
            return Err(e);
        }
        let root = match gojson::parse_document(raw.as_bytes()).ok_or(SYNTAX)? {
            Value::Null => return Err("preferences are not an object".into()),
            Value::Object(members) => members,
            other => return Err(not_a_map(&other)),
        };
        let Some(section) = member(&root, self.section) else {
            return Ok(default);
        };
        let fields = match section {
            Value::Null => return Err(format!("{what} are not an object")),
            Value::Object(fields) => fields,
            other => return Err(not_a_map(other)),
        };
        match member(fields, self.name) {
            None => Ok(default),
            Some(Value::Null) => Ok(false),
            Some(Value::Bool(b)) => Ok(*b),
            Some(other) => Err(format!(
                "json: cannot unmarshal {} into Go value of type bool",
                kind(other)
            )),
        }
    }
}

/// onlineFriendNotificationsEnabled on a candidate's stored preferences:
/// only an explicit true opts in.
fn notifications_enabled(data: &[u8]) -> Result<bool, String> {
    if data.is_empty() {
        return Ok(false);
    }
    Ok(WANTS.decode(data)? == Some(true))
}

/// The last member of `members` named exactly `key`, as a map decode keeps
/// it (map[string]json.RawMessage: case-sensitive, last duplicate wins).
fn member<'a>(members: &'a [(String, Value)], key: &str) -> Option<&'a Value> {
    members.iter().rev().find(|(k, _)| k == key).map(|(_, v)| v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn struct_flag_reads_like_encoding_json() {
        let f = |d: &str| WANTS.decode(d.as_bytes());
        assert_eq!(f("{}"), Ok(None));
        assert_eq!(f("null"), Ok(None));
        assert_eq!(f(r#"{"notifications":null}"#), Ok(None));
        assert_eq!(f(r#"{"notifications":{}}"#), Ok(None));
        assert_eq!(
            f(r#"{"notifications":{"onlineFriendNotifications":true}}"#),
            Ok(Some(true))
        );
        // Field names fold; a later duplicate wins; null resets a pointer.
        assert_eq!(
            f(r#"{"NOTIFICATIONS":{"onlinefriendnotifications":true}}"#),
            Ok(Some(true))
        );
        assert_eq!(
            f(
                r#"{"notifications":{"onlineFriendNotifications":true,"onlineFriendNotifications":false}}"#
            ),
            Ok(Some(false))
        );
        assert_eq!(
            f(
                r#"{"notifications":{"onlineFriendNotifications":true,"onlineFriendNotifications":null}}"#
            ),
            Ok(None)
        );
        assert_eq!(
            f(r#"{"notifications":{"onlineFriendNotifications":"yes"}}"#),
            Err("json: cannot unmarshal string into Go struct field .notifications.onlineFriendNotifications of type bool".into())
        );
        assert_eq!(
            f(r#"{"notifications":[]}"#),
            Err(r#"json: cannot unmarshal array into Go struct field .notifications of type struct { OnlineFriendNotifications *bool "json:\"onlineFriendNotifications\"" }"#.into())
        );
        assert_eq!(
            f("[]"),
            Err(r#"json: cannot unmarshal array into Go value of type struct { Notifications struct { OnlineFriendNotifications *bool "json:\"onlineFriendNotifications\"" } "json:\"notifications\"" }"#.into())
        );
        assert!(f("{").is_err());
    }

    /// The run's deadline as Go's context reports it: a call that would
    /// start after it never runs, a pool wait it ends is ctx.Err(), a
    /// statement it cuts is pgx's "timeout: …", and a recipient loop that
    /// meets it keeps its earlier failure on the line above.
    #[tokio::test]
    async fn the_deadline_reads_like_gos_context() {
        let now = tokio::time::Instant::now();
        let ran = std::sync::atomic::AtomicBool::new(false);
        let passed = bounded(now, false, async {
            ran.store(true, std::sync::atomic::Ordering::SeqCst);
            Ok::<(), String>(())
        })
        .await;
        assert_eq!(
            passed,
            Err(Fail {
                text: "context deadline exceeded".into(),
                deadline: true
            })
        );
        assert!(!ran.load(std::sync::atomic::Ordering::SeqCst));
        let slow = || async {
            tokio::time::sleep(Duration::from_secs(5)).await;
            Ok::<(), String>(())
        };
        let soon = || tokio::time::Instant::now() + Duration::from_millis(50);
        let started = Instant::now();
        assert_eq!(
            bounded(soon(), false, slow()).await,
            Err(Fail {
                text: "timeout: context deadline exceeded".into(),
                deadline: true
            })
        );
        assert_eq!(
            bounded(soon(), true, slow()).await,
            Err(Fail {
                text: "context deadline exceeded".into(),
                deadline: true
            })
        );
        assert!(started.elapsed() < Duration::from_secs(2));
        assert_eq!(
            bounded(soon(), false, async { Err::<(), _>("boom".to_string()) }).await,
            Err(Fail::from("boom"))
        );
        assert_eq!(
            join_deadline(Some(Fail::from(
                "online friend notifier: recipient preferences: x"
            ))),
            Fail {
                text: "online friend notifier: recipient preferences: x\ncontext deadline exceeded"
                    .into(),
                deadline: true
            }
        );
        assert_eq!(
            Fail {
                text: "timeout: context deadline exceeded".into(),
                deadline: true
            }
            .wrap("failed to begin transaction: "),
            Fail {
                text: "failed to begin transaction: timeout: context deadline exceeded".into(),
                deadline: true
            }
        );
    }

    fn unhex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("hex"))
            .collect()
    }

    /// tools/unmarshal-syntax-vectors.go: json.Unmarshal's own texts for
    /// hand-picked and generated documents.
    #[test]
    fn syntax_errors_read_like_go_unmarshal() {
        let vectors = include_str!("../../tests/unmarshal_syntax_go_vectors.txt");
        let mut seen = 0;
        for line in vectors.lines() {
            let (doc, want) = line.split_once('\t').expect("tab");
            let doc = unhex(doc);
            let want = String::from_utf8(unhex(want)).expect("utf8");
            let got = unmarshal_syntax(&doc).unwrap_or_default();
            assert_eq!(got, want, "document {:?}", String::from_utf8_lossy(&doc));
            seen += 1;
        }
        assert!(seen > 6000);
        // Both readers report it before anything else.
        assert_eq!(
            WANTS.decode(b"{\"notifications\":7"),
            Err("unexpected end of JSON input".into())
        );
        assert_eq!(
            SHARES.stored(Some("{\"privacy\":x}"), true),
            Err("invalid character 'x' looking for beginning of value".into())
        );
    }

    #[test]
    fn recipients_opt_in_and_actors_opt_out() {
        assert_eq!(notifications_enabled(b""), Ok(false));
        assert_eq!(notifications_enabled(b"{}"), Ok(false));
        assert_eq!(
            notifications_enabled(br#"{"notifications":{"onlineFriendNotifications":false}}"#),
            Ok(false)
        );
        assert_eq!(
            notifications_enabled(br#"{"notifications":{"onlineFriendNotifications":true}}"#),
            Ok(true)
        );
        assert!(notifications_enabled(br#"{"notifications":7}"#).is_err());
        // onlineActivitySharingEnabled: only an explicit false opts out.
        let share = |d: &str| SHARES.decode(d.as_bytes());
        assert_eq!(share("{}"), Ok(None));
        assert_eq!(
            share(r#"{"privacy":{"shareOnlineUpdates":null}}"#),
            Ok(None)
        );
        assert_eq!(
            share(r#"{"privacy":{"shareOnlineUpdates":false}}"#),
            Ok(Some(false))
        );
    }

    #[test]
    fn stored_flags_read_like_the_guarded_write() {
        let share = |raw: Option<&str>| SHARES.stored(raw, true);
        let wants = |raw: Option<&str>| WANTS.stored(raw, false);
        assert_eq!(share(None), Ok(true));
        assert_eq!(wants(None), Ok(false));
        assert_eq!(share(Some("{}")), Ok(true));
        assert_eq!(wants(Some("{}")), Ok(false));
        assert_eq!(share(Some(r#"{"privacy":{}}"#)), Ok(true));
        assert_eq!(wants(Some(r#"{"notifications":{}}"#)), Ok(false));
        assert_eq!(
            share(Some(r#"{"privacy":{"shareOnlineUpdates":false}}"#)),
            Ok(false)
        );
        assert_eq!(
            wants(Some(
                r#"{"notifications":{"onlineFriendNotifications":true}}"#
            )),
            Ok(true)
        );
        // null into a bool leaves false, also where the default is true.
        assert_eq!(
            share(Some(r#"{"privacy":{"shareOnlineUpdates":null}}"#)),
            Ok(false)
        );
        // Map keys are exact: a differently cased key is another key.
        assert_eq!(
            share(Some(r#"{"Privacy":{"shareOnlineUpdates":false}}"#)),
            Ok(true)
        );
        assert_eq!(
            wants(Some(
                r#"{"notifications":{"OnlineFriendNotifications":true}}"#
            )),
            Ok(false)
        );
        // The last duplicate wins.
        assert_eq!(
            wants(Some(
                r#"{"notifications":{"onlineFriendNotifications":false},"notifications":{"onlineFriendNotifications":true}}"#
            )),
            Ok(true)
        );
        assert_eq!(
            share(Some("null")),
            Err("preferences are not an object".into())
        );
        assert_eq!(
            share(Some(r#"{"privacy":null}"#)),
            Err("privacy preferences are not an object".into())
        );
        assert_eq!(
            wants(Some(r#"{"notifications":null}"#)),
            Err("notification preferences are not an object".into())
        );
        assert_eq!(
            wants(Some("[]")),
            Err(
                "json: cannot unmarshal array into Go value of type map[string]json.RawMessage"
                    .into()
            )
        );
        assert_eq!(
            wants(Some(r#"{"notifications":{"onlineFriendNotifications":1}}"#)),
            Err("json: cannot unmarshal number into Go value of type bool".into())
        );
        assert!(share(Some("{")).is_err());
    }

    #[test]
    fn a_gate_is_kept_while_used_and_forgotten_after_the_ttl() {
        let epochs = Epochs::default();
        let t0 = Instant::now();
        let a = epochs.acquire("a", t0);
        epochs.release("a", &a, t0);
        // Still inside the TTL: the same gate comes back.
        let again = epochs.acquire("a", t0 + STATE_TTL - Duration::from_secs(1));
        assert!(Arc::ptr_eq(&a, &again));
        epochs.release("a", &again, t0 + STATE_TTL - Duration::from_secs(1));
        // Idle for the whole TTL: the actor gets a fresh gate.
        let fresh = epochs.acquire("a", t0 + STATE_TTL * 2);
        assert!(!Arc::ptr_eq(&a, &fresh));
        // A gate in use survives any age, and so does another user's
        // prune pass.
        let later = t0 + STATE_TTL * 10;
        let _b = epochs.acquire("b", later);
        let held = epochs.acquire("a", later);
        assert!(Arc::ptr_eq(&fresh, &held));
        // Releasing a gate that was replaced does not touch the new one.
        epochs.release("a", &a, later);
        assert_eq!(epochs.lock().get("a").map(|e| e.refs), Some(2));
    }

    #[test]
    fn the_cap_evicts_the_least_recently_used_idle_gate() {
        let epochs = Epochs::default();
        let t0 = Instant::now();
        for i in 0..MAX_TRACKED_USERS {
            let id = format!("u{i}");
            let e = epochs.acquire(&id, t0 + Duration::from_millis(i as u64));
            // u1 stays in use.
            if i != 1 {
                epochs.release(&id, &e, t0 + Duration::from_millis(i as u64));
            }
        }
        assert_eq!(epochs.lock().len(), MAX_TRACKED_USERS);
        let now = t0 + Duration::from_secs(60);
        let _n = epochs.acquire("new", now);
        let map = epochs.lock();
        assert_eq!(map.len(), MAX_TRACKED_USERS);
        assert!(!map.contains_key("u0"), "the oldest idle gate goes");
        assert!(map.contains_key("u1") && map.contains_key("u2") && map.contains_key("new"));
    }

    #[tokio::test]
    async fn observing_offline_ends_the_epoch() {
        let actor = "epoch-test-actor";
        {
            let e = EPOCHS.acquire(actor, Instant::now());
            e.sent_to.lock().await.insert("friend".into());
            EPOCHS.release(actor, &e, Instant::now());
        }
        observe_offline(actor).await;
        let e = EPOCHS.acquire(actor, Instant::now());
        assert!(e.sent_to.lock().await.is_empty());
        EPOCHS.release(actor, &e, Instant::now());
        assert_eq!(EPOCHS.lock().get(actor).map(|e| e.refs), Some(0));
        observe_offline("").await;
        assert!(!EPOCHS.lock().contains_key(""));
    }

    /// A step that was not cut gives its connection back, whether it
    /// worked or failed: a pool of one still has the same backend. Only a
    /// cut one is closed.
    #[tokio::test]
    async fn a_step_that_ran_keeps_its_connection() {
        use crate::export::pgcancel::tests::{backend_of, test_pool};
        let Some(pool) = test_pool(1).await else {
            return;
        };
        let before = backend_of(&pool).await;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        for out in [Ok(()), Err(Fail::from("a failure"))] {
            let sess = session(&pool, deadline).await.unwrap();
            let _ = settle(out, sess);
            assert_eq!(backend_of(&pool).await, before);
        }
        let cut = Err::<(), _>(Fail {
            text: CUT.to_string(),
            deadline: true,
        });
        let sess = session(&pool, deadline).await.unwrap();
        let _ = settle(cut, sess);
        assert_ne!(backend_of(&pool).await, before);
    }
}
