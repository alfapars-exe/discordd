//! Message reminders: services/reminder_service.go (the service and the
//! MessageReminderWorker) and repository/sqlite_reminder.go (its
//! PostgreSQL form). Due times are stored to the whole second, as Go binds
//! them ('2006-01-02 15:04:05' text read in the session's UTC zone).

use super::saved::{dm_channel_members, dm_message_channel};
use super::{ExtrasResult, MsgExtras, bad_request, forbidden, generate_id, internal, not_found};
use crate::epoch_micros;
use crate::goresp::{GoError, Obj, Sentinel};
use crate::gotime::{self, rfc3339_nano};
use crate::messages::service::can_read;
use sha1::{Digest, Sha1};
use sqlx::postgres::PgRow;
use sqlx::{PgConnection, PgPool, Row};
use std::time::Duration;

const NANOS: i128 = 1_000_000_000;

/// models.MessageReminder.
#[derive(Debug, Clone)]
pub struct Reminder {
    pub id: String,
    pub user_id: String,
    pub source_kind: String,
    pub server_id: Option<String>,
    pub channel_id: String,
    pub message_id: String,
    /// Unix microseconds.
    pub due_at: i64,
    pub status: String,
    pub notification_id: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    pub delivered_at: Option<i64>,
}

impl Reminder {
    pub fn to_json(&self) -> String {
        Obj::new()
            .str("id", &self.id)
            .str("user_id", &self.user_id)
            .str("source_kind", &self.source_kind)
            .opt_str("server_id", self.server_id.as_deref())
            .str("channel_id", &self.channel_id)
            .str("message_id", &self.message_id)
            .str("due_at", &rfc3339_nano(self.due_at))
            .str("status", &self.status)
            .opt_str("notification_id", self.notification_id.as_deref())
            .str("created_at", &rfc3339_nano(self.created_at))
            .str("updated_at", &rfc3339_nano(self.updated_at))
            .opt_str(
                "delivered_at",
                self.delivered_at.map(rfc3339_nano).as_deref(),
            )
            .finish()
    }
}

macro_rules! reminder_select {
    () => {
        concat!(
            "SELECT id, user_id, source_kind, server_id, channel_id, message_id, ",
            epoch_micros!("due_at"),
            ", status, notification_id, ",
            epoch_micros!("created_at"),
            ", ",
            epoch_micros!("updated_at"),
            ", ",
            epoch_micros!("delivered_at"),
            " FROM message_reminders"
        )
    };
}

/// scanReminder.
fn scan(row: &PgRow) -> Result<Reminder, sqlx::Error> {
    Ok(Reminder {
        id: row.try_get(0)?,
        user_id: row.try_get(1)?,
        source_kind: row.try_get(2)?,
        server_id: row.try_get(3)?,
        channel_id: row.try_get(4)?,
        message_id: row.try_get(5)?,
        due_at: row.try_get(6)?,
        status: row.try_get(7)?,
        notification_id: row.try_get(8)?,
        created_at: row.try_get(9)?,
        updated_at: row.try_get(10)?,
        delivered_at: row.try_get(11)?,
    })
}

/// reminderTime: whole-second UTC text, bound with an explicit zone.
fn db_time(nanos: i128) -> String {
    let micros = (nanos.div_euclid(NANOS) * 1_000_000) as i64;
    let s = rfc3339_nano(micros);
    format!("{} {}+00", &s[..10], &s[11..19])
}

async fn get(db: &mut PgConnection, user: &str, id: &str) -> Result<Option<Reminder>, sqlx::Error> {
    let row = sqlx::query(concat!(
        reminder_select!(),
        " WHERE id = $1 AND user_id = $2"
    ))
    .bind(id)
    .bind(user)
    .fetch_optional(db)
    .await?;
    row.as_ref().map(scan).transpose()
}

/// uuid.Parse for a 36-byte string (the only length Create accepts),
/// lower-cased as token.String() prints it.
fn parse_uuid(s: &str) -> Option<String> {
    let b = s.as_bytes();
    if b.len() != 36 || b[8] != b'-' || b[13] != b'-' || b[18] != b'-' || b[23] != b'-' {
        return None;
    }
    let ok = b
        .iter()
        .enumerate()
        .all(|(i, c)| matches!(i, 8 | 13 | 18 | 23) || c.is_ascii_hexdigit());
    ok.then(|| s.to_ascii_lowercase())
}

/// uuid.NewSHA1(uuid.NameSpaceOID, name).String().
fn uuid_sha1(name: &[u8]) -> String {
    const OID: [u8; 16] = [
        0x6b, 0xa7, 0xb8, 0x12, 0x9d, 0xad, 0x11, 0xd1, 0x80, 0xb4, 0x00, 0xc0, 0x4f, 0xd4, 0x30,
        0xc8,
    ];
    let mut h = Sha1::new();
    h.update(OID);
    h.update(name);
    let sum = h.finalize();
    let mut u = [0u8; 16];
    u.copy_from_slice(&sum[..16]);
    u[6] = (u[6] & 0x0f) | 0x50;
    u[8] = (u[8] & 0x3f) | 0x80;
    let hex: String = u.iter().map(|b| format!("{b:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

/// parseReminderDue: the due time in nanoseconds.
fn parse_due(raw: &str, now: i128) -> ExtrasResult<i128> {
    let due = gotime::parse_rfc3339(raw).ok_or_else(|| bad_request("due_at must be RFC3339"))?;
    if due <= now {
        return Err(bad_request("due_at must be in the future"));
    }
    if due > gotime::add_year(now) {
        return Err(bad_request("due_at must be within one year"));
    }
    Ok(due)
}

/// models.CreateMessageReminderRequest.
pub struct CreateRequest {
    pub request_id: String,
    pub source_kind: String,
    pub server_id: Option<String>,
    pub channel_id: String,
    pub message_id: String,
    pub due_at: String,
}

/// reminderReplayMatches.
fn replay_matches(stored: &Reminder, req: &CreateRequest) -> bool {
    let Some(due) = gotime::parse_rfc3339(&req.due_at) else {
        return false;
    };
    stored.server_id == req.server_id
        && stored.source_kind == req.source_kind
        && stored.channel_id == req.channel_id
        && stored.message_id == req.message_id
        && i128::from(stored.due_at) * 1000 == due.div_euclid(NANOS) * NANOS
}

fn conflict() -> GoError {
    GoError::new(
        Sentinel::Conflict,
        "reminder request identity reused with different data",
    )
}

impl MsgExtras {
    /// ReminderService.Create.
    pub async fn reminder_create(&self, user: &str, req: CreateRequest) -> ExtrasResult<String> {
        let mut conn = self
            .pool
            .acquire()
            .await
            .map_err(|e| internal("reminder create", e))?;
        let mut stable_id = String::new();
        if !req.request_id.is_empty() {
            let token = parse_uuid(&req.request_id)
                .filter(|t| t != "00000000-0000-0000-0000-000000000000")
                .ok_or_else(|| bad_request("request_id must be a nonzero UUID"))?;
            let name = format!("hichat.reminder\0{user}\0{token}");
            stable_id = uuid_sha1(name.as_bytes());
            match get(&mut conn, user, &stable_id).await {
                Ok(Some(stored)) => {
                    if !replay_matches(&stored, &req) {
                        return Err(conflict());
                    }
                    return Ok(stored.to_json());
                }
                Ok(None) => {}
                Err(e) => return Err(internal("get reminder", e)),
            }
        }
        let due = parse_due(&req.due_at, gotime::now_nanos())?;
        if req.channel_id.is_empty() || req.message_id.is_empty() {
            return Err(bad_request("channel_id and message_id are required"));
        }
        match req.source_kind.as_str() {
            "channel" => {
                let server = match &req.server_id {
                    Some(s) if !s.is_empty() => s.clone(),
                    _ => return Err(bad_request("server_id is required")),
                };
                match crate::messages::repo::message_by_id(&mut conn, &req.message_id).await {
                    Ok(Some(m)) if m.channel_id == req.channel_id => {}
                    _ => return Err(not_found("message not found")),
                }
                match crate::servers::repo::channel_by_id(&mut conn, &req.channel_id).await {
                    Ok(Some(c)) if c.server_id == server => {}
                    _ => return Err(not_found("channel not found")),
                }
                let p = crate::permcache::channel(&mut conn, user, &req.channel_id)
                    .await
                    .map_err(|e| internal("resolve channel permissions", e))?;
                if !can_read(p) {
                    return Err(forbidden("missing read permission"));
                }
            }
            "dm" => {
                if req.server_id.is_some() {
                    return Err(bad_request("server_id is not valid for a DM"));
                }
                match dm_message_channel(&mut conn, &req.message_id).await {
                    Some(c) if c == req.channel_id => {}
                    _ => return Err(not_found("message not found")),
                }
                let Some((u1, u2)) = dm_channel_members(&mut conn, &req.channel_id).await else {
                    return Err(not_found("DM channel not found"));
                };
                if u1 != user && u2 != user {
                    return Err(forbidden("not a DM member"));
                }
            }
            _ => return Err(bad_request("invalid source_kind")),
        }
        // sqliteReminderRepo.Create.
        let id = if stable_id.is_empty() {
            generate_id()
        } else {
            stable_id
        };
        sqlx::query(
            "INSERT INTO message_reminders (id,user_id,source_kind,server_id,channel_id,message_id,due_at) \
             VALUES ($1,$2,$3,$4,$5,$6,$7::timestamptz) ON CONFLICT(id) DO NOTHING",
        )
        .bind(&id)
        .bind(user)
        .bind(&req.source_kind)
        .bind(&req.server_id)
        .bind(&req.channel_id)
        .bind(&req.message_id)
        .bind(db_time(due))
        .execute(&mut *conn)
        .await
        .map_err(|e| internal("failed to create reminder", e))?;
        let got = get(&mut conn, user, &id)
            .await
            .map_err(|e| internal("get reminder", e))?
            .ok_or_else(|| not_found("reminder not found"))?;
        if got.server_id != req.server_id
            || got.source_kind != req.source_kind
            || got.channel_id != req.channel_id
            || got.message_id != req.message_id
            || i128::from(got.due_at) * 1000 != due.div_euclid(NANOS) * NANOS
        {
            return Err(conflict());
        }
        Ok(got.to_json())
    }

    /// ReminderService.List: `{"reminders":[...]}`.
    pub async fn reminder_list(&self, user: &str) -> ExtrasResult<String> {
        let rows = sqlx::query(concat!(
            reminder_select!(),
            " WHERE user_id = $1 AND status = 'scheduled' ORDER BY due_at, id"
        ))
        .bind(user)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| internal("list reminders", e))?;
        let mut items = Vec::new();
        for row in &rows {
            items.push(
                scan(row)
                    .map_err(|e| internal("scan reminder", e))?
                    .to_json(),
            );
        }
        Ok(Obj::new()
            .raw("reminders", &format!("[{}]", items.join(",")))
            .finish())
    }

    /// ReminderService.Update.
    pub async fn reminder_update(
        &self,
        user: &str,
        id: &str,
        due_raw: &str,
    ) -> ExtrasResult<String> {
        let due = parse_due(due_raw, gotime::now_nanos())?;
        let mut conn = self
            .pool
            .acquire()
            .await
            .map_err(|e| internal("reminder update", e))?;
        let res = sqlx::query(
            "UPDATE message_reminders SET due_at=$1::timestamptz,updated_at=CURRENT_TIMESTAMP \
             WHERE id=$2 AND user_id=$3 AND status='scheduled'",
        )
        .bind(db_time(due))
        .bind(id)
        .bind(user)
        .execute(&mut *conn)
        .await
        .map_err(|e| internal("update reminder", e))?;
        if res.rows_affected() == 0 {
            return Err(not_found("scheduled reminder not found"));
        }
        get(&mut conn, user, id)
            .await
            .map_err(|e| internal("get reminder", e))?
            .map(|r| r.to_json())
            .ok_or_else(|| not_found("reminder not found"))
    }

    /// ReminderService.Cancel.
    pub async fn reminder_cancel(&self, user: &str, id: &str) -> ExtrasResult<()> {
        let res = sqlx::query(
            "UPDATE message_reminders SET status='cancelled',updated_at=CURRENT_TIMESTAMP \
             WHERE id=$1 AND user_id=$2 AND status='scheduled'",
        )
        .bind(id)
        .bind(user)
        .execute(&self.pool)
        .await
        .map_err(|e| internal("cancel reminder", e))?;
        if res.rows_affected() == 0 {
            return Err(not_found("scheduled reminder not found"));
        }
        Ok(())
    }
}

/// The notification payload: json.Marshal of a map, keys sorted.
fn payload(reminder_id: &str) -> String {
    Obj::new()
        .str("body", "Kaydettiğiniz mesaja dönme zamanı.")
        .str("reminder_id", reminder_id)
        .str("title", "Mesaj hatırlatıcısı")
        .finish()
}

/// DeliverDue: up to `limit` due reminders become system notifications in
/// one transaction on `conn` (database/sql's Tx keeps one connection).
/// Returns how many were delivered.
async fn deliver_due(conn: &mut PgConnection, now: i128, limit: i64) -> Result<usize, sqlx::Error> {
    // now.UTC().Format(time.RFC3339): whole seconds.
    let created = rfc3339_nano((now.div_euclid(1_000_000_000) * 1_000_000) as i64);
    let mut out: Vec<(String, String)> = Vec::new();
    let now_text = db_time(now);
    let mut tx = sqlx::Connection::begin(conn).await?;
    let rows = sqlx::query(concat!(
        reminder_select!(),
        " WHERE status='scheduled' AND due_at<=$1::timestamptz ORDER BY due_at,id LIMIT $2"
    ))
    .bind(&now_text)
    .bind(limit)
    .fetch_all(&mut *tx)
    .await?;
    let due: Vec<Reminder> = rows.iter().map(scan).collect::<Result<_, _>>()?;
    let mut delivered = 0;
    for m in due {
        let nid = generate_id();
        let claimed = sqlx::query(
            "UPDATE message_reminders SET status='delivered',delivered_at=$1::timestamptz,updated_at=$2::timestamptz \
             WHERE id=$3 AND status='scheduled' AND due_at<=$4::timestamptz",
        )
        .bind(&now_text)
        .bind(&now_text)
        .bind(&m.id)
        .bind(&now_text)
        .execute(&mut *tx)
        .await?;
        if claimed.rows_affected() == 0 {
            continue;
        }
        let (server, channel, dm) = if m.source_kind == "channel" {
            (m.server_id.clone(), Some(m.channel_id.clone()), None)
        } else {
            (None, None, Some(m.channel_id.clone()))
        };
        // The in-memory models.Notification the worker broadcasts.
        let json = Obj::new()
            .str("id", &nid)
            .str("user_id", &m.user_id)
            .str("kind", "system")
            .raw("actor_id", "null")
            .raw("actor", "null")
            .opt_str("server_id", server.as_deref())
            .opt_str("channel_id", channel.as_deref())
            .str("message_id", &m.message_id)
            .opt_str("dm_channel_id", dm.as_deref())
            .raw("payload", &payload(&m.id))
            .raw("read_at", "null")
            .str("created_at", &created)
            .finish();
        sqlx::query(
            "INSERT INTO notifications(id,user_id,kind,server_id,channel_id,message_id,dm_channel_id,payload,created_at) \
             VALUES($1,$2,'system',$3,$4,$5,$6,$7,$8::timestamptz)",
        )
        .bind(&nid)
        .bind(&m.user_id)
        .bind(server)
        .bind(channel)
        .bind(&m.message_id)
        .bind(dm)
        .bind(payload(&m.id))
        .bind(&now_text)
        .execute(&mut *tx)
        .await?;
        sqlx::query("UPDATE message_reminders SET notification_id=$1 WHERE id=$2")
            .bind(&nid)
            .bind(&m.id)
            .execute(&mut *tx)
            .await?;
        delivered += 1;
        out.push((m.user_id.clone(), json));
    }
    tx.commit().await?;
    // MessageReminderWorker.runOnce: broadcastNotificationCreate after the
    // commit.
    for (user, json) in &out {
        crate::messages::hubcast::to_user(user, "notification_create", json);
    }
    Ok(delivered)
}

/// MessageReminderWorker.Start: a run at once, then every 15 seconds, each
/// bounded to 10 seconds and 50 reminders.
pub fn start_worker(
    pool: PgPool,
    mut cancel: crate::shutdown::Cancel,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(15));
        // time.Ticker drops the ticks a slow run misses.
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        ticker.tick().await;
        loop {
            // runOnce (reminder_service.go:208-222): nothing once the
            // worker's context has ended; DeliverDue under a 10 s bound of
            // it. Its end, the stop's included, fails the call with Go's
            // text: ctx.Err() before the transaction has a connection,
            // pgconn's once it talks to the server ("timeout: context
            // deadline exceeded" for the bound), and the statement it cut
            // is cancelled on the server (pgcancel::under). DeliverDue
            // returns the error as it is (sqlite_reminder.go:113-180).
            if cancel.is_cancelled() {
                return;
            }
            let now = gotime::now_nanos();
            let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
            let run =
                crate::export::pgcancel::under(&pool, &mut cancel, Some(deadline), async |c| {
                    deliver_due(c, now, 50).await
                })
                .await;
            let failed = match run {
                Ok(Ok(_)) => None,
                Ok(Err(e)) => Some(crate::logx::err_text(&e)),
                Err(text) => Some(text),
            };
            // The record's console line quotes its value, as slog's does.
            if let Some(e) = failed {
                crate::logx::Rec::warn("message_reminders", "reminder delivery failed")
                    .err("err", &e)
                    .log();
            }
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return,
                _ = ticker.tick() => {}
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stable_ids_match_go() {
        // uuid.NewSHA1(uuid.NameSpaceOID, []byte("hichat.reminder\x00u1\x00<token>")).
        assert_eq!(
            uuid_sha1(b"hichat.reminder\x00u1\x0011111111-2222-3333-4444-555555555555"),
            include_str!("../../tests/reminder_uuid_go_vector.txt").trim()
        );
        assert_eq!(
            parse_uuid("AAAAAAAA-bbbb-cccc-dddd-eeeeeeeeeeee").as_deref(),
            Some("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee")
        );
        assert!(parse_uuid("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeeg").is_none());
        assert_eq!(db_time(1_797_514_748_999_000_000), "2026-12-17 13:39:08+00");
    }
}
