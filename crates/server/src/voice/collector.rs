//! services/metrics_collector.go: every 5 minutes (and once at start) each
//! LiveKit instance's /metrics is scraped into livekit_metrics_history,
//! snapshots older than 30 days are purged, and a reachable instance marks
//! /api/health's livekit_reachable. CPU and bandwidth come from counter
//! deltas between two scrapes; the Hetzner source is not configured in the
//! Rust server (HETZNER_API_TOKEN is not read).

use crate::state::State;
use crate::web::App;
use sqlx::PgPool;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const INTERVAL: Duration = Duration::from_secs(5 * 60);
const RETENTION_DAYS: i64 = 30;

struct Previous {
    cpu_seconds: f64,
    bytes_in: u64,
    bytes_out: u64,
    at: SystemTime,
}

#[derive(Default)]
struct Snapshot {
    room_count: i64,
    participant_count: i64,
    memory_bytes: u64,
    goroutines: i64,
    bytes_in: u64,
    bytes_out: u64,
    cpu_pct: f64,
    bw_in: f64,
    bw_out: f64,
    screen_shares: i64,
    available: bool,
}

fn log(level: &str, msg: &str) {
    eprintln!("{level} service.metrics {msg}");
}

/// metricsCollector.Start: a first collection now, then every interval.
pub fn start(app: Arc<App>) {
    log(
        "INFO",
        &format!("starting interval=5m0s retention_days={RETENTION_DAYS}"),
    );
    tokio::spawn(async move {
        let mut prev: HashMap<String, Previous> = HashMap::new();
        let mut ticker = tokio::time::interval(INTERVAL);
        loop {
            ticker.tick().await;
            let state = &app.state;
            let _ = tokio::time::timeout(
                Duration::from_secs(60),
                collect_all(&state.pool, state, &mut prev),
            )
            .await;
        }
    });
}

async fn collect_all(pool: &PgPool, state: &State, prev: &mut HashMap<String, Previous>) {
    let instances: Vec<(String, String)> = match sqlx::query_as(
        "SELECT id, url FROM livekit_instances ORDER BY priority ASC, created_at ASC",
    )
    .fetch_all(pool)
    .await
    {
        Ok(v) => v,
        Err(e) => {
            log(
                "ERROR",
                &format!("failed to list instances err=\"failed to list livekit instances: {e}\""),
            );
            return;
        }
    };
    if instances.is_empty() {
        return;
    }
    let now = SystemTime::now();
    for (id, url) in &instances {
        collect_one(pool, state, prev, id, url, now).await;
    }
    let unix = now
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    let cutoff = super::localtime::sql_text(unix - RETENTION_DAYS * 86_400, false);
    match sqlx::query(
        "DELETE FROM livekit_metrics_history WHERE collected_at < $1::text::timestamptz",
    )
    .bind(&cutoff)
    .execute(pool)
    .await
    {
        Err(e) => log(
            "ERROR",
            &format!("purge failed err=\"failed to purge old metrics: {e}\""),
        ),
        Ok(r) if r.rows_affected() > 0 => log(
            "INFO",
            &format!("purged old snapshots count={}", r.rows_affected()),
        ),
        Ok(_) => {}
    }
}

async fn collect_one(
    pool: &PgPool,
    state: &State,
    prev: &mut HashMap<String, Previous>,
    id: &str,
    url: &str,
    now: SystemTime,
) {
    let scraped = super::metrics::scrape(url, Duration::from_secs(10)).await;
    if scraped.is_some() {
        state.report_livekit_reachable();
    }
    let Some(m) = scraped else {
        insert(pool, id, &Snapshot::default()).await;
        return;
    };
    let mut s = Snapshot {
        room_count: m.int("livekit_room_total"),
        participant_count: m.int("livekit_participant_total"),
        memory_bytes: m.uint64("process_resident_memory_bytes"),
        goroutines: m.int("go_goroutines"),
        bytes_in: m.uint64_with_label("livekit_packet_bytes", "direction", "incoming"),
        bytes_out: m.uint64_with_label("livekit_packet_bytes", "direction", "outgoing"),
        available: true,
        ..Snapshot::default()
    };
    let cpu_seconds = m.float64("process_cpu_seconds_total");
    if let Some(p) = prev.get(id) {
        let elapsed = now.duration_since(p.at).map_or(0.0, |d| d.as_secs_f64());
        if elapsed > 0.0 {
            let delta = cpu_seconds - p.cpu_seconds;
            if delta >= 0.0 {
                s.cpu_pct = (delta / elapsed) * 100.0;
            }
            if s.bytes_in >= p.bytes_in {
                s.bw_in = (s.bytes_in - p.bytes_in) as f64 / elapsed;
            }
            if s.bytes_out >= p.bytes_out {
                s.bw_out = (s.bytes_out - p.bytes_out) as f64 / elapsed;
            }
        }
    }
    prev.insert(
        id.to_string(),
        Previous {
            cpu_seconds,
            bytes_in: s.bytes_in,
            bytes_out: s.bytes_out,
            at: now,
        },
    );
    s.screen_shares = super::screen_share_stats().0 as i64;
    insert(pool, id, &s).await;
}

async fn insert(pool: &PgPool, id: &str, s: &Snapshot) {
    let r = sqlx::query(
        "INSERT INTO livekit_metrics_history (
			instance_id, room_count, participant_count, memory_bytes,
			goroutines, bytes_in, bytes_out, cpu_pct,
			bandwidth_in_bps, bandwidth_out_bps, screen_share_count, available
		) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)",
    )
    .bind(id)
    .bind(s.room_count)
    .bind(s.participant_count)
    .bind(s.memory_bytes as i64)
    .bind(s.goroutines)
    .bind(s.bytes_in as i64)
    .bind(s.bytes_out as i64)
    .bind(s.cpu_pct)
    .bind(s.bw_in)
    .bind(s.bw_out)
    .bind(s.screen_shares)
    .bind(i64::from(s.available))
    .execute(pool)
    .await;
    if let Err(e) = r {
        let what = if s.available {
            "insert failed"
        } else {
            "insert unavailable snapshot failed"
        };
        log(
            "ERROR",
            &format!("{what} instance_id={id} err=\"failed to insert metrics snapshot: {e}\""),
        );
    }
}
