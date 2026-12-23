//! services/voice_usage_delivery.go: the worker that moves committed
//! voice-usage credits into livekit_monthly_usage. A pure database job; the
//! credits themselves are written by the voice paths, which are not ported.

use sqlx::{Connection, PgPool, Row};
use std::time::Duration;

/// voiceUsageDeliveryInterval / voiceUsageDeliveryBatch / its per-tick timeout.
const INTERVAL: Duration = Duration::from_secs(1);
const BATCH: usize = 32;
const TICK_TIMEOUT: Duration = Duration::from_secs(10);

/// StartVoiceUsageDelivery: a ticker every second; each tick applies up to
/// 32 credits, stopping at the first error or when none is left.
pub fn start(pool: PgPool) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval_at(tokio::time::Instant::now() + INTERVAL, INTERVAL);
        // time.Ticker keeps one missed tick, not all of them.
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            ticker.tick().await;
            let _ = tokio::time::timeout(TICK_TIMEOUT, async {
                for _ in 0..BATCH {
                    match apply_one(&pool).await {
                        Ok(true) => continue,
                        Ok(false) => break,
                        Err(e) => {
                            eprintln!(
                                "WARN service.voice_usage voice usage delivery failed err={e}"
                            );
                            crate::logx::Rec::warn("voice", "pending usage application failed")
                                .err("err", &crate::logx::err_text(&e))
                                .forward();
                            break;
                        }
                    }
                }
            })
            .await;
        }
    })
}

/// ApplyNextVoiceUsageCredit: one pending credit added to its month and
/// marked applied, in one transaction. False when none is pending.
async fn apply_one(pool: &PgPool) -> Result<bool, sqlx::Error> {
    let mut conn = pool.acquire().await?;
    let mut tx = conn.begin().await?;
    let row = sqlx::query(
        "SELECT credit_id,instance_id,year,month,seconds FROM voice_usage_credits \
         WHERE applied_at IS NULL ORDER BY created_at,credit_id FOR UPDATE SKIP LOCKED LIMIT 1",
    )
    .fetch_optional(&mut *tx)
    .await?;
    let Some(row) = row else {
        return Ok(false);
    };
    let credit: String = row.try_get(0)?;
    let instance: String = row.try_get(1)?;
    let year = i64::from(row.try_get::<i32, _>(2)?);
    let month = i64::from(row.try_get::<i32, _>(3)?);
    let seconds = i64::from(row.try_get::<i32, _>(4)?);
    sqlx::query(
        "INSERT INTO livekit_monthly_usage(instance_id,year,month,used_seconds) VALUES($1,$2,$3,$4) \
         ON CONFLICT(instance_id,year,month) DO UPDATE SET used_seconds=livekit_monthly_usage.used_seconds+excluded.used_seconds",
    )
    .bind(&instance)
    .bind(year)
    .bind(month)
    .bind(seconds)
    .execute(&mut *tx)
    .await?;
    sqlx::query("UPDATE voice_usage_credits SET applied_at=CURRENT_TIMESTAMP WHERE credit_id=$1")
        .bind(&credit)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(true)
}
