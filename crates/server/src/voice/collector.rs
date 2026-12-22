//! services/metrics_collector.go: every 5 minutes (and once at start) each
//! LiveKit instance's /metrics is scraped into livekit_metrics_history,
//! snapshots older than 30 days are purged, and a reachable instance marks
//! /api/health's livekit_reachable. CPU and bandwidth come from the Hetzner
//! Cloud API when HETZNER_API_TOKEN is set and the instance names its
//! Hetzner server (`ops::hetzner`), else from counter deltas between two
//! scrapes. The two sources fail independently: a snapshot is "unavailable"
//! only when both did.

use crate::state::State;
use crate::web::App;
use sqlx::PgPool;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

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

/// The collector's state between collections: the last scrape of each
/// instance and the vCPU count of each Hetzner server.
#[derive(Default)]
struct Memory {
    prev: HashMap<String, Previous>,
    vcpus: HashMap<i64, i64>,
}

/// The running collector.
pub struct Collector {
    stop: tokio::sync::watch::Sender<bool>,
    task: tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl Collector {
    /// metricsCollector.Stop: cancels the collection in flight and waits
    /// for the worker. Repeated calls are fine.
    pub async fn stop(&self) {
        self.stop.send_replace(true);
        if let Some(task) = self.task.lock().await.take() {
            let _ = task.await;
        }
    }
}

/// metricsCollector.Start: a first collection now, then every interval.
pub fn start(app: Arc<App>) -> Collector {
    log(
        "INFO",
        &format!("starting interval=5m0s retention_days={RETENTION_DAYS}"),
    );
    let (stop, mut stopped) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(async move {
        let mut memory = Memory::default();
        let mut ticker = tokio::time::interval(INTERVAL);
        loop {
            tokio::select! {
                _ = stopped.wait_for(|s| *s) => {
                    log("INFO", "stopped");
                    return;
                }
                _ = ticker.tick() => {}
            }
            let state = &app.state;
            // collectAll's 60 s context, which Stop cancels.
            let deadline = Instant::now() + Duration::from_secs(60);
            tokio::select! {
                _ = stopped.wait_for(|s| *s) => return,
                _ = tokio::time::timeout_at(
                    deadline.into(),
                    collect_all(&state.pool, state, &mut memory, deadline),
                ) => {}
            }
        }
    });
    Collector {
        stop,
        task: tokio::sync::Mutex::new(Some(task)),
    }
}

async fn collect_all(pool: &PgPool, state: &State, memory: &mut Memory, deadline: Instant) {
    let instances: Vec<(String, String, String)> = match sqlx::query_as(
        "SELECT id, url, hetzner_server_id FROM livekit_instances ORDER BY priority ASC, created_at ASC",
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
    for (id, url, hetzner_server_id) in &instances {
        let instance = Instance {
            id,
            url,
            hetzner_server_id,
        };
        collect_one(pool, state, memory, &instance, now, deadline).await;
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

struct Instance<'a> {
    id: &'a str,
    url: &'a str,
    hetzner_server_id: &'a str,
}

/// collectOne: the LiveKit scrape and the Hetzner read are independent;
/// either can fail and the other is still recorded.
async fn collect_one(
    pool: &PgPool,
    state: &State,
    memory: &mut Memory,
    instance: &Instance<'_>,
    now: SystemTime,
    deadline: Instant,
) {
    let id = instance.id;
    let scraped = super::metrics::scrape(instance.url, Duration::from_secs(10)).await;
    if scraped.is_some() {
        state.report_livekit_reachable();
    }
    // CPU and bandwidth: the Hetzner API when it is configured for this
    // instance, the scrape deltas otherwise or when it fails.
    let mut hetzner = None;
    if !instance.hetzner_server_id.is_empty()
        && let Some(client) = crate::ops::hetzner::client()
    {
        let unix = now
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        match crate::ops::hetzner::collector_fetch(
            client,
            &mut memory.vcpus,
            instance.hetzner_server_id,
            unix,
            INTERVAL.as_secs() as i64,
            deadline,
        )
        .await
        {
            Ok(numbers) => hetzner = Some(numbers),
            Err(e) => crate::logx::Rec::error("service.metrics", "hetzner API error")
                .str("instance_id", id)
                .str("hetzner_server_id", instance.hetzner_server_id)
                .err("err", &e)
                .log(),
        }
    }
    if scraped.is_none() && hetzner.is_none() {
        insert(pool, id, &Snapshot::default()).await;
        return;
    }
    let mut s = Snapshot {
        available: true,
        ..Snapshot::default()
    };
    if let Some((cpu_pct, bw_in, bw_out)) = hetzner {
        (s.cpu_pct, s.bw_in, s.bw_out) = (cpu_pct, bw_in, bw_out);
    }
    if let Some(m) = scraped {
        s.room_count = m.int("livekit_room_total");
        s.participant_count = m.int("livekit_participant_total");
        s.memory_bytes = m.uint64("process_resident_memory_bytes");
        s.goroutines = m.int("go_goroutines");
        s.bytes_in = m.uint64_with_label("livekit_packet_bytes", "direction", "incoming");
        s.bytes_out = m.uint64_with_label("livekit_packet_bytes", "direction", "outgoing");
        let cpu_seconds = m.float64("process_cpu_seconds_total");
        if hetzner.is_none()
            && let Some(p) = memory.prev.get(id)
        {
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
        // The delta reference moves on every successful scrape, Hetzner or
        // not.
        memory.prev.insert(
            id.to_string(),
            Previous {
                cpu_seconds,
                bytes_in: s.bytes_in,
                bytes_out: s.bytes_out,
                at: now,
            },
        );
    }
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
