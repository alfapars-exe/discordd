//! Friend anniversaries (services/friend_anniversary_worker.go and
//! repository/sqlite_friend_anniversary_delivery.go on PostgreSQL): every 15
//! minutes, accepted friendships whose `anniversary_day` is today (29
//! February falls on 28 February in other years) get one decision row per
//! year and recipient, and an inbox row when the recipient keeps
//! `notifications.friendAnniversaryNotifications` on. Each drain is bounded
//! to 10 seconds and 20 pages of 100.
use crate::logx::err_text;

use crate::gotime::{fixed_nanos, now_nanos, utc_year};
use crate::notifications::server_events::notice_enabled;
use sqlx::{PgPool, Row};
use std::time::Duration;

const INTERVAL: Duration = Duration::from_secs(15 * 60);
const TIMEOUT: Duration = Duration::from_secs(10);
const PAGE: i64 = 100;
const DRAIN_PAGES: usize = 20;

fn leap(year: i64) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

/// now.Format("01-02") of a UTC time.
fn month_day(nanos: i128) -> String {
    let f = fixed_nanos(nanos);
    let date = f.split('T').next().unwrap_or("");
    date[date.len() - 5..].to_string()
}

fn db(e: sqlx::Error) -> String {
    err_text(&e)
}

struct Candidate {
    id: String,
    user_id: String,
    friend_id: String,
    accepted_at: i64,
    day: String,
}

#[derive(Default)]
struct Cursor {
    after: String,
    day: String,
}

async fn due_candidates(
    pool: &PgPool,
    day: &str,
    include_leap: bool,
    after: &str,
) -> Result<Vec<Candidate>, String> {
    let sql = if include_leap {
        concat!(
            "SELECT id,user_id,friend_id,",
            crate::epoch_micros!("accepted_at"),
            ",anniversary_day FROM friendships WHERE status='accepted' AND anniversary_day IN ($1,$2) AND id>$3 ORDER BY id ASC LIMIT $4"
        )
    } else {
        concat!(
            "SELECT id,user_id,friend_id,",
            crate::epoch_micros!("accepted_at"),
            ",anniversary_day FROM friendships WHERE status='accepted' AND anniversary_day=$1 AND id>$2 ORDER BY id ASC LIMIT $3"
        )
    };
    let mut q = sqlx::query(sql).bind(day);
    if include_leap {
        q = q.bind("02-29");
    }
    let rows = q
        .bind(after)
        .bind(PAGE)
        .fetch_all(pool)
        .await
        .map_err(|e| format!("friend anniversary candidates: {e}", e = err_text(&e)))?;
    let mut out = Vec::new();
    for r in &rows {
        let accepted: Option<i64> = r.try_get(3).map_err(db)?;
        let day: Option<String> = r.try_get(4).map_err(db)?;
        let (Some(accepted), Some(day)) = (accepted, day) else {
            return Err("friend anniversary candidate scan: NULL".into());
        };
        out.push(Candidate {
            id: r.try_get(0).map_err(db)?,
            user_id: r.try_get(1).map_err(db)?,
            friend_id: r.try_get(2).map_err(db)?,
            accepted_at: accepted,
            day,
        });
    }
    Ok(out)
}

/// friendAnniversaryDue.
fn due(day: &str, accepted_micros: i64, year: i64, now: i128) -> bool {
    if utc_year(now) != year || utc_year(accepted_micros as i128 * 1000) >= year {
        return false;
    }
    let expected = if day == "02-29" && !leap(year) {
        "02-28"
    } else {
        day
    };
    expected == month_day(now)
}

const ELIGIBLE: &str = "SELECT EXISTS(SELECT 1 FROM users u WHERE u.id=$1 AND u.deleted_at IS NULL AND u.is_bot=0 AND NOT EXISTS(SELECT 1 FROM account_lifecycle l WHERE l.user_id=u.id AND l.disabled_at IS NOT NULL))";

/// Deliver for one recipient, in one transaction, then the worker's
/// broadcastNotificationCreate of the committed inbox row.
async fn deliver(
    pool: &PgPool,
    friendship: &str,
    year: i64,
    recipient: &str,
    now: i128,
) -> Result<(), String> {
    let mut out = None;
    deliver_tx(pool, friendship, year, recipient, now, &mut out).await?;
    if let Some(n) = out {
        crate::notifications::push::create(recipient, &n);
    }
    Ok(())
}

async fn deliver_tx(
    pool: &PgPool,
    friendship: &str,
    year: i64,
    recipient: &str,
    now: i128,
    out: &mut Option<String>,
) -> Result<(), String> {
    let mut tx = pool.begin().await.map_err(db)?;
    let eligible: bool = sqlx::query_scalar(ELIGIBLE)
        .bind(recipient)
        .fetch_one(&mut *tx)
        .await
        .map_err(db)?;
    if !eligible {
        return tx.commit().await.map_err(db);
    }
    sqlx::query(
        "INSERT INTO user_preferences(user_id,data) SELECT $1,'{}' WHERE EXISTS(SELECT 1 FROM users WHERE id=$2 AND deleted_at IS NULL) ON CONFLICT(user_id) DO NOTHING",
    )
    .bind(recipient)
    .bind(recipient)
    .execute(&mut *tx)
    .await
    .map_err(db)?;
    sqlx::query("UPDATE user_preferences SET data=data WHERE user_id=$1")
        .bind(recipient)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
    let prefs: Option<Option<String>> =
        sqlx::query_scalar("SELECT data FROM user_preferences WHERE user_id=$1")
            .bind(recipient)
            .fetch_optional(&mut *tx)
            .await
            .map_err(db)?;
    let prefs = prefs.flatten();
    let locked =
        sqlx::query("UPDATE friendships SET status=status WHERE id=$1 AND status='accepted'")
            .bind(friendship)
            .execute(&mut *tx)
            .await
            .map_err(db)?
            .rows_affected();
    if locked == 0 {
        return tx.commit().await.map_err(db);
    }
    let row = sqlx::query(concat!(
        "SELECT user_id,friend_id,",
        crate::epoch_micros!("accepted_at"),
        ",anniversary_day FROM friendships WHERE id=$1 AND status='accepted'"
    ))
    .bind(friendship)
    .fetch_optional(&mut *tx)
    .await
    .map_err(db)?;
    let Some(row) = row else {
        return tx.commit().await.map_err(db);
    };
    let user_id: String = row.try_get(0).map_err(db)?;
    let friend_id: String = row.try_get(1).map_err(db)?;
    let accepted: Option<i64> = row.try_get(2).map_err(db)?;
    let day: Option<String> = row.try_get(3).map_err(db)?;
    let (Some(accepted), Some(day)) = (accepted, day) else {
        return Err("converting NULL to string is unsupported".into());
    };
    if recipient != user_id && recipient != friend_id {
        return tx.commit().await.map_err(db);
    }
    let actor = if recipient == friend_id {
        &user_id
    } else {
        &friend_id
    };
    let actor_ok: bool = sqlx::query_scalar(ELIGIBLE)
        .bind(actor)
        .fetch_one(&mut *tx)
        .await
        .map_err(db)?;
    if !actor_ok {
        return tx.commit().await.map_err(db);
    }
    let blocked: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM friendships b WHERE b.status='blocked' AND ((b.user_id=$1 AND b.friend_id=$2) OR (b.user_id=$3 AND b.friend_id=$4)))",
    )
    .bind(&user_id)
    .bind(&friend_id)
    .bind(&friend_id)
    .bind(&user_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(db)?;
    if blocked || !due(&day, accepted, year, now) {
        return tx.commit().await.map_err(db);
    }
    let inserted = sqlx::query(
        "INSERT INTO friendship_anniversary_deliveries (friendship_id,anniversary_year,recipient_id) VALUES($1,$2,$3) ON CONFLICT DO NOTHING",
    )
    .bind(friendship)
    .bind(year as i32)
    .bind(recipient)
    .execute(&mut *tx)
    .await
    .map_err(db)?
    .rows_affected();
    if inserted == 0 || !notice_enabled(prefs.as_deref(), "friendAnniversaryNotifications") {
        return tx.commit().await.map_err(db);
    }
    let years = year - utc_year(accepted as i128 * 1000);
    // json.Marshal(map[string]any): sorted keys.
    let payload = format!("{{\"action\":\"friend_anniversary\",\"years\":{years}}}");
    let id = format!("friend-anniversary:{friendship}:{year}:{recipient}");
    sqlx::query(
        "INSERT INTO notifications(id,user_id,kind,actor_id,payload) VALUES($1,$2,$3,$4,$5)",
    )
    .bind(&id)
    .bind(recipient)
    .bind("system")
    .bind(actor)
    .bind(&payload)
    .execute(&mut *tx)
    .await
    .map_err(db)?;
    sqlx::query(
        "UPDATE friendship_anniversary_deliveries SET notification_id=$1 WHERE friendship_id=$2 AND anniversary_year=$3 AND recipient_id=$4 AND notification_id IS NULL",
    )
    .bind(&id)
    .bind(friendship)
    .bind(year as i32)
    .bind(recipient)
    .execute(&mut *tx)
    .await
    .map_err(db)?;
    let _: Option<String> =
        sqlx::query_scalar("SELECT CAST(created_at AS TEXT) FROM notifications WHERE id=$1")
            .bind(&id)
            .fetch_one(&mut *tx)
            .await
            .map_err(db)?;
    // The actor read Go scans into non-null strings: a NULL status or
    // created_at fails the whole delivery.
    let actor_row = sqlx::query(
        "SELECT id,username,display_name,avatar_url,status,custom_status,CAST(created_at AS TEXT) FROM users WHERE id=$1",
    )
    .bind(actor)
    .fetch_one(&mut *tx)
    .await
    .map_err(db)?;
    let status: Option<String> = actor_row.try_get(4).map_err(db)?;
    let created: Option<String> = actor_row.try_get(6).map_err(db)?;
    if status.is_none() || created.is_none() {
        return Err("converting NULL to string is unsupported".into());
    }
    // The delivered models.Notification with its actor.
    *out = Some(
        crate::notifications::push::created_json(&mut tx, &id, true)
            .await
            .map_err(db)?
            .ok_or_else(|| "sql: no rows in result set".to_string())?,
    );
    tx.commit().await.map_err(db)
}

async fn tick(pool: &PgPool, c: &mut Cursor) -> Result<(), String> {
    let now = now_nanos();
    let day = month_day(now);
    let year = utc_year(now);
    let include_leap = day == "02-28" && !leap(year);
    if c.day != day {
        c.after.clear();
        c.day = day.clone();
    }
    let candidates = due_candidates(pool, &day, include_leap, &c.after).await?;
    if candidates.is_empty() {
        c.after.clear();
        return Ok(());
    }
    for cand in &candidates {
        let years = year - utc_year(cand.accepted_at as i128 * 1000);
        let day_due = if cand.day == "02-29" && !leap(year) {
            day == "02-28"
        } else {
            cand.day == day
        };
        if years >= 1 && day_due {
            for (recipient, _) in [
                (&cand.user_id, &cand.friend_id),
                (&cand.friend_id, &cand.user_id),
            ] {
                deliver(pool, &cand.id, year, recipient, now).await?;
            }
        }
        c.after = cand.id.clone();
    }
    if (candidates.len() as i64) < PAGE {
        c.after.clear();
    }
    Ok(())
}

async fn drain(pool: &PgPool, c: &mut Cursor) -> Result<(), String> {
    for _ in 0..DRAIN_PAGES {
        tick(pool, c).await?;
        if c.after.is_empty() {
            return Ok(());
        }
    }
    Ok(())
}

/// FriendAnniversaryWorker.Start: a drain now, then every 15 minutes.
pub fn start(pool: PgPool) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut cursor = Cursor::default();
        let mut ticker = tokio::time::interval(INTERVAL);
        loop {
            ticker.tick().await;
            match tokio::time::timeout(TIMEOUT, drain(&pool, &mut cursor)).await {
                Ok(Err(e)) => {
                    eprintln!(
                        "WARN friend_anniversary_notifications friend anniversary delivery failed err={e}"
                    );
                    crate::logx::Rec::warn(
                        "friend_anniversary_notifications",
                        "friend anniversary delivery failed",
                    )
                    .err("err", &crate::logx::err_text(&e))
                    .forward();
                }
                Err(_) => {
                    eprintln!(
                        "WARN friend_anniversary_notifications friend anniversary delivery failed err=context deadline exceeded"
                    );
                    crate::logx::Rec::warn(
                        "friend_anniversary_notifications",
                        "friend anniversary delivery failed",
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
    fn dates_like_go() {
        // 2025-02-28T12:00:00Z
        let now: i128 = 1_740_744_000 * 1_000_000_000;
        assert_eq!(month_day(now), "02-28");
        assert_eq!(utc_year(now), 2025);
        // accepted 2024-02-29
        let accepted = 1_709_208_000_000_000i64;
        assert!(due("02-29", accepted, 2025, now));
        assert!(!due("02-28", accepted, 2024, now));
        assert!(leap(2024) && !leap(2100) && leap(2000));
    }
}
