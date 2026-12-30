//! The e-mail delivery queue worker (services/email_delivery.go DeliverBatch
//! and Start, repository/sqlite_email_delivery.go and
//! email_delivery_attempt.go on PostgreSQL): claim up to 25 due jobs under a
//! five-minute lease, recheck the recipient, add the address-bound
//! unsubscribe footer, store the immutable payload once, send it with the
//! job's idempotency key and record the outcome. Runs at start and then
//! every minute, each batch bounded to 45 seconds.
//!
//! Times are bound in Go's text forms (`2006-01-02 15:04:05` and, for
//! campaign expiries, nine fraction digits) so PostgreSQL rounds them the
//! same way.

use super::resend::SendError;
use super::{Payload, Sender};
use crate::export::pgcancel::CallCtx;
use crate::gotime::{fixed_nanos, now_nanos};
use sqlx::{PgConnection, PgPool, Row};
use std::sync::Arc;
use std::time::Duration;

const MAX_ATTEMPTS: i64 = 5;
const LEASE_NANOS: i128 = 5 * 60 * 1_000_000_000;
const SEND_TIMEOUT: Duration = Duration::from_secs(10);
const BATCH_TIMEOUT: Duration = Duration::from_secs(45);
const MINUTE: i128 = 60 * 1_000_000_000;
/// serverEventNoticeWindow.
const NOTICE_WINDOW_MICROS: i64 = 15 * 60 * 1_000_000;
/// 24h minus the send timeout, in milliseconds.
const REVIEW_AFTER_MS: i64 = (24 * 3600 - 10) * 1000;

/// emailTime: whole seconds, UTC, no zone.
pub fn email_time(nanos: i128) -> String {
    fixed_nanos(nanos)[..19].replacen('T', " ", 1)
}

/// emailCampaignTimeDB for a time.Time: nine fraction digits, no zone.
pub fn campaign_time(nanos: i128) -> String {
    let f = fixed_nanos(nanos);
    f[..f.len() - 1].replacen('T', " ", 1)
}

fn now_ms() -> i64 {
    (now_nanos() / 1_000_000) as i64
}

/// models.EmailDeliveryJob as the worker carries it.
#[derive(Debug, Clone, Default)]
struct Job {
    id: String,
    user_id: String,
    category: String,
    subject: String,
    body_html: String,
    attempts: i64,
    address: String,
    server_event_id: String,
    /// Microseconds; Some exactly when server_event_starts_at is set.
    server_event_starts_at: Option<i64>,
    expires_at: Option<i64>,
    dm_message_id: String,
    friendship_id: String,
    friendship_event: String,
    claim_token: String,
    dm_unread_count: i64,
}

struct Attempt {
    key: String,
    payload: Payload,
    first_attempt_ms: i64,
    outcome: String,
}

/// A repository call's failure. Its text goes nowhere: DeliverBatch's
/// records carry fixed texts.
type DbResult<T> = Result<T, sqlx::Error>;

fn fail(text: &str) -> sqlx::Error {
    sqlx::Error::Protocol(text.into())
}

/// emailDeliveryJobExpired against a wall time.
fn expired(j: &Job, now_nanos: i128) -> bool {
    match j.expires_at {
        None => false,
        Some(e) => (e as i128) * 1000 <= now_nanos,
    }
}

fn claim_token() -> String {
    use base64::Engine;
    let mut v = [0u8; 32];
    getrandom::fill(&mut v).expect("operating system randomness");
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(v)
}

pub struct Delivery {
    pool: PgPool,
    sender: Option<Arc<Sender>>,
}

impl Delivery {
    pub fn new(pool: PgPool, sender: Option<Arc<Sender>>) -> Delivery {
        Delivery { pool, sender }
    }

    /// ClaimDue.
    async fn claim_due(conn: &mut PgConnection, now: i128, limit: i64) -> DbResult<Vec<Job>> {
        let mut tx = sqlx::Connection::begin(conn).await?;
        sqlx::query(
            "UPDATE email_delivery_jobs SET status='cancelled',claim_token=NULL,lease_expires_at=NULL,\
             last_error='campaign expired' WHERE status IN ('pending','delivering') AND expires_at IS NOT NULL AND expires_at<=$1::timestamptz",
        )
        .bind(campaign_time(now))
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE email_delivery_jobs SET status=CASE WHEN attempts>=$1 THEN 'cancelled' ELSE 'pending' END,claim_token=NULL,lease_expires_at=NULL,last_error=CASE WHEN attempts>=$2 THEN 'delivery lease expired; retry limit reached' ELSE 'delivery lease expired' END WHERE status='delivering' AND (lease_expires_at IS NULL OR lease_expires_at<=$3::timestamptz)",
        )
        .bind(MAX_ATTEMPTS)
        .bind(MAX_ATTEMPTS)
        .bind(email_time(now))
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE email_delivery_attempts SET outcome='review' WHERE outcome='prepared' AND job_id IN (SELECT id FROM email_delivery_jobs WHERE status='cancelled')",
        )
        .execute(&mut *tx)
        .await?;
        let rows = sqlx::query(concat!(
            "SELECT j.id,j.user_id,j.category,j.subject,j.body_html,j.attempts,u.email,j.server_event_id,",
            crate::epoch_micros!("j.server_event_starts_at"),
            ",",
            crate::epoch_micros!("j.expires_at"),
            ",j.dm_message_id,j.friendship_id,j.friendship_event FROM email_delivery_jobs j JOIN users u ON u.id=j.user_id \
             WHERE j.status='pending' AND j.attempts<$1 AND j.next_attempt_at<=$2::timestamptz AND u.email_verified_at IS NOT NULL \
             AND (j.expires_at IS NULL OR j.expires_at>$3::timestamptz) ORDER BY j.next_attempt_at,j.id LIMIT $4"
        ))
        .bind(MAX_ATTEMPTS)
        .bind(email_time(now))
        .bind(campaign_time(now))
        .bind(limit)
        .fetch_all(&mut *tx)
        .await?;
        let mut jobs = Vec::new();
        for r in &rows {
            let address: Option<String> = r.try_get(6)?;
            // database/sql cannot scan a NULL address into the string field.
            let address =
                address.ok_or_else(|| fail("converting NULL to string is unsupported"))?;
            jobs.push(Job {
                id: r.try_get(0)?,
                user_id: r.try_get(1)?,
                category: r.try_get(2)?,
                subject: r.try_get(3)?,
                body_html: r.try_get(4)?,
                attempts: r.try_get::<i32, _>(5)? as i64,
                address,
                server_event_id: r.try_get::<Option<String>, _>(7)?.unwrap_or_default(),
                server_event_starts_at: r.try_get(8)?,
                expires_at: r.try_get(9)?,
                dm_message_id: r.try_get::<Option<String>, _>(10)?.unwrap_or_default(),
                friendship_id: r.try_get::<Option<String>, _>(11)?.unwrap_or_default(),
                friendship_event: r.try_get::<Option<String>, _>(12)?.unwrap_or_default(),
                ..Job::default()
            });
        }
        let mut claimed = Vec::new();
        for mut j in jobs {
            let token = claim_token();
            let n = sqlx::query(
                "UPDATE email_delivery_jobs SET status='delivering',attempts=attempts+1,claim_token=$1,lease_expires_at=$2::timestamptz WHERE id=$3 AND status='pending' AND attempts<$4",
            )
            .bind(&token)
            .bind(email_time(now + LEASE_NANOS))
            .bind(&j.id)
            .bind(MAX_ATTEMPTS)
            .execute(&mut *tx)
            .await?
            .rows_affected();
            if n > 0 {
                j.attempts += 1;
                j.claim_token = token;
                claimed.push(j);
            }
        }
        tx.commit().await?;
        Ok(claimed)
    }

    /// The recipient row CanDeliver and EnqueueIfEligible read.
    async fn recipient(
        conn: &mut PgConnection,
        user_id: &str,
    ) -> DbResult<Option<(Option<String>, Option<i64>, Option<String>)>> {
        let row = sqlx::query(
            "SELECT u.email,u.email_verified_at,p.data FROM users u LEFT JOIN user_preferences p ON p.user_id=u.id WHERE u.id=$1 AND u.deleted_at IS NULL AND u.is_bot=0 AND NOT EXISTS(SELECT 1 FROM account_lifecycle l WHERE l.user_id=u.id AND l.disabled_at IS NOT NULL)",
        )
        .bind(user_id)
        .fetch_optional(&mut *conn)
        .await?;
        match row {
            None => Ok(None),
            Some(r) => Ok(Some((r.try_get(0)?, r.try_get(1)?, r.try_get(2)?))),
        }
    }

    /// CanDeliver.
    async fn can_deliver(conn: &mut PgConnection, j: &mut Job, now: i128) -> DbResult<bool> {
        if !super::valid_category(&j.category) {
            return Ok(false);
        }
        if expired(j, now) {
            return Ok(false);
        }
        if !j.claim_token.is_empty() {
            let owns: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM email_delivery_jobs WHERE id=$1 AND status='delivering' AND claim_token=$2 AND lease_expires_at>$3::timestamptz",
            )
            .bind(&j.id)
            .bind(&j.claim_token)
            .bind(email_time(now + 10 * 1_000_000_000))
            .fetch_one(&mut *conn)
            .await?;
            if owns != 1 {
                return Ok(false);
            }
        }
        let Some((address, verified, raw)) = Self::recipient(conn, &j.user_id).await? else {
            return Ok(false);
        };
        match address {
            Some(a) if !a.is_empty() && verified.is_some() && a == j.address => {}
            _ => return Ok(false),
        }
        if !super::category_allowed(raw.as_deref(), &j.category) {
            return Ok(false);
        }
        if !j.dm_message_id.is_empty() {
            if j.category != "communication" {
                return Ok(false);
            }
            j.dm_unread_count = 0;
            let count: i64 = sqlx::query_scalar(
                "SELECT COALESCE(MAX(dr.unread_count),0)::bigint FROM dm_messages m \
                 JOIN dm_channels dc ON dc.id=m.dm_channel_id AND dc.status='accepted' \
                 JOIN dm_reads dr ON dr.dm_channel_id=dc.id AND dr.user_id=$1 AND dr.unread_count>0 \
                 WHERE m.id=$2 AND m.user_id<>$3 AND ((dc.user1_id=$4 AND dc.user2_id=m.user_id) OR (dc.user2_id=$5 AND dc.user1_id=m.user_id)) \
                 AND (dr.last_read_message_id IS NULL OR EXISTS(SELECT 1 FROM dm_messages cursor WHERE cursor.id=dr.last_read_message_id AND cursor.dm_channel_id=dc.id AND (m.created_at>cursor.created_at OR (m.created_at=cursor.created_at AND m.id>cursor.id)))) \
                 AND NOT EXISTS(SELECT 1 FROM friendships f WHERE f.status='blocked' AND ((f.user_id=$6 AND f.friend_id=m.user_id) OR (f.user_id=m.user_id AND f.friend_id=$7))) \
                 AND NOT EXISTS( \
                  SELECT 1 FROM email_delivery_jobs newer_job JOIN dm_messages newer ON newer.id=newer_job.dm_message_id \
                  WHERE newer_job.user_id=$8 AND newer_job.category='communication' \
                  AND newer_job.status IN ('pending','delivering','delivered') \
                  AND (newer_job.expires_at IS NULL OR newer_job.expires_at>$9::timestamptz) \
                  AND newer.dm_channel_id=m.dm_channel_id AND newer.user_id=m.user_id \
                  AND (newer.created_at>m.created_at OR (newer.created_at=m.created_at AND newer.id>m.id)))",
            )
            .bind(&j.user_id)
            .bind(&j.dm_message_id)
            .bind(&j.user_id)
            .bind(&j.user_id)
            .bind(&j.user_id)
            .bind(&j.user_id)
            .bind(&j.user_id)
            .bind(&j.user_id)
            .bind(email_time(now))
            .fetch_one(&mut *conn)
            .await?;
            if count <= 0 {
                return Ok(false);
            }
            j.dm_unread_count = count;
            return Ok(true);
        }
        if !j.friendship_id.is_empty() {
            if j.category != "social" {
                return Ok(false);
            }
            let current: bool = sqlx::query_scalar(
                "SELECT EXISTS( \
                 SELECT 1 FROM friendships f \
                 WHERE f.id=$1 AND ( \
                  ($2='request' AND f.status='pending' AND f.friend_id=$3) OR \
                  ($4='accepted' AND f.status='accepted' AND f.user_id=$5) \
                 ) AND NOT EXISTS( \
                  SELECT 1 FROM friendships blocked WHERE blocked.status='blocked' AND \
                  ((blocked.user_id=f.user_id AND blocked.friend_id=f.friend_id) OR (blocked.user_id=f.friend_id AND blocked.friend_id=f.user_id)) \
                 ))",
            )
            .bind(&j.friendship_id)
            .bind(&j.friendship_event)
            .bind(&j.user_id)
            .bind(&j.friendship_event)
            .bind(&j.user_id)
            .fetch_one(&mut *conn)
            .await?;
            return Ok(current);
        }
        if j.server_event_id.is_empty() {
            return Ok(true);
        }
        if j.category != "social" {
            return Ok(false);
        }
        let Some(start) = j.server_event_starts_at else {
            return Ok(false);
        };
        let current: Option<i64> = sqlx::query_scalar(concat!(
            "SELECT ",
            crate::epoch_micros!("e.starts_at"),
            " FROM server_events e \
             JOIN server_members sm ON sm.server_id=e.server_id AND sm.user_id=$1 \
             JOIN server_event_rsvps rsvp ON rsvp.event_id=e.id AND rsvp.user_id=sm.user_id \
             WHERE e.id=$2 AND e.status='scheduled'"
        ))
        .bind(&j.user_id)
        .bind(&j.server_event_id)
        .fetch_optional(&mut *conn)
        .await?;
        let Some(current) = current else {
            return Ok(false);
        };
        if current != start {
            return Ok(false);
        }
        let now_micros = (now / 1000) as i64;
        let after = (current as i128) * 1000 > now;
        if !after || current > now_micros + NOTICE_WINDOW_MICROS {
            return Ok(false);
        }
        Ok(true)
    }

    /// Retry: back to pending (or cancelled at `max` attempts).
    async fn retry(
        conn: &mut PgConnection,
        j: &Job,
        message: &str,
        next: i128,
        max: i64,
    ) -> DbResult<()> {
        let message: String = if message.len() > 1000 {
            message[..1000].to_string()
        } else {
            message.to_string()
        };
        let max = if !(1..=MAX_ATTEMPTS).contains(&max) {
            MAX_ATTEMPTS
        } else {
            max
        };
        let n = sqlx::query(
            "UPDATE email_delivery_jobs SET status=CASE WHEN attempts>=$1 THEN 'cancelled' ELSE 'pending' END,next_attempt_at=$2::timestamptz,last_error=$3,claim_token=NULL,lease_expires_at=NULL WHERE id=$4 AND status='delivering' AND claim_token=$5 AND lease_expires_at>$6::timestamptz",
        )
        .bind(max)
        .bind(email_time(next))
        .bind(message)
        .bind(&j.id)
        .bind(&j.claim_token)
        .bind(email_time(now_nanos()))
        .execute(&mut *conn)
        .await?
        .rows_affected();
        if n == 0 {
            return Err(fail("stale email delivery claim"));
        }
        Ok(())
    }

    /// ReadAttempt.
    async fn read_attempt(conn: &mut PgConnection, id: &str) -> DbResult<Option<Attempt>> {
        let row = sqlx::query(
            "SELECT provider_key,payload,first_attempt_ms,provider_id,outcome FROM email_delivery_attempts WHERE job_id=$1",
        )
        .bind(id)
        .fetch_optional(&mut *conn)
        .await?;
        let Some(r) = row else {
            return Ok(None);
        };
        let raw: String = r.try_get(1)?;
        let mut payload = Payload::default();
        if !raw.is_empty() {
            use crate::gojson::{Kind, decode_single};
            let (f, ok) = decode_single(
                raw.as_bytes(),
                &[
                    ("from", Kind::Str),
                    ("to", Kind::Str),
                    ("subject", Kind::Str),
                    ("html", Kind::Str),
                ],
                false,
            );
            if !ok {
                return Err(fail("invalid stored email payload"));
            }
            payload = Payload {
                from: f[0].string(),
                to: f[1].string(),
                subject: f[2].string(),
                html: f[3].string(),
            };
        }
        Ok(Some(Attempt {
            key: r.try_get(0)?,
            payload,
            first_attempt_ms: r.try_get(2)?,
            outcome: r.try_get(4)?,
        }))
    }

    /// PrepareAttempt: the immutable payload, once per job.
    async fn prepare_attempt(
        conn: &mut PgConnection,
        j: &Job,
        p: &Payload,
    ) -> DbResult<Option<Attempt>> {
        let now = now_nanos();
        let n = sqlx::query(
            "INSERT INTO email_delivery_attempts(job_id,provider_key,payload,first_attempt_ms,outcome) SELECT id,$1,$2,$3,'prepared' FROM email_delivery_jobs WHERE id=$4 AND status='delivering' AND claim_token=$5 AND lease_expires_at>$6::timestamptz ON CONFLICT(job_id) DO NOTHING",
        )
        .bind(format!("hichat-email/{}", j.id))
        .bind(p.to_json())
        .bind((now / 1_000_000) as i64)
        .bind(&j.id)
        .bind(&j.claim_token)
        .bind(email_time(now))
        .execute(&mut *conn)
        .await?
        .rows_affected();
        if n == 0 {
            return Err(fail("stale email delivery claim"));
        }
        Self::read_attempt(conn, &j.id).await
    }

    /// FinishAttempt.
    async fn finish_attempt(
        conn: &mut PgConnection,
        j: &Job,
        provider_id: &str,
        outcome: &str,
    ) -> DbResult<()> {
        let now = now_nanos();
        let (status, reason) = match outcome {
            "delivered" => ("delivered", ""),
            "failed" => ("cancelled", "provider rejected immutable payload"),
            _ => ("cancelled", "delivery requires review"),
        };
        let mut tx = sqlx::Connection::begin(conn).await?;
        let n = sqlx::query(
            "UPDATE email_delivery_jobs SET status=$1,last_error=$2,delivered_at=CASE WHEN $3='delivered' THEN $4::timestamptz ELSE delivered_at END,claim_token=NULL,lease_expires_at=NULL WHERE id=$5 AND status='delivering' AND claim_token=$6 AND lease_expires_at>$7::timestamptz",
        )
        .bind(status)
        .bind(reason)
        .bind(status)
        .bind(email_time(now))
        .bind(&j.id)
        .bind(&j.claim_token)
        .bind(email_time(now))
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if n != 1 {
            return Err(fail("stale email delivery claim"));
        }
        let n = sqlx::query(
            "UPDATE email_delivery_attempts SET provider_id=$1,outcome=$2 WHERE job_id=$3",
        )
        .bind(provider_id)
        .bind(outcome)
        .bind(&j.id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if n != 1 {
            return Err(fail("missing prepared delivery"));
        }
        tx.commit().await
    }

    /// issueEmailUnsubscribeLink.
    async fn unsubscribe_link(
        conn: &mut PgConnection,
        sender: &Sender,
        j: &Job,
        now: i128,
    ) -> Option<String> {
        let base = super::unsubscribe_base_url(sender.app_url())?;
        let token = super::unsubscribe::issue_for_address(
            conn,
            &j.user_id,
            &j.category,
            &j.address,
            (now / 1_000_000_000) as i64,
        )
        .await
        .ok()?;
        if token.is_empty() || token.len() > 512 {
            return None;
        }
        Some(format!("{base}?token={}", super::query_escape(&token)))
    }

    /// CanDeliver under the batch's context. What needs no statement
    /// (sqlite_email_delivery.go:159-167) is decided whether or not the context
    /// has ended.
    async fn eligible(ctx: &mut CallCtx<'_>, j: &mut Job, now: i128) -> Result<bool, String> {
        if !super::valid_category(&j.category) || expired(j, now) {
            return Ok(false);
        }
        ctx.call(async |c| Self::can_deliver(c, j, now).await).await
    }

    /// DeliverBatch: how many were delivered, and the batch's joined error.
    pub async fn deliver_batch(&self, now: i128, ctx: &mut CallCtx<'_>) -> (usize, Vec<String>) {
        let mut errs = Vec::new();
        let Some(sender) = self.sender.clone() else {
            return (0, errs);
        };
        let jobs = match ctx.call(async |c| Self::claim_due(c, now, 25).await).await {
            Ok(j) => j,
            Err(_) => return (0, vec!["email delivery claim failed".into()]),
        };
        let mut done = 0;
        for mut j in jobs {
            if expired(&j, now_nanos()) {
                if ctx
                    .call(async |c| Self::retry(c, &j, "email campaign expired", now, 1).await)
                    .await
                    .is_err()
                {
                    errs.push("email delivery cancellation persistence failed".into());
                }
                continue;
            }
            match Self::eligible(ctx, &mut j, now).await {
                Err(_) => {
                    if ctx
                        .call(async |c| {
                            Self::retry(c, &j, "recipient eligibility unavailable", now + MINUTE, 5)
                                .await
                        })
                        .await
                        .is_err()
                    {
                        errs.push("email delivery retry persistence failed".into());
                    }
                    continue;
                }
                Ok(false) => {
                    if ctx
                        .call(async |c| {
                            Self::retry(c, &j, "recipient is no longer eligible", now, 1).await
                        })
                        .await
                        .is_err()
                    {
                        errs.push("email delivery cancellation persistence failed".into());
                    }
                    continue;
                }
                Ok(true) => {}
            }
            let mut attempt = match ctx.call(async |c| Self::read_attempt(c, &j.id).await).await {
                Ok(a) => a,
                Err(_) => {
                    errs.push("email attempt lookup failed".into());
                    return (done, errs);
                }
            };
            if let Some(a) = &attempt {
                j.address = a.payload.to.clone();
                if a.outcome != "prepared" || now_ms() - a.first_attempt_ms >= REVIEW_AFTER_MS {
                    if ctx
                        .call(async |c| Self::finish_attempt(c, &j, "", "review").await)
                        .await
                        .is_err()
                    {
                        errs.push("email review persistence failed".into());
                    }
                    continue;
                }
            }
            let mut body = j.body_html.clone();
            if attempt.is_none() {
                match ctx
                    .call(async |c| -> DbResult<_> {
                        Ok(Self::unsubscribe_link(c, &sender, &j, now).await)
                    })
                    .await
                {
                    Ok(Some(link)) => body.push_str(&footer(&link)),
                    _ => {
                        // Its cause may be a broken connection.
                        ctx.release();
                        if ctx
                            .call(async |c| {
                                Self::retry(
                                    c,
                                    &j,
                                    "email unsubscribe link unavailable",
                                    now + MINUTE,
                                    5,
                                )
                                .await
                            })
                            .await
                            .is_err()
                        {
                            errs.push("email delivery retry persistence failed".into());
                        }
                        continue;
                    }
                }
            }
            if expired(&j, now_nanos()) {
                if ctx
                    .call(async |c| Self::retry(c, &j, "email campaign expired", now, 1).await)
                    .await
                    .is_err()
                {
                    errs.push("email delivery cancellation persistence failed".into());
                }
                continue;
            }
            let eligibility = Self::eligible(ctx, &mut j, now_nanos()).await;
            if !matches!(eligibility, Ok(true)) {
                let (reason, retry_at, attempts) = if eligibility.is_err() {
                    ("recipient eligibility unavailable", now + MINUTE, 5)
                } else {
                    ("recipient is no longer eligible", now, 1)
                };
                if ctx
                    .call(async |c| Self::retry(c, &j, reason, retry_at, attempts).await)
                    .await
                    .is_err()
                {
                    errs.push("email delivery eligibility persistence failed".into());
                }
                continue;
            }
            if attempt.is_none() && !j.dm_message_id.is_empty() && j.dm_unread_count > 0 {
                let footer = body
                    .strip_prefix(j.body_html.as_str())
                    .unwrap_or(&body)
                    .to_string();
                j.subject = "Your unread HiChat conversation summary".into();
                body = format!(
                    "<p>You have {} unread messages in a HiChat conversation. Open HiChat to read them.</p>{footer}",
                    j.dm_unread_count
                );
            }
            if attempt.is_none() {
                let p = Payload {
                    from: sender.category_from(),
                    to: j.address.clone(),
                    subject: j.subject.clone(),
                    html: body.clone(),
                };
                match ctx
                    .call(async |c| Self::prepare_attempt(c, &j, &p).await)
                    .await
                {
                    Ok(Some(a)) => attempt = Some(a),
                    _ => {
                        errs.push("email preparation failed".into());
                        return (done, errs);
                    }
                }
            }
            let Some(attempt) = attempt else { continue };
            let eligibility = Self::eligible(ctx, &mut j, now_nanos()).await;
            if !matches!(eligibility, Ok(true)) || expired(&j, now_nanos()) {
                let (reason, max) = if eligibility.is_err() {
                    ("recipient eligibility unavailable", 5)
                } else {
                    ("recipient is no longer eligible", 1)
                };
                if ctx
                    .call(async |c| Self::retry(c, &j, reason, now_nanos() + MINUTE, max).await)
                    .await
                    .is_err()
                {
                    errs.push("email cancellation persistence failed".into());
                }
                continue;
            }
            if now_ms() - attempt.first_attempt_ms >= REVIEW_AFTER_MS {
                if ctx
                    .call(async |c| Self::finish_attempt(c, &j, "", "review").await)
                    .await
                    .is_err()
                {
                    errs.push("email review persistence failed".into());
                }
                continue;
            }
            match ctx
                .alive(sender.send_prepared(&attempt.key, &attempt.payload, SEND_TIMEOUT))
                .await
            {
                failed @ (None | Some(Err(_))) => {
                    let immutable = matches!(failed, Some(Err(SendError::Immutable)));
                    if immutable || j.attempts >= 5 {
                        let outcome = if immutable { "failed" } else { "review" };
                        if ctx
                            .call(async |c| Self::finish_attempt(c, &j, "", outcome).await)
                            .await
                            .is_err()
                        {
                            errs.push("email outcome persistence failed".into());
                        }
                        continue;
                    }
                    let backoff = (1i128 << j.attempts.min(6)) * MINUTE;
                    if ctx
                        .call(async |c| {
                            Self::retry(c, &j, "email delivery failed", now + backoff, 5).await
                        })
                        .await
                        .is_err()
                    {
                        errs.push("email delivery retry persistence failed".into());
                    }
                }
                Some(Ok(provider_id)) => {
                    if ctx
                        .call(async |c| {
                            Self::finish_attempt(c, &j, &provider_id, "delivered").await
                        })
                        .await
                        .is_err()
                    {
                        errs.push("email delivery acknowledgment failed".into());
                        return (done, errs);
                    }
                    done += 1;
                }
            }
        }
        (done, errs)
    }
}

/// emailUnsubscribeFooter.
fn footer(link: &str) -> String {
    format!(
        "\n<hr><p style=\"color:#6b7280;font-size:12px\">You are receiving this email because of your HiChat email preferences. <a href=\"{}\">Unsubscribe from this category</a>.</p>",
        super::html_escape(link)
    )
}

/// EmailDeliveryService.Start (email_delivery.go:291-312): a batch now,
/// then one a minute, until the stop cancels the worker's context. A batch
/// the cancel cuts off fails step by step and is logged as "email delivery
/// batch incomplete" with what it had delivered, as Go's is. The stop only
/// cancels (`shutdown::Worker::cancel_only`).
pub fn start(
    delivery: Arc<Delivery>,
    mut cancel: crate::shutdown::Cancel,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(60));
        ticker.tick().await;
        loop {
            let started = now_nanos();
            let (done, errs) = {
                let mut ctx = CallCtx::new(&delivery.pool, &mut cancel, BATCH_TIMEOUT);
                delivery.deliver_batch(started, &mut ctx).await
            };
            if !errs.is_empty() {
                crate::logx::Rec::error(
                    "service.email_delivery",
                    "email delivery batch incomplete",
                )
                .raw("delivered", done)
                .err("err", &errs.join("\n"))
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
    fn time_forms_like_go() {
        let t: i128 = 1_700_000_000_123_456_789;
        assert_eq!(email_time(t), "2023-11-14 22:13:20");
        assert_eq!(campaign_time(t), "2023-11-14 22:13:20.123456789");
    }
}
