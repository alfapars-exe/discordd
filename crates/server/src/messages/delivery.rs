//! channel_delivery.go: the replay of the durable channel outbox
//! (Message.Events), its health (Message.DeliveryHealth) and the worker
//! that publishes it.
//!
//! Each event goes to the online members who may read the channel
//! (crate::hub). The queue waker (crate::hub::waker) wakes the worker on
//! NOTIFY; the bounded idle poll stays as the fallback.
use crate::logx::err_text;

use super::service::{can_read, channel_in_server, hydrate_one_payload};
use super::{Messages, MessagesResult, internal};
use crate::export::pgcancel::{CANCELED, CallCtx};
use crate::gojson;
use crate::goresp::{GoError, Obj, Sentinel};
use crate::hub::publish::ViewersError;
use crate::shutdown::Cancel;
use sqlx::{PgConnection, PgPool};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Notify;

/// One outbox row as the claim and the replay read it.
struct Event {
    id: String,
    channel: String,
    sequence: i64,
    message: String,
    op: String,
    recipient: Option<String>,
    payload: String,
}

/// The `d` of an event: Some(json), or None when the event has nothing left
/// to publish (its message or inbox row is gone).
async fn event_payload(conn: &mut PgConnection, e: &Event) -> Result<Option<String>, String> {
    match e.op.as_str() {
        "message_delete" => Ok(Some(gojson::compact_html(e.payload.as_bytes()))),
        "notification_create" => notification_payload(conn, &e.payload).await,
        _ => hydrate_one_payload(conn, &e.message, &e.payload).await,
    }
}

/// hydrateDeliveryNotification: the trigger's snapshot as models.Notification
/// with the current read_at and the actor; None if the row was deleted.
pub(crate) async fn notification_payload(
    conn: &mut PgConnection,
    payload: &str,
) -> Result<Option<String>, String> {
    let spans = gojson::object_spans(payload.as_bytes()).ok_or("notification snapshot")?;
    let doc = gojson::parse_document(payload.as_bytes()).ok_or("notification snapshot")?;
    let gojson::Value::Object(members) = doc else {
        return Err("notification snapshot".into());
    };
    // The last occurrence of a key wins, as in json.Unmarshal.
    let text = |key: &str| -> Result<Option<String>, String> {
        let mut out = None;
        for (k, v) in &members {
            if gojson::field_index(&[key], k).is_some() {
                out = match v {
                    gojson::Value::Null => None,
                    gojson::Value::Str(s) => Some(s.clone()),
                    _ => return Err(format!("notification field {key}")),
                };
            }
        }
        Ok(out)
    };
    let id = text("id")?.unwrap_or_default();
    let raw_payload = spans
        .iter()
        .rev()
        .find(|(k, _)| gojson::field_index(&["payload"], k).is_some())
        .map(|(_, r)| gojson::compact_html(&payload.as_bytes()[r.clone()]));
    let read_at: Option<Option<i64>> = sqlx::query_scalar(concat!(
        "SELECT ",
        crate::epoch_micros!("read_at"),
        " FROM notifications WHERE id=$1"
    ))
    .bind(&id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|e| err_text(&e))?;
    let Some(read_at) = read_at else {
        return Ok(None);
    };
    let mut read = text("read_at")?;
    if let Some(micros) = read_at {
        read = Some(crate::gotime::rfc3339_nano(micros));
    }
    let actor_id = text("actor_id")?;
    let mut actor = "null".to_string();
    if let Some(a) = &actor_id {
        match crate::auth::repo::user_by_id(conn, a).await {
            Ok(Some(u)) => actor = super::PublicUser::from_user(&u).to_json(),
            Ok(None) => {}
            Err(e) => return Err(err_text(&e)),
        }
    }
    let mut o = Obj::new()
        .str("id", &id)
        .str("user_id", &text("user_id")?.unwrap_or_default())
        .str("kind", &text("kind")?.unwrap_or_default())
        .opt_str("actor_id", actor_id.as_deref())
        .raw("actor", &actor)
        .opt_str("server_id", text("server_id")?.as_deref())
        .opt_str("channel_id", text("channel_id")?.as_deref())
        .opt_str("message_id", text("message_id")?.as_deref())
        .opt_str("dm_channel_id", text("dm_channel_id")?.as_deref());
    if let Some(g) = text("group_dm_channel_id")? {
        o = o.str("group_dm_channel_id", &g);
    }
    Ok(Some(
        o.raw("payload", raw_payload.as_deref().unwrap_or("null"))
            .opt_str("read_at", read.as_deref())
            .str("created_at", &text("created_at")?.unwrap_or_default())
            .finish(),
    ))
}

fn event_json(e: &Event, data: &str) -> String {
    Obj::new()
        .str("event_id", &e.id)
        .raw("channel_sequence", &e.sequence.to_string())
        .str("op", &e.op)
        .raw("d", data)
        .finish()
}

fn scan_event(row: &sqlx::postgres::PgRow, channel: Option<&str>) -> Result<Event, sqlx::Error> {
    use sqlx::Row;
    let o = usize::from(channel.is_none());
    Ok(Event {
        id: row.try_get(0)?,
        channel: match channel {
            Some(c) => c.to_string(),
            None => row.try_get(1)?,
        },
        sequence: row.try_get(1 + o)?,
        message: row.try_get(2 + o)?,
        op: row.try_get(3 + o)?,
        recipient: row.try_get(4 + o)?,
        payload: row.try_get(5 + o)?,
    })
}

impl Messages {
    /// ChannelEvents: the replay page after a channel sequence.
    pub async fn events(
        &self,
        server: &str,
        channel: &str,
        user: &str,
        after: i64,
    ) -> MessagesResult<String> {
        let mut conn = self
            .pool
            .acquire()
            .await
            .map_err(|e| internal("acquire", e))?;
        channel_in_server(&mut conn, server, channel).await?;
        let read = |p: Result<i64, String>| -> MessagesResult<()> {
            match p {
                Err(e) => Err(internal("resolve channel permissions", e)),
                Ok(p) if !can_read(p) => Err(GoError::bare(Sentinel::Forbidden)),
                Ok(_) => Ok(()),
            }
        };
        read(crate::permcache::channel(&mut conn, user, channel).await)?;
        let (latest, floor): (i64, i64) = sqlx::query_as(
            "SELECT last_event_sequence,COALESCE((SELECT MIN(channel_sequence) FROM channel_delivery_outbox WHERE channel_id=$1 AND created_at>=CURRENT_TIMESTAMP-INTERVAL '7 days'),last_event_sequence+1) FROM channels WHERE id=$2",
        )
        .bind(channel)
        .bind(channel)
        .fetch_one(&mut *conn)
        .await
        .map_err(|e| internal("channel events cursor", e))?;
        let page = |events: &[String], cursor: i64, more: bool, reset: bool| {
            Obj::new()
                .raw("events", &format!("[{}]", events.join(",")))
                .raw("cursor", &cursor.to_string())
                .bool("has_more", more)
                .bool("reset", reset)
                .finish()
        };
        if after == 0 || after < floor - 1 || after > latest {
            return Ok(page(&[], latest, false, true));
        }
        let rows = sqlx::query(
            "SELECT event_id::text,channel_sequence,message_id,op,recipient_id,payload::text FROM channel_delivery_outbox e WHERE channel_id=$1 AND channel_sequence>$2 AND ready AND NOT EXISTS(SELECT 1 FROM channel_delivery_outbox p WHERE p.channel_id=e.channel_id AND p.channel_sequence<=e.channel_sequence AND NOT p.ready) ORDER BY channel_sequence LIMIT 101",
        )
        .bind(channel)
        .bind(after)
        .fetch_all(&mut *conn)
        .await
        .map_err(|e| internal("channel events", e))?;
        let mut events = rows
            .iter()
            .map(|r| scan_event(r, Some(channel)))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| internal("channel events", e))?;
        let more = events.len() > 100;
        events.truncate(100);
        let mut cursor = after;
        let mut out = Vec::new();
        for e in &events {
            cursor = e.sequence;
            if e.recipient.as_deref().is_some_and(|r| r != user) {
                continue;
            }
            if let Some(data) = event_payload(&mut conn, e)
                .await
                .map_err(|err| internal("channel event payload", err))?
            {
                out.push(event_json(e, &data));
            }
        }
        // Authorization is rechecked after hydration as well.
        read(crate::permcache::channel(&mut conn, user, channel).await)?;
        Ok(page(&out, cursor, more, false))
    }

    /// ChannelDeliveryHealth.
    pub async fn delivery_health(&self) -> MessagesResult<String> {
        let (pending, preparing, retrying, oldest, max): (i64, i64, i64, f64, i32) = sqlx::query_as(
            "SELECT COUNT(*),COUNT(*) FILTER(WHERE NOT ready),COUNT(*) FILTER(WHERE last_error IS NOT NULL),COALESCE(EXTRACT(EPOCH FROM CURRENT_TIMESTAMP-MIN(created_at)),0)::float8,COALESCE(MAX(attempts),0) FROM channel_delivery_outbox WHERE published_at IS NULL",
        )
        .fetch_one(&self.pool)
        .await
        .map_err(|e| internal("channel delivery health", e))?;
        Ok(Obj::new()
            .raw("pending", &pending.to_string())
            .raw("preparing", &preparing.to_string())
            .raw("retrying", &retrying.to_string())
            .raw("oldest_pending_seconds", &go_float(oldest))
            .raw("max_attempts", &max.to_string())
            .finish())
    }

    /// The pool and wake hint the worker runs on.
    pub fn delivery_handle(&self) -> (PgPool, Arc<Notify>) {
        (self.pool.clone(), self.wake.clone())
    }
}

/// encoding/json's float64: shortest form, exponent outside 1e-6..1e21.
pub(crate) fn go_float(f: f64) -> String {
    let abs = f.abs();
    if abs != 0.0 && !(1e-6..1e21).contains(&abs) {
        let s = format!("{f:e}");
        // Go writes e-07 / e+21: a sign and at least two digits.
        let (mantissa, exp) = s.split_once('e').unwrap_or((&s, "0"));
        let (sign, digits) = exp.strip_prefix('-').map_or(("+", exp), |d| ("-", d));
        return format!("{mantissa}e{sign}{digits:0>2}");
    }
    format!("{f}")
}

/// StartChannelDelivery's startup recovery: no upload of a previous process
/// can still own a slot, and every event not held by one becomes ready. The
/// start waits for it, ten seconds at most.
pub async fn recover(pool: &PgPool) {
    let work = async {
        let mut tx = pool.begin().await?;
        sqlx::query("UPDATE channel_attachment_jobs SET status='failed',error='attachment preparation interrupted',updated_at=CURRENT_TIMESTAMP WHERE status='preparing'")
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE channel_delivery_outbox e SET ready=TRUE,lease_until=NULL WHERE published_at IS NULL AND NOT EXISTS(SELECT 1 FROM channel_attachment_jobs a WHERE a.message_id=e.message_id AND a.status='preparing')")
            .execute(&mut *tx)
            .await?;
        tx.commit().await
    };
    let limit = Duration::from_secs(10);
    let result = crate::db::within(limit, sqlx::Error::PoolTimedOut, work).await;
    if result.is_err() {
        eprintln!("ERROR service.message channel preparation recovery failed");
        crate::logx::Rec::error("service.message", "channel preparation recovery failed").forward();
    }
}

/// idlePoll: base while work keeps coming, doubling to max while idle.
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

/// The delivery worker: drains the outbox, sweeps abandoned preparations
/// every 10 seconds and published events older than a week every 5 minutes.
pub fn start(pool: PgPool, wake: Arc<Notify>, mut cancel: Cancel) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut poll = IdlePoll {
            base: Duration::from_millis(500),
            max: Duration::from_secs(2),
            cur: Duration::from_millis(500),
        };
        let mut preparations = tokio::time::interval(Duration::from_secs(10));
        // time.Ticker keeps one missed tick, not all of them.
        preparations.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut retention = tokio::time::interval(Duration::from_secs(300));
        preparations.tick().await;
        retention.tick().await;
        loop {
            if cancel.is_cancelled() {
                return;
            }
            let worked = tick(&pool, &wake, &mut cancel).await;
            let delay = poll.after(worked);
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return,
                _ = tokio::time::sleep(delay) => {}
                _ = wake.notified() => { poll.cur = poll.base; }
                _ = preparations.tick() => recover_preparations(&pool, &mut cancel).await,
                _ = retention.tick() => clean(&pool, &mut cancel).await,
            }
        }
    })
}

/// deliveryTick (channel_delivery.go:208-219): up to 32 events within 10
/// seconds of the worker's context, then a self-wake if there may be more.
async fn tick(pool: &PgPool, wake: &Notify, cancel: &mut Cancel) -> bool {
    let mut ctx = CallCtx::new(pool, cancel, Duration::from_secs(10));
    for i in 0..32 {
        if !deliver_next(pool, &mut ctx).await {
            return i > 0;
        }
    }
    wake.notify_one();
    true
}

/// recoverChannelPreparations: a failure, the context's included, is
/// silent.
async fn recover_preparations(pool: &PgPool, cancel: &mut Cancel) {
    let mut ctx = CallCtx::new(pool, cancel, Duration::from_secs(10));
    let failed = ctx
        .call(async |c| {
            sqlx::query("UPDATE channel_attachment_jobs SET status='failed',error='attachment preparation interrupted',updated_at=CURRENT_TIMESTAMP WHERE status='preparing' AND updated_at<CURRENT_TIMESTAMP-INTERVAL '1 minute'")
                .execute(c)
                .await
        })
        .await;
    if failed.is_err() {
        return;
    }
    let _ = ctx
        .call(async |c| {
            sqlx::query("UPDATE channel_delivery_outbox e SET ready=TRUE WHERE NOT ready AND NOT EXISTS(SELECT 1 FROM channel_attachment_jobs a WHERE a.message_id=e.message_id AND a.status='preparing')")
                .execute(c)
                .await
        })
        .await;
}

/// cleanChannelDelivery: any failure, the stop's included, is a warning.
async fn clean(pool: &PgPool, cancel: &mut Cancel) {
    let mut ctx = CallCtx::new(pool, cancel, Duration::from_secs(10));
    let done = ctx
        .call(async |c| {
            sqlx::query("DELETE FROM channel_delivery_outbox WHERE event_id IN (SELECT event_id FROM channel_delivery_outbox WHERE published_at IS NOT NULL AND created_at<CURRENT_TIMESTAMP-INTERVAL '7 days' LIMIT 500)")
                .execute(c)
                .await
        })
        .await;
    if done.is_err() {
        crate::logx::Rec::warn("service.message", "channel outbox retention failed").log();
    }
}

/// deliverNext (channel_delivery.go:256-288): claim one event in channel
/// order, publish, acknowledge or schedule a retry, each under the tick's
/// context. false when there was nothing to claim. A claim the stop cut is
/// silent; one the ten seconds cut is logged with the driver's text, and so
/// are a retry or an acknowledgement either of them cut.
async fn deliver_next(pool: &PgPool, ctx: &mut CallCtx<'_>) -> bool {
    let claimed = ctx
        .call(async |c| {
            sqlx::query(
                "UPDATE channel_delivery_outbox SET lease_until=CURRENT_TIMESTAMP+INTERVAL '30 seconds',attempts=attempts+1 WHERE event_id=(SELECT e.event_id FROM channel_delivery_outbox e WHERE e.published_at IS NULL AND e.ready AND e.available_at<=CURRENT_TIMESTAMP AND (e.lease_until IS NULL OR e.lease_until<CURRENT_TIMESTAMP) AND NOT EXISTS(SELECT 1 FROM channel_delivery_outbox p WHERE p.channel_id=e.channel_id AND p.channel_sequence<e.channel_sequence AND p.published_at IS NULL AND (p.op<>'notification_create' OR e.op='notification_create')) ORDER BY CASE WHEN e.op='notification_create' THEN 1 ELSE 0 END,e.event_id FOR UPDATE SKIP LOCKED LIMIT 1) RETURNING event_id::text,channel_id,channel_sequence,message_id,op,recipient_id,payload::text",
            )
            .fetch_optional(c)
            .await?
            .map(|row| scan_event(&row, None))
            .transpose()
        })
        .await;
    let e = match claimed {
        Ok(None) => return false,
        Ok(Some(e)) => e,
        Err(text) => {
            if text != CANCELED {
                crate::logx::Rec::error("service.message", "channel outbox claim failed")
                    .err("err", &text)
                    .log();
            }
            return false;
        }
    };
    let id: i64 = e.id.parse().unwrap_or(0);
    if publish(pool, ctx, &e).await.is_err() {
        // The payload's error may be a broken connection: the retry takes
        // one the pool has tested, as Go's takes another.
        ctx.release();
        let retry = ctx
            .call(async |c| {
                sqlx::query("UPDATE channel_delivery_outbox SET lease_until=NULL,available_at=CURRENT_TIMESTAMP+LEAST(attempts::bigint*attempts,300)*INTERVAL '1 second',last_error='publication failed' WHERE event_id=$1")
                    .bind(id)
                    .execute(c)
                    .await
            })
            .await;
        if retry.is_err() {
            crate::logx::Rec::error("service.message", "channel outbox retry scheduling failed")
                .log();
        }
        return true;
    }
    let ack = ctx
        .call(async |c| {
            sqlx::query("UPDATE channel_delivery_outbox SET published_at=CURRENT_TIMESTAMP,lease_until=NULL,last_error=NULL WHERE event_id=$1")
                .bind(id)
                .execute(c)
                .await
        })
        .await;
    if ack.is_err() {
        crate::logx::Rec::error("service.message", "channel outbox acknowledgement failed").log();
    }
    true
}

/// messageService.allowedViewers' error record: "allowedViewers channel
/// fetch failed" or "bulk permission resolve failed", with the channel and
/// the error text.
fn viewers_failed(channel: &str, why: &ViewersError) {
    crate::logx::Rec::error("service.message", why.message())
        .str("channel_id", channel)
        .err("err", why.text())
        .log();
}

/// publishDelivery: a vanished channel or payload is published as done; the
/// viewers are the online members who may read the channel, narrowed to the
/// recipient for a per-user event.
async fn publish(pool: &PgPool, ctx: &mut CallCtx<'_>, e: &Event) -> Result<(), String> {
    let data = ctx
        .call(async |c| -> Result<_, sqlx::Error> {
            if crate::servers::repo::channel_by_id(c, &e.channel)
                .await?
                .is_none()
            {
                return Ok(Ok(None));
            }
            Ok(event_payload(c, e).await)
        })
        .await??;
    let Some(data) = data else {
        return Ok(());
    };
    // allowedViewers, under services.BroadcastContext and not the tick's
    // context: a stop does not cut it. A failure is
    // the record Go's allowedViewers writes before the retry is scheduled.
    // It reads on connections of its own, so the tick's goes back first.
    ctx.release();
    let viewers = match tokio::time::timeout(
        Duration::from_secs(5),
        crate::hub::publish::channel_readers(pool, &e.channel),
    )
    .await
    {
        Ok(Ok(viewers)) => viewers,
        Ok(Err(why)) => {
            viewers_failed(&e.channel, &why);
            return Err("cannot resolve viewers".to_string());
        }
        Err(_) => {
            // The BroadcastContext deadline: in Go it surfaces as the error
            // of whichever read was in flight.
            viewers_failed(
                &e.channel,
                &ViewersError::Resolve("context deadline exceeded".to_string()),
            );
            return Err("cannot resolve viewers".to_string());
        }
    };
    let viewers = match &e.recipient {
        Some(r) if viewers.contains(r) => vec![r.clone()],
        Some(_) => return Ok(()),
        None => viewers,
    };
    crate::hub::publish::to_users(
        &viewers,
        crate::hub::Frame {
            event_id: &e.id,
            channel_sequence: e.sequence,
            op: &e.op,
            data: &data,
            ..Default::default()
        },
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The start waits for the recovery, so it has a limit.
    #[tokio::test]
    async fn the_startup_recovery_ends() {
        let ((), took) =
            crate::db::tests::unanswered(async |pool: PgPool| recover(&pool).await).await;
        assert!(took < Duration::from_secs(12), "{took:?}");
    }

    #[test]
    fn floats_print_like_encoding_json() {
        assert_eq!(go_float(0.0), "0");
        assert_eq!(go_float(12.345678), "12.345678");
        assert_eq!(go_float(1e-7), "1e-07");
        assert_eq!(go_float(1e21), "1e+21");
    }

    #[test]
    fn idle_poll_doubles_to_max() {
        let mut p = IdlePoll {
            base: Duration::from_millis(500),
            max: Duration::from_secs(2),
            cur: Duration::from_millis(500),
        };
        assert_eq!(p.after(false), Duration::from_secs(1));
        assert_eq!(p.after(false), Duration::from_secs(2));
        assert_eq!(p.after(false), Duration::from_secs(2));
        assert_eq!(p.after(true), Duration::from_millis(500));
    }
}
