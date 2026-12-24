//! Upcoming server event notices (services/server_event_worker.go and
//! repository/sqlite_server_event_delivery.go on PostgreSQL): every 15
//! seconds, events starting within 15 minutes are walked by id, and each
//! interested member gets one delivery row per scheduled start, an inbox
//! row unless they turned the notice off, and a queued e-mail when their
//! address and preferences allow it. Each drain is bounded to 10 seconds
//! and 20 pages; the cursors survive between ticks.
use crate::logx::err_text;

use crate::gotime::{fixed_nanos, now_nanos};
use sqlx::{PgPool, Row};
use std::time::Duration;

const INTERVAL: Duration = Duration::from_secs(15);
const TIMEOUT: Duration = Duration::from_secs(10);
const EVENT_PAGE: i64 = 50;
const USER_PAGE: i64 = 100;
const DRAIN_PAGES: usize = 20;
const WINDOW_NANOS: i128 = 15 * 60 * 1_000_000_000;

#[derive(Clone)]
struct Candidate {
    id: String,
    version: i64,
    starts_at: i64,
}

#[derive(Default)]
struct Cursors {
    event: String,
    selected: Option<Candidate>,
    recipient: String,
}

/// serverEventNoticePreferenceEnabled and friendAnniversaryEnabled: the
/// `notifications.<key>` switch, on when absent, off when malformed.
pub fn notice_enabled(raw: Option<&str>, key: &str) -> bool {
    use crate::gojson::{Value, parse_document};
    let Some(raw) = raw else { return true };
    let Some(Value::Object(root)) = parse_document(raw.as_bytes()) else {
        return false;
    };
    let Some(n) = root
        .iter()
        .rev()
        .find(|(k, _)| k == "notifications")
        .map(|(_, v)| v)
    else {
        return true;
    };
    let Value::Object(n) = n else {
        return false;
    };
    match n.iter().rev().find(|(k, _)| k == key).map(|(_, v)| v) {
        None => true,
        Some(v) => matches!(v, Value::Bool(true)),
    }
}

fn db(e: sqlx::Error) -> String {
    err_text(&e)
}

async fn due_candidates(pool: &PgPool, now: i128, after: &str) -> Result<Vec<Candidate>, String> {
    let rows = sqlx::query(concat!(
        "SELECT id,version,",
        crate::epoch_micros!("starts_at"),
        " FROM server_events WHERE status='scheduled' AND starts_at>$1::timestamptz AND starts_at<=$2::timestamptz AND id>$3 ORDER BY id ASC LIMIT $4"
    ))
    .bind(fixed_nanos(now))
    .bind(fixed_nanos(now + WINDOW_NANOS))
    .bind(after)
    .bind(EVENT_PAGE)
    .fetch_all(pool)
    .await
    .map_err(db)?;
    rows.iter()
        .map(|r| {
            Ok(Candidate {
                id: r.try_get(0).map_err(db)?,
                version: r.try_get(1).map_err(db)?,
                starts_at: r.try_get(2).map_err(db)?,
            })
        })
        .collect()
}

async fn interested_page(pool: &PgPool, event: &str, after: &str) -> Result<Vec<String>, String> {
    sqlx::query_scalar(
        "SELECT r.user_id FROM server_event_rsvps r \
         JOIN server_events e ON e.id=r.event_id \
         JOIN server_members sm ON sm.server_id=e.server_id AND sm.user_id=r.user_id \
         LEFT JOIN server_event_deliveries d ON d.event_id=e.id AND d.user_id=r.user_id AND d.starts_at=e.starts_at \
         WHERE r.event_id=$1 AND r.user_id>$2 AND e.status='scheduled' AND d.event_id IS NULL \
         ORDER BY r.user_id ASC LIMIT $3",
    )
    .bind(event)
    .bind(after)
    .bind(USER_PAGE)
    .fetch_all(pool)
    .await
    .map_err(db)
}

/// Deliver: everything for one recipient in one transaction, then the
/// worker's broadcastNotificationCreate of the committed inbox row.
async fn deliver(
    pool: &PgPool,
    event_id: &str,
    version: i64,
    user_id: &str,
    now: i128,
) -> Result<(), String> {
    let mut created = None;
    deliver_tx(pool, event_id, version, user_id, now, &mut created).await?;
    if let Some(n) = created {
        super::push::create(user_id, &n);
    }
    Ok(())
}

async fn deliver_tx(
    pool: &PgPool,
    event_id: &str,
    version: i64,
    user_id: &str,
    now: i128,
    out: &mut Option<String>,
) -> Result<(), String> {
    let mut tx = pool.begin().await.map_err(db)?;
    let locked = sqlx::query(
        "UPDATE server_events SET status=status WHERE id=$1 AND version=$2 AND status='scheduled'",
    )
    .bind(event_id)
    .bind(version)
    .execute(&mut *tx)
    .await
    .map_err(db)?
    .rows_affected();
    if locked != 1 {
        return tx.commit().await.map_err(db);
    }
    let row = sqlx::query(concat!(
        "SELECT server_id,name,",
        crate::epoch_micros!("starts_at"),
        ",version,status FROM server_events WHERE id=$1"
    ))
    .bind(event_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(db)?;
    let Some(row) = row else {
        return tx.commit().await.map_err(db);
    };
    let server_id: String = row.try_get(0).map_err(db)?;
    let name: String = row.try_get(1).map_err(db)?;
    let start: i64 = row.try_get(2).map_err(db)?;
    let current_version: i64 = row.try_get(3).map_err(db)?;
    let status: String = row.try_get(4).map_err(db)?;
    let start_nanos = start as i128 * 1000;
    if current_version != version
        || status != "scheduled"
        || start_nanos <= now
        || start_nanos > now + WINDOW_NANOS
    {
        return tx.commit().await.map_err(db);
    }
    let created = sqlx::query(
        "INSERT INTO user_preferences(user_id,data) VALUES($1,'{}') ON CONFLICT(user_id) DO NOTHING",
    )
    .bind(user_id)
    .execute(&mut *tx)
    .await
    .map_err(db)?
    .rows_affected();
    let pref_lock = sqlx::query("UPDATE user_preferences SET data=data WHERE user_id=$1")
        .bind(user_id)
        .execute(&mut *tx)
        .await
        .map_err(db)?
        .rows_affected();
    if pref_lock == 0 {
        return Err(format!(
            "preference row missing for existing user {user_id:?}"
        ));
    }
    let raw: Option<Option<String>> =
        sqlx::query_scalar("SELECT data FROM user_preferences WHERE user_id=$1")
            .bind(user_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(db)?;
    let raw = raw.flatten();
    let app_notice = notice_enabled(raw.as_deref(), "upcomingEventNotifications");
    let member = sqlx::query(
        "UPDATE server_members SET server_id=server_id WHERE server_id=$1 AND user_id=$2",
    )
    .bind(&server_id)
    .bind(user_id)
    .execute(&mut *tx)
    .await
    .map_err(db)?
    .rows_affected();
    if member == 0 {
        if created == 1 {
            sqlx::query("DELETE FROM user_preferences WHERE user_id=$1")
                .bind(user_id)
                .execute(&mut *tx)
                .await
                .map_err(db)?;
        }
        return tx.commit().await.map_err(db);
    }
    let rsvp = sqlx::query(
        "UPDATE server_event_rsvps SET user_id=user_id WHERE event_id=$1 AND user_id=$2",
    )
    .bind(event_id)
    .bind(user_id)
    .execute(&mut *tx)
    .await
    .map_err(db)?
    .rows_affected();
    if rsvp == 0 {
        return tx.commit().await.map_err(db);
    }
    let canonical = fixed_nanos(start_nanos);
    let inserted = sqlx::query(
        "INSERT INTO server_event_deliveries(event_id,user_id,starts_at) VALUES($1,$2,$3::timestamptz) ON CONFLICT(event_id,user_id,starts_at) DO NOTHING",
    )
    .bind(event_id)
    .bind(user_id)
    .bind(&canonical)
    .execute(&mut *tx)
    .await
    .map_err(db)?
    .rows_affected();
    if inserted == 0 {
        return tx.commit().await.map_err(db);
    }
    if app_notice {
        let id = crate::auth::repo::random_hex(8);
        // json.Marshal(map[string]string): sorted keys, HTML escapes.
        let payload = crate::goresp::Obj::new()
            .str("action", "server_event_upcoming")
            .str("body", "An event you marked as interested in starts soon.")
            .str("event_id", event_id)
            .str("title", &name)
            .finish();
        sqlx::query(
            "INSERT INTO notifications(id,user_id,kind,server_id,payload) VALUES($1,$2,$3,$4,$5)",
        )
        .bind(&id)
        .bind(user_id)
        .bind("system")
        .bind(&server_id)
        .bind(&payload)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
        sqlx::query(
            "UPDATE server_event_deliveries SET notification_id=$1 WHERE event_id=$2 AND user_id=$3 AND starts_at=$4::timestamptz AND notification_id IS NULL",
        )
        .bind(&id)
        .bind(event_id)
        .bind(user_id)
        .bind(&canonical)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
        // The delivered models.Notification: server_id set, no actor.
        *out = Some(
            super::push::created_json(&mut tx, &id, false)
                .await
                .map_err(db)?
                .ok_or_else(|| "sql: no rows in result set".to_string())?,
        );
    }
    let eligible: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM users u \
         WHERE u.id=$1 AND u.email IS NOT NULL AND u.email<>'' AND u.email_verified_at IS NOT NULL \
         AND u.deleted_at IS NULL AND u.is_bot=0 \
         AND NOT EXISTS(SELECT 1 FROM account_lifecycle l WHERE l.user_id=u.id AND l.disabled_at IS NOT NULL))",
    )
    .bind(user_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(db)?;
    if eligible && crate::email::category_allowed(raw.as_deref(), "social") {
        let job = crate::auth::repo::random_hex(8);
        sqlx::query(
            "INSERT INTO email_delivery_jobs(id,user_id,category,dedupe_key,subject,body_html,server_event_id,server_event_starts_at) \
             VALUES($1,$2,$3,$4,$5,$6,$7,$8::timestamptz) ON CONFLICT(user_id,category,dedupe_key) DO NOTHING",
        )
        .bind(&job)
        .bind(user_id)
        .bind("social")
        .bind(format!("server-event:{event_id}:{canonical}"))
        .bind("An event you marked as interested in starts soon")
        .bind("<p>An event you marked as interested in starts soon.</p>")
        .bind(event_id)
        .bind(&canonical)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
    }
    tx.commit().await.map_err(db)
}

/// Tick: one event, one recipient page.
async fn tick(pool: &PgPool, c: &mut Cursors) -> Result<(), String> {
    let now = now_nanos();
    let candidates = due_candidates(pool, now, &c.event).await?;
    match &c.selected {
        None => {
            let Some(first) = candidates.first() else {
                c.event.clear();
                return Ok(());
            };
            c.selected = Some(first.clone());
            c.recipient.clear();
        }
        Some(sel) => {
            let sel = sel.clone();
            match candidates.iter().find(|x| x.id == sel.id) {
                Some(fresh) => {
                    if fresh.starts_at != sel.starts_at {
                        c.recipient.clear();
                    }
                    c.selected = Some(fresh.clone());
                }
                None => {
                    c.event = sel.id;
                    c.selected = None;
                    c.recipient.clear();
                    return Ok(());
                }
            }
        }
    }
    let sel = c.selected.clone().expect("selected");
    let users = interested_page(pool, &sel.id, &c.recipient).await?;
    if users.is_empty() {
        c.event = sel.id;
        c.selected = None;
        c.recipient.clear();
        return Ok(());
    }
    let mut first_err = None;
    for user in &users {
        if let Err(e) = deliver(pool, &sel.id, sel.version, user, now_nanos()).await
            && first_err.is_none()
        {
            first_err = Some(e);
        }
        c.recipient = user.clone();
    }
    if (users.len() as i64) < USER_PAGE {
        c.event = sel.id;
        c.selected = None;
        c.recipient.clear();
    }
    first_err.map_or(Ok(()), Err)
}

async fn drain(pool: &PgPool, c: &mut Cursors) -> Result<(), String> {
    for _ in 0..DRAIN_PAGES {
        tick(pool, c).await?;
        if c.selected.is_none() && c.event.is_empty() {
            return Ok(());
        }
    }
    Ok(())
}

/// ServerEventWorker.Start: a drain now, then every 15 seconds.
pub fn start(pool: PgPool) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut cursors = Cursors::default();
        let mut ticker = tokio::time::interval(INTERVAL);
        loop {
            ticker.tick().await;
            match tokio::time::timeout(TIMEOUT, drain(&pool, &mut cursors)).await {
                Ok(Err(e)) => {
                    eprintln!(
                        "WARN server_event_notifications event notification delivery failed err={e}"
                    );
                    crate::logx::Rec::warn(
                        "server_event_notifications",
                        "event notification delivery failed",
                    )
                    .err("err", &crate::logx::err_text(&e))
                    .forward();
                }
                Err(_) => {
                    eprintln!(
                        "WARN server_event_notifications event notification delivery failed err=context deadline exceeded"
                    );
                    crate::logx::Rec::warn(
                        "server_event_notifications",
                        "event notification delivery failed",
                    )
                    .err("err", "context deadline exceeded")
                    .forward();
                }
                Ok(Ok(())) => {}
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notice_switch_like_go() {
        let k = "upcomingEventNotifications";
        assert!(notice_enabled(None, k));
        assert!(notice_enabled(Some("{}"), k));
        assert!(!notice_enabled(Some("null"), k));
        assert!(!notice_enabled(Some("{\"notifications\":null}"), k));
        assert!(!notice_enabled(
            Some("{\"notifications\":{\"upcomingEventNotifications\":null}}"),
            k
        ));
        assert!(notice_enabled(
            Some("{\"notifications\":{\"upcomingEventNotifications\":true}}"),
            k
        ));
        assert!(notice_enabled(
            Some("{\"notifications\":{\"Upcomingeventnotifications\":false}}"),
            k
        ));
        assert!(!notice_enabled(Some("[]"), k));
    }
}
