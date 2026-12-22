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

use crate::gojson::{self, Value};
use crate::goresp::json_string;
use crate::hub::publish;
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

/// Whether the actor is in the hub's visible-presence set
/// (containsOnlineID(GetVisibleOnlineUserIDs(), actor)).
fn visible(actor: &str) -> bool {
    publish::visible_online_user_ids()
        .iter()
        .any(|u| u == actor)
}

/// notifyOnlineAfterPresence and logOnlineFriendFailure: one bounded run
/// for a user whose visible presence was just committed and broadcast. A
/// failure is logged once, with the run's counters.
pub async fn notify_online_presence(pool: &PgPool, actor: &str) {
    let start = Instant::now();
    let mut counts = Counts::default();
    let mut stopped = STOPPED.subscribe();
    let outcome = if *stopped.borrow() {
        Err(Failure::Canceled)
    } else {
        tokio::select! {
            r = tokio::time::timeout(NOTIFY_TIMEOUT, notify_online(pool, actor, &mut counts)) => match r {
                Ok(Ok(())) => Ok(()),
                Ok(Err(text)) => Err(Failure::Internal(text)),
                Err(_) => Err(Failure::Deadline),
            },
            _ = stopped.wait_for(|s| *s) => Err(Failure::Canceled),
        }
    };
    let (level, kind, cause) = match outcome {
        Ok(()) | Err(Failure::Canceled) => return,
        Err(Failure::Deadline) => (
            crate::admin::applog::Level::Warn,
            "timeout",
            "context deadline exceeded".to_string(),
        ),
        Err(Failure::Internal(text)) => (crate::admin::applog::Level::Error, "internal", text),
    };
    let err = format!(
        "online friend notifications failed (processed={} delivered={} skipped={} failed={}): {cause}",
        counts.processed, counts.delivered, counts.skipped, counts.failed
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

enum Failure {
    Canceled,
    Deadline,
    Internal(String),
}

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
/// only one production wires). `Err` is the first failure's text; recipients
/// after a failed one are still tried.
async fn notify_online(pool: &PgPool, actor_id: &str, counts: &mut Counts) -> Result<(), String> {
    if actor_id.is_empty() {
        return Err("online friend notifier: actor ID is required".into());
    }
    let db = |e: sqlx::Error| crate::logx::db_err_text(&e);
    let mut conn = pool
        .acquire()
        .await
        .map_err(|e| format!("online friend notifier: load actor: {}", db(e)))?;
    let actor = crate::auth::repo::user_by_id(&mut conn, actor_id)
        .await
        .map_err(|e| {
            format!(
                "online friend notifier: load actor: failed to get user by id: {}",
                db(e)
            )
        })?
        .ok_or("online friend notifier: load actor: not found")?;
    if actor.id != actor_id || actor.status == "offline" || !visible(actor_id) {
        return Ok(());
    }

    let held = Held {
        epochs: &EPOCHS,
        actor: actor_id,
        epoch: EPOCHS.acquire(actor_id, Instant::now()),
    };
    let mut sent_to = held.epoch.sent_to.lock().await;

    // prefs.Get: no row reads as '{}', and stored data passes the
    // device-local filter (which refuses anything but an object).
    let stored: Option<String> =
        sqlx::query_scalar("SELECT data FROM user_preferences WHERE user_id = $1")
            .bind(actor_id)
            .fetch_optional(&mut *conn)
            .await
            .map_err(|e| {
                format!(
                    "online friend notifier: load actor preferences: read preferences: {}",
                    db(e)
                )
            })?;
    let actor_prefs = match stored {
        None => "{}".to_string(),
        Some(raw) => crate::users::prefs::filter(raw.as_bytes()).ok_or(
            "online friend notifier: load actor preferences: read preferences: invalid stored preferences",
        )?,
    };
    let share = SHARES
        .decode(actor_prefs.as_bytes())
        .map_err(|e| format!("online friend notifier: read actor privacy preferences: {e}"))?;
    if share == Some(false) {
        return Ok(());
    }

    let candidates = list_candidates(&mut conn, actor_id).await?;
    let actor_name = match actor.display_name.as_deref() {
        Some(d) if !d.is_empty() => d,
        _ => actor.username.as_str(),
    };
    // json.Marshal(map[string]string{…}): sorted keys.
    let payload = format!(
        "{{\"action\":\"friend_online\",\"body\":{},\"title\":\"Friend is online\"}}",
        json_string(&format!("{actor_name} is now online."))
    );

    let mut first_err: Option<String> = None;
    for candidate in candidates {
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
                first_err.get_or_insert(format!(
                    "online friend notifier: recipient preferences: {e}"
                ));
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
        match create_if_eligible(&mut conn, actor_id, recipient, &payload).await {
            Err(e) => {
                counts.failed += 1;
                first_err.get_or_insert(format!(
                    "online friend notifier: create notification: create guarded online friend notification: {e}"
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
/// frame carries it.
async fn create_if_eligible(
    conn: &mut PgConnection,
    actor: &str,
    recipient: &str,
    payload: &str,
) -> Result<Option<String>, String> {
    use sqlx::Connection;
    let db = |e: sqlx::Error| crate::logx::db_err_text(&e);
    let id = crate::auth::repo::random_hex(8);
    let mut tx = conn
        .begin()
        .await
        .map_err(|e| format!("failed to begin transaction: {}", db(e)))?;
    match guarded_insert(&mut tx, &id, actor, recipient, payload).await {
        Err(e) => {
            // database.WithTx: the rollback's own failure is appended.
            match tx.rollback().await {
                Ok(()) => Err(e),
                Err(rb) => Err(format!("{e} (rollback also failed: {})", db(rb))),
            }
        }
        Ok(created) => {
            tx.commit()
                .await
                .map_err(|e| format!("failed to commit transaction: {}", db(e)))?;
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
    let sharing = SHARES
        .stored(prefs[0].as_deref(), true)
        .map_err(|e| format!("decode actor online-sharing preference: {e}"))?;
    let enabled = WANTS
        .stored(prefs[1].as_deref(), false)
        .map_err(|e| format!("decode recipient online-notification preference: {e}"))?;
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

/// encoding/json's text for a document that does not parse. Go names the
/// offending byte; this port does not track it.
const SYNTAX: &str = "invalid character in preferences JSON";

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
}
