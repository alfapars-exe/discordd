//! services/dm_delivery.go: the DM outbox the migration-052 triggers fill,
//! its delivery worker and the replay endpoint.
//!
//! The worker claims, hydrates, publishes and acknowledges events exactly
//! as Go does.
use crate::logx::err_text;

use super::{Channel, DmMessage, Dms, DmsResult, internal, reactions_json, repo};
use crate::export::pgcancel::{CANCELED, CallCtx};
use crate::gojson::{self, Value};
use crate::goresp::Obj;
use crate::messages;
use crate::shutdown::Cancel;
use sqlx::{PgConnection, PgPool, Row};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Notify;

/// One dm_delivery_outbox row (dmDeliveryEvent).
struct Event {
    id: String,
    sequence: i64,
    message: Option<String>,
    op: String,
    recipient: Option<String>,
    payload: String,
}

/// StartDMDelivery's startup recovery: every unpublished event becomes
/// claimable again. Go refuses to start when it fails.
pub async fn recover(pool: &PgPool) -> Result<(), String> {
    let run = sqlx::query(
        "UPDATE dm_delivery_outbox SET ready=TRUE,lease_until=NULL WHERE published_at IS NULL",
    )
    .execute(pool);
    match tokio::time::timeout(Duration::from_secs(10), run).await {
        Ok(Ok(_)) => Ok(()),
        _ => Err("DM outbox startup recovery failed".into()),
    }
}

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

/// The delivery loop: drain, then wait for the idle poll, a wake hint,
/// the 30-second preparation sweep or the 5-minute retention sweep.
pub fn start(pool: PgPool, wake: Arc<Notify>, mut cancel: Cancel) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut poll = IdlePoll {
            base: Duration::from_millis(500),
            max: Duration::from_secs(2),
            cur: Duration::from_millis(500),
        };
        let mut preparations = tokio::time::interval(Duration::from_secs(30));
        // time.Ticker keeps one missed tick, not all of them.
        preparations.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut retention = tokio::time::interval(Duration::from_secs(300));
        preparations.tick().await;
        retention.tick().await;
        loop {
            if cancel.is_cancelled() {
                return;
            }
            let worked = tick(&pool, &mut cancel).await;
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

/// dmDeliveryTick: up to 64 events within 10 seconds of the worker's
/// context.
async fn tick(pool: &PgPool, cancel: &mut Cancel) -> bool {
    let mut ctx = CallCtx::new(pool, cancel, Duration::from_secs(10));
    for i in 0..64 {
        if !deliver_next(&mut ctx).await {
            return i > 0;
        }
    }
    true
}

/// recoverDMPreparations: any failure, the stop's included, is logged.
async fn recover_preparations(pool: &PgPool, cancel: &mut Cancel) {
    let done = CallCtx::new(pool, cancel, Duration::from_secs(10))
        .call(async |c| {
            sqlx::query(
                "UPDATE dm_delivery_outbox SET ready=TRUE WHERE NOT ready AND created_at<CURRENT_TIMESTAMP-INTERVAL '30 minutes'",
            )
            .execute(c)
            .await
        })
        .await;
    if done.is_err() {
        crate::logx::Rec::error("service.dm", "DM outbox preparation recovery failed").log();
    }
}

/// cleanDMDelivery, likewise.
async fn clean(pool: &PgPool, cancel: &mut Cancel) {
    let done = CallCtx::new(pool, cancel, Duration::from_secs(10))
        .call(async |c| {
            sqlx::query(
                "DELETE FROM dm_delivery_outbox WHERE published_at IS NOT NULL AND created_at<CURRENT_TIMESTAMP-INTERVAL '7 days'",
            )
            .execute(c)
            .await
        })
        .await;
    if done.is_err() {
        crate::logx::Rec::error("service.dm", "DM outbox retention failed").log();
    }
}

/// deliverNextDM (dm_delivery.go:141-167): claim the oldest publishable
/// event (per-channel order), publish it, then acknowledge it or schedule a
/// retry, each under the tick's context. A claim the stop cut is silent;
/// every other call the stop or the ten seconds cut is logged.
async fn deliver_next(ctx: &mut CallCtx<'_>) -> bool {
    let claimed = ctx
        .call(async |c| -> Result<Option<(Event, String)>, sqlx::Error> {
            let row = sqlx::query(
                "UPDATE dm_delivery_outbox SET lease_until=CURRENT_TIMESTAMP+INTERVAL '30 seconds',attempts=attempts+1 \
                 WHERE event_id=(SELECT e.event_id FROM dm_delivery_outbox e WHERE e.published_at IS NULL AND e.ready \
                 AND e.available_at<=CURRENT_TIMESTAMP AND (e.lease_until IS NULL OR e.lease_until<CURRENT_TIMESTAMP) \
                 AND NOT EXISTS(SELECT 1 FROM dm_delivery_outbox p WHERE p.dm_channel_id=e.dm_channel_id \
                 AND p.dm_sequence<e.dm_sequence AND p.published_at IS NULL) \
                 ORDER BY e.event_id FOR UPDATE SKIP LOCKED LIMIT 1) \
                 RETURNING event_id::text,dm_channel_id,dm_sequence,message_id,op,recipient_id,payload::text",
            )
            .fetch_optional(c)
            .await?;
            let Some(row) = row else { return Ok(None) };
            Ok(Some((
                Event {
                    id: row.try_get(0)?,
                    sequence: row.try_get(2)?,
                    message: row.try_get(3)?,
                    op: row.try_get(4)?,
                    recipient: row.try_get(5)?,
                    payload: row.try_get(6)?,
                },
                row.try_get(1)?,
            )))
        })
        .await;
    let (event, channel) = match claimed {
        Ok(Some(claimed)) => claimed,
        Ok(None) => return false,
        Err(text) => {
            if text != CANCELED {
                crate::logx::Rec::error("service.dm", "DM outbox claim failed").log();
            }
            return false;
        }
    };
    if publish(ctx, &channel, &event).await.is_err() {
        // The payload's error may be a broken connection: the retry takes
        // one the pool has tested, as Go's takes another.
        ctx.release();
        let retry = ctx
            .call(async |c| {
                sqlx::query(
                    "UPDATE dm_delivery_outbox SET lease_until=NULL,available_at=CURRENT_TIMESTAMP+LEAST(attempts::bigint*attempts,300)*INTERVAL '1 second',last_error='publication failed' WHERE event_id=$1::text::bigint",
                )
                .bind(&event.id)
                .execute(c)
                .await
            })
            .await;
        if retry.is_err() {
            crate::logx::Rec::error("service.dm", "DM outbox retry scheduling failed").log();
        }
        return true;
    }
    let ack = ctx
        .call(async |c| {
            sqlx::query(
                "UPDATE dm_delivery_outbox SET published_at=CURRENT_TIMESTAMP,lease_until=NULL,last_error=NULL WHERE event_id=$1::text::bigint",
            )
            .bind(&event.id)
            .execute(c)
            .await
        })
        .await;
    if ack.is_err() {
        crate::logx::Rec::error("service.dm", "DM outbox acknowledgement failed").log();
    }
    true
}

/// publishDMDelivery.
async fn publish(ctx: &mut CallCtx<'_>, channel: &str, e: &Event) -> Result<(), String> {
    let hydrated = ctx
        .call(async |c| -> Result<Result<_, String>, sqlx::Error> {
            let Some(ch) = repo::channel_by_id(c, channel).await? else {
                return Ok(Ok(None));
            };
            if let Some(r) = &e.recipient
                && *r != ch.user1
                && *r != ch.user2
            {
                return Ok(Ok(None));
            }
            let data = payload(c, e, &ch).await;
            Ok(data.map(|d| d.map(|d| (ch, d))))
        })
        .await??;
    let Some((ch, data)) = hydrated else {
        return Ok(());
    };
    // json.RawMessage: compacted, HTML-escaped.
    let data = gojson::compact_html(data.as_bytes());
    let event_id = format!("dm:{}", e.id);
    let frame = crate::hub::Frame {
        dm_sequence: e.sequence,
        event_id: &event_id,
        op: &e.op,
        data: &data,
        ..Default::default()
    };
    // s.deliveryHub is the raw hub.
    if let Some(r) = &e.recipient {
        crate::hub::publish::to_user(r, frame);
        return Ok(());
    }
    crate::hub::publish::to_user(&ch.user1, frame);
    if ch.user1 != ch.user2 {
        crate::hub::publish::to_user(&ch.user2, frame);
    }
    Ok(())
}

/// The trigger's snapshot of a created or edited message.
struct Snapshot {
    content: Option<String>,
    ciphertext: Option<String>,
    sender_device_id: Option<String>,
    e2ee_metadata: Option<String>,
    encryption_version: i64,
    edited_at: Option<String>,
}

/// json.Unmarshal of the snapshot into models.DMMessage, for the fields the
/// payload carries.
fn snapshot(raw: &str) -> Result<Snapshot, String> {
    let Some(Value::Object(members)) = gojson::parse_document(raw.as_bytes()) else {
        return Err("DM snapshot".into());
    };
    let mut s = Snapshot {
        content: None,
        ciphertext: None,
        sender_device_id: None,
        e2ee_metadata: None,
        encryption_version: 0,
        edited_at: None,
    };
    for (k, v) in &members {
        let text = |v: &Value| -> Result<Option<String>, String> {
            match v {
                Value::Null => Ok(None),
                Value::Str(t) => Ok(Some(t.clone())),
                _ => Err(format!("DM snapshot field {k}")),
            }
        };
        let names = [
            "content",
            "ciphertext",
            "sender_device_id",
            "e2ee_metadata",
            "encryption_version",
            "edited_at",
        ];
        match gojson::field_index(&names, k) {
            Some(0) => s.content = text(v)?,
            Some(1) => s.ciphertext = text(v)?,
            Some(2) => s.sender_device_id = text(v)?,
            Some(3) => s.e2ee_metadata = text(v)?,
            Some(4) => match v {
                Value::Null => {}
                Value::Num(n) => {
                    s.encryption_version = gojson::go_int(n).ok_or("DM snapshot version")?;
                }
                _ => return Err("DM snapshot version".into()),
            },
            Some(5) => {
                s.edited_at = match text(v)? {
                    None => None,
                    Some(t) => {
                        Some(messages::service::reformat_time(&t).ok_or("DM snapshot edited_at")?)
                    }
                }
            }
            _ => {}
        }
    }
    Ok(s)
}

/// dmDeliveryPayload: the event data, or None when there is nothing to send.
async fn payload(
    conn: &mut PgConnection,
    e: &Event,
    ch: &Channel,
) -> Result<Option<String>, String> {
    match e.op.as_str() {
        "notification_create" => {
            if let Some(id) = &e.message {
                let Some(msg) = repo::message_by_id(conn, id)
                    .await
                    .map_err(|e| err_text(&e))?
                else {
                    return Ok(None);
                };
                if msg.dm_channel_id != ch.id {
                    return Err("DM notification source mismatch".into());
                }
            }
            messages::delivery::notification_payload(conn, &e.payload).await
        }
        // A Go map: sorted keys.
        "dm_channel_status_change" => Ok(Some(
            Obj::new()
                .str("dm_channel_id", &ch.id)
                .opt_str("initiated_by", ch.initiated_by.as_deref())
                .str("status", &ch.status)
                .finish(),
        )),
        "dm_channel_update" => Ok(Some(ch.to_json())),
        "dm_read" => {
            let user = e.recipient.clone().unwrap_or_default();
            let row = sqlx::query(
                "SELECT last_read_message_id,unread_count FROM dm_reads WHERE user_id=$1 AND dm_channel_id=$2",
            )
            .bind(&user)
            .bind(&ch.id)
            .fetch_optional(&mut *conn)
            .await
            .map_err(|e| err_text(&e))?;
            let Some(row) = row else { return Ok(None) };
            let cursor: Option<String> = row.try_get(0).map_err(|e| err_text(&e))?;
            let count: i64 = row.try_get(1).map_err(|e| err_text(&e))?;
            Ok(Some(
                Obj::new()
                    .str("dm_channel_id", &ch.id)
                    .opt_str("last_read_message_id", cursor.as_deref())
                    .raw("unread_count", &count.to_string())
                    .str("user_id", &user)
                    .finish(),
            ))
        }
        "dm_message_delete" => Ok(Some(
            Obj::new()
                .str("dm_channel_id", &ch.id)
                .str("id", e.message.as_deref().unwrap_or(""))
                .finish(),
        )),
        _ => message_payload(conn, e, ch).await,
    }
}

/// dmMessagePayload.
async fn message_payload(
    conn: &mut PgConnection,
    e: &Event,
    ch: &Channel,
) -> Result<Option<String>, String> {
    let id = e.message.as_deref().unwrap_or("");
    let Some(msg) = repo::message_by_id(conn, id)
        .await
        .map_err(|e| err_text(&e))?
    else {
        return Ok(None);
    };
    if msg.dm_channel_id != ch.id {
        return Err("DM event scope mismatch".into());
    }
    let mut list: [DmMessage; 1] = [msg];
    Dms::enrich(conn, &mut list)
        .await
        .map_err(|e| e.message())?;
    let [mut msg] = list;
    if e.op == "dm_message_create" || e.op == "dm_message_update" {
        let s = snapshot(&e.payload)?;
        msg.content = s.content;
        msg.ciphertext = s.ciphertext;
        msg.sender_device_id = s.sender_device_id;
        msg.e2ee_metadata = s.e2ee_metadata;
        msg.encryption_version = s.encryption_version;
        msg.edited_at = s.edited_at;
    }
    Ok(match e.op.as_str() {
        "dm_reaction_update" => Some(
            Obj::new()
                .str("dm_channel_id", &ch.id)
                .str("dm_message_id", &msg.id)
                .raw(
                    "reactions",
                    &reactions_json(msg.reactions.as_deref().unwrap_or(&[])),
                )
                .finish(),
        ),
        "dm_message_pin" if !msg.is_pinned => None,
        "dm_message_pin" => Some(
            Obj::new()
                .str("dm_channel_id", &ch.id)
                .raw("message", &msg.to_json())
                .finish(),
        ),
        "dm_message_unpin" if msg.is_pinned => None,
        "dm_message_unpin" => Some(
            Obj::new()
                .str("dm_channel_id", &ch.id)
                .str("message_id", &msg.id)
                .finish(),
        ),
        _ => Some(msg.to_json()),
    })
}

impl Dms {
    /// GetDMEvents: the durable events after a cursor, for the caller.
    pub async fn events(&self, user: &str, channel: &str, after: i64) -> DmsResult<String> {
        let mut c = self.conn().await?;
        let ch = Self::membership(&mut c, user, channel).await?;
        let page = |events: &[String], cursor: i64, more: bool, reset: bool| {
            Obj::new()
                .raw("events", &format!("[{}]", events.join(",")))
                .str("cursor", &cursor.to_string())
                .bool("has_more", more)
                .bool("reset", reset)
                .finish()
        };
        let (latest, floor): (i64, i64) = sqlx::query_as(
            "SELECT last_event_sequence,COALESCE((SELECT MIN(dm_sequence) FROM dm_delivery_outbox \
             WHERE dm_channel_id=$1 AND created_at>=CURRENT_TIMESTAMP-INTERVAL '7 days'),last_event_sequence+1) \
             FROM dm_channels WHERE id=$2",
        )
        .bind(channel)
        .bind(channel)
        .fetch_one(&mut *c)
        .await
        .map_err(|e| internal("DM event bounds", e))?;
        if after < 0 || after > latest || after < floor - 1 {
            return Ok(page(&[], latest, false, true));
        }
        let rows = sqlx::query(
            "SELECT event_id::text,dm_sequence,message_id,op,recipient_id,payload::text FROM dm_delivery_outbox e \
             WHERE dm_channel_id=$1 AND dm_sequence>$2 AND ready AND NOT EXISTS(SELECT 1 FROM dm_delivery_outbox p \
             WHERE p.dm_channel_id=e.dm_channel_id AND p.dm_sequence<=e.dm_sequence AND NOT p.ready) \
             ORDER BY dm_sequence LIMIT 101",
        )
        .bind(channel)
        .bind(after)
        .fetch_all(&mut *c)
        .await
        .map_err(|e| internal("load DM events", e))?;
        let mut events = Vec::with_capacity(rows.len());
        for row in &rows {
            let e: Result<Event, sqlx::Error> = (|| {
                Ok(Event {
                    id: row.try_get(0)?,
                    sequence: row.try_get(1)?,
                    message: row.try_get(2)?,
                    op: row.try_get(3)?,
                    recipient: row.try_get(4)?,
                    payload: row.try_get(5)?,
                })
            })();
            events.push(e.map_err(|e| internal("scan DM event", e))?);
        }
        let more = events.len() > 100;
        events.truncate(100);
        let mut cursor = after;
        let mut out = Vec::new();
        for e in &events {
            cursor = e.sequence;
            if e.recipient.as_deref().is_some_and(|r| r != user) {
                continue;
            }
            let data = payload(&mut c, e, &ch)
                .await
                .map_err(|err| internal("hydrate DM event", err))?;
            if let Some(d) = data {
                out.push(
                    Obj::new()
                        .str("event_id", &format!("dm:{}", e.id))
                        .str("dm_channel_id", channel)
                        .str("dm_sequence", &e.sequence.to_string())
                        .str("op", &e.op)
                        .raw("d", &gojson::compact_html(d.as_bytes()))
                        .finish(),
                );
            }
        }
        Ok(page(&out, cursor, more, false))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_reads_the_trigger_payload() {
        let s = snapshot(
            r#"{"content":"hi","ciphertext":null,"sender_device_id":null,"e2ee_metadata":null,"edited_at":"2026-01-02T03:04:05.120000+00:00","encryption_version":0}"#,
        )
        .unwrap();
        assert_eq!(s.content.as_deref(), Some("hi"));
        assert_eq!(s.edited_at.as_deref(), Some("2026-01-02T03:04:05.12Z"));
        assert_eq!(s.encryption_version, 0);
        assert!(snapshot(r#"{"content":5}"#).is_err());
    }

    #[test]
    fn idle_poll_backs_off() {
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
