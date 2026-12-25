//! health.go's startRuntimeStatsLogger: every minute one sample of the
//! process is logged ("runtime stats", component `metrics`, info) and
//! stored as the `runtime_telemetry` row of that minute (an upsert on
//! `bucket_at`); every 24th tick rows older than TELEMETRY_RETENTION_DAYS
//! (default 30) are deleted.
//!
//! What is sampled, with the Go source of each number:
//!
//! | column / attribute            | Go                              | here |
//! |-------------------------------|---------------------------------|------|
//! | goroutines                    | runtime.NumGoroutine()          | tasks alive on the tokio runtime |
//! | heap_alloc_bytes              | MemStats.HeapAlloc              | bytes currently allocated (`heap`) |
//! | online_users                  | len(hub.GetOnlineUserIDs())     | the same |
//! | db_open_conns, db_in_use, db_idle | sql.DBStats                 | the sqlx pool's size and idle count |
//! | db_wait_count and the `db_*_delta` values | sql.DBStats         | 0: sqlx keeps no such counters |
//! | ws_dispatch_total, ws_rate_limit_drops_total | hub counters      | the same counters |
//! | ws_unregister_queue_* (log only) | the hub's unregister queue   | 0: the Rust hub has no such queue |
//! | http_*                        | httpStatsAggregator             | `http_stats` |
//! | diagnostics                   | JSON of pool, routes, app log   | the same object |
//!
//! Nothing reads the table over HTTP in Go either: it is operator history.

use super::http_stats;
use crate::admin::applog::AppLog;
use crate::logx::{Rec, Val};
use sqlx::PgPool;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// runtimeTelemetryPurgeEveryNTicks.
const PURGE_EVERY_N_TICKS: u64 = 24;
/// readinessProbeTimeout, the bound of the insert and of the purge.
const WRITE_TIMEOUT: Duration = Duration::from_secs(2);
/// config.defaultTelemetryRetentionDays.
const DEFAULT_RETENTION_DAYS: i64 = 30;
/// main.go: startRuntimeStatsLogger(hub, db, time.Minute, …).
pub const INTERVAL: Duration = Duration::from_secs(60);

static WS_DISPATCH: AtomicU64 = AtomicU64::new(0);
static WS_RATE_LIMIT_DROPS: AtomicU64 = AtomicU64::new(0);

/// hub.dispatchCount.Add(1): an inbound event reached its handler.
pub fn count_ws_dispatch() {
    WS_DISPATCH.fetch_add(1, Ordering::Relaxed);
}

/// hub.rateLimitDrops.Add(1): an inbound event was dropped by the
/// per-connection limiter.
pub fn count_ws_rate_limit_drop() {
    WS_RATE_LIMIT_DROPS.fetch_add(1, Ordering::Relaxed);
}

/// config.Load's TELEMETRY_RETENTION_DAYS: a positive integer, anything
/// else warns and keeps the default.
pub fn retention_days(env: impl Fn(&str) -> Option<String>) -> i64 {
    match env("TELEMETRY_RETENTION_DAYS").filter(|v| !v.is_empty()) {
        None => DEFAULT_RETENTION_DAYS,
        // strconv.Atoi: an optional sign and decimal digits.
        Some(raw) => match raw.parse::<i64>().ok().filter(|n| *n > 0) {
            Some(n) => n,
            None => {
                // slog.Warn before logx.Init (config.go:274).
                crate::logx::Rec::bare(
                    crate::logx::Sev::Warn,
                    "ignoring invalid TELEMETRY_RETENTION_DAYS env value, using default",
                )
                .str("component", "config")
                .str("value", &raw)
                .raw("default", DEFAULT_RETENTION_DAYS)
                .at("config.go:274")
                .log();
                DEFAULT_RETENTION_DAYS
            }
        },
    }
}

/// models.AppLogHealth's numbers the log line carries.
#[derive(Debug, Default, Clone, PartialEq)]
struct LogHealth {
    /// The whole struct as JSON (`diagnostics.app_log`).
    json: String,
    error_queue: u64,
    normal_queue: u64,
    dropped_error: u64,
    dropped_warn: u64,
    dropped_info: u64,
    write_failures: u64,
}

impl LogHealth {
    fn parse(json: String) -> LogHealth {
        let doc: serde_json::Value = serde_json::from_str(&json).unwrap_or_default();
        let n = |key: &str| {
            doc.get(key)
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0)
        };
        LogHealth {
            error_queue: n("error_queue"),
            normal_queue: n("normal_queue"),
            dropped_error: n("dropped_error"),
            dropped_warn: n("dropped_warn"),
            dropped_info: n("dropped_info"),
            write_failures: n("write_failures"),
            json,
        }
    }
}

/// One tick's sample.
#[derive(Debug, Clone, PartialEq)]
struct Sample {
    goroutines: i64,
    heap_alloc_bytes: u64,
    online_users: i64,
    db_max_open: i64,
    db_open_conns: i64,
    db_in_use: i64,
    db_idle: i64,
    db_wait_count: i64,
    ws_dispatch_total: u64,
    ws_rate_limit_drops_total: u64,
    http: http_stats::Window,
    log_health: LogHealth,
    uptime_seconds: u64,
}

impl Sample {
    fn take(pool: &PgPool, app_log: &AppLog, started: Instant) -> Sample {
        let open = i64::from(pool.size());
        let idle = (pool.num_idle() as i64).min(open);
        Sample {
            goroutines: tokio::runtime::Handle::current()
                .metrics()
                .num_alive_tasks() as i64,
            heap_alloc_bytes: super::heap::live_bytes(),
            online_users: crate::hub::publish::online_user_ids().len() as i64,
            db_max_open: i64::from(pool.options().get_max_connections()),
            db_open_conns: open,
            db_in_use: open - idle,
            db_idle: idle,
            db_wait_count: 0,
            ws_dispatch_total: WS_DISPATCH.load(Ordering::Relaxed),
            ws_rate_limit_drops_total: WS_RATE_LIMIT_DROPS.load(Ordering::Relaxed),
            http: http_stats::snapshot_window(),
            log_health: LogHealth::parse(app_log.health_json()),
            uptime_seconds: started.elapsed().as_secs(),
        }
    }

    /// json.Marshal of the diagnostics map (sorted keys).
    fn diagnostics(&self) -> String {
        format!(
            "{{\"app_log\":{},\"db_max_open\":{},\"db_wait_count_delta\":0,\"db_wait_duration_ms_delta\":0,\"http_routes\":{}}}",
            if self.log_health.json.is_empty() {
                "{}"
            } else {
                &self.log_health.json
            },
            self.db_max_open,
            self.http.routes
        )
    }

    /// The "runtime stats" attributes, in Go's order (health.go:347-376).
    fn attributes(&self) -> Vec<(&'static str, String)> {
        let h = &self.log_health;
        vec![
            ("db_max_open", self.db_max_open.to_string()),
            ("db_wait_count_delta", "0".into()),
            ("db_wait_duration_ms_delta", "0".into()),
            ("db_max_idle_closed_delta", "0".into()),
            ("db_max_idle_time_closed_delta", "0".into()),
            ("db_max_lifetime_closed_delta", "0".into()),
            ("http_routes", self.http.routes.clone()),
            ("app_log_error_queue", h.error_queue.to_string()),
            ("app_log_normal_queue", h.normal_queue.to_string()),
            ("app_log_dropped_error", h.dropped_error.to_string()),
            ("app_log_dropped_warn", h.dropped_warn.to_string()),
            ("app_log_dropped_info", h.dropped_info.to_string()),
            ("app_log_write_failures", h.write_failures.to_string()),
            ("goroutines", self.goroutines.to_string()),
            ("heap_alloc_bytes", self.heap_alloc_bytes.to_string()),
            ("online_users", self.online_users.to_string()),
            ("db_open_conns", self.db_open_conns.to_string()),
            ("db_in_use", self.db_in_use.to_string()),
            ("db_idle", self.db_idle.to_string()),
            ("db_wait_count", self.db_wait_count.to_string()),
            ("ws_dispatch_total", self.ws_dispatch_total.to_string()),
            (
                "ws_rate_limit_drops_total",
                self.ws_rate_limit_drops_total.to_string(),
            ),
            ("ws_unregister_queue_drops_total", "0".into()),
            ("ws_unregister_queue_len", "0".into()),
            ("http_requests", self.http.requests.to_string()),
            ("http_5xx", self.http.server_errs.to_string()),
            ("http_max_latency_ms", self.http.max_latency_ms.to_string()),
            ("http_avg_latency_ms", self.http.avg_latency_ms.to_string()),
            ("uptime_seconds", self.uptime_seconds.to_string()),
        ]
    }

    fn record(&self) -> Rec {
        self.attributes().into_iter().fold(
            Rec::info("metrics", "runtime stats"),
            |rec, (key, value)| match key {
                "http_routes" => rec.map(key, routes_value(&value)),
                _ => rec.raw(key, value),
            },
        )
    }
}

/// The routes object (sorted keys, http_stats::summarize_routes) as slog
/// gets it: map[string]any of map[string]any of int64.
fn routes_value(json: &str) -> Vec<(String, Val)> {
    fn entries(v: &serde_json::Value) -> Vec<(String, Val)> {
        let mut out: Vec<(String, Val)> = v
            .as_object()
            .into_iter()
            .flatten()
            .map(|(k, v)| {
                let value = if v.is_object() {
                    Val::Map(entries(v))
                } else {
                    Val::Raw(v.to_string())
                };
                (k.clone(), value)
            })
            .collect();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }
    entries(&serde_json::from_str(json).unwrap_or_default())
}

/// now.UTC().Truncate(time.Minute).Format("2006-01-02 15:04:05").
fn bucket_at(unix: i64) -> String {
    crate::voice::localtime::sql_text(unix - unix.rem_euclid(60), false)
}

/// sqliteRuntimeTelemetryRepo.Insert: the minute's row, replaced when it
/// exists (a restart inside the same minute).
async fn insert(pool: &PgPool, bucket: &str, s: &Sample) -> Result<(), String> {
    let query = sqlx::query(
        "INSERT INTO runtime_telemetry (
			bucket_at, goroutines, heap_alloc_bytes, online_users,
			db_open_conns, db_in_use, db_idle, db_wait_count,
			ws_dispatch_total, ws_rate_limit_drops_total,
			http_requests, http_5xx, http_max_latency_ms, http_avg_latency_ms,diagnostics
		) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15) ON CONFLICT (bucket_at) DO UPDATE SET goroutines=excluded.goroutines,heap_alloc_bytes=excluded.heap_alloc_bytes,online_users=excluded.online_users,db_open_conns=excluded.db_open_conns,db_in_use=excluded.db_in_use,db_idle=excluded.db_idle,db_wait_count=excluded.db_wait_count,ws_dispatch_total=excluded.ws_dispatch_total,ws_rate_limit_drops_total=excluded.ws_rate_limit_drops_total,http_requests=excluded.http_requests,http_5xx=excluded.http_5xx,http_max_latency_ms=excluded.http_max_latency_ms,http_avg_latency_ms=excluded.http_avg_latency_ms,diagnostics=excluded.diagnostics",
    )
    .bind(bucket)
    .bind(s.goroutines)
    .bind(s.heap_alloc_bytes as i64)
    .bind(s.online_users)
    .bind(s.db_open_conns)
    .bind(s.db_in_use)
    .bind(s.db_idle)
    .bind(s.db_wait_count)
    .bind(s.ws_dispatch_total as i64)
    .bind(s.ws_rate_limit_drops_total as i64)
    .bind(s.http.requests)
    .bind(s.http.server_errs)
    .bind(s.http.max_latency_ms)
    .bind(s.http.avg_latency_ms)
    .bind(s.diagnostics())
    .execute(pool);
    match tokio::time::timeout(WRITE_TIMEOUT, query).await {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(e)) => Err(format!(
            "failed to insert runtime telemetry: {}",
            crate::logx::db_err_text(&e)
        )),
        Err(_) => Err("failed to insert runtime telemetry: context deadline exceeded".into()),
    }
}

/// sqliteRuntimeTelemetryRepo.PurgeOlderThan: rows whose bucket is before
/// `before` (a Unix time), compared as the UTC text the bucket is.
async fn purge_older_than(pool: &PgPool, before: i64) -> Result<u64, String> {
    let cutoff = crate::voice::localtime::sql_text(before, false);
    let query = sqlx::query("DELETE FROM runtime_telemetry WHERE bucket_at < $1")
        .bind(cutoff)
        .execute(pool);
    match tokio::time::timeout(WRITE_TIMEOUT, query).await {
        Ok(Ok(done)) => Ok(done.rows_affected()),
        Ok(Err(e)) => Err(format!(
            "failed to purge old runtime telemetry: {}",
            crate::logx::db_err_text(&e)
        )),
        Err(_) => Err("failed to purge old runtime telemetry: context deadline exceeded".into()),
    }
}

/// health.go's `now.Add(-time.Duration(retentionDays) * 24 * time.Hour)` as
/// a Unix time. The product is Go's: int64 nanoseconds that wrap, so a
/// retention above 106751 days (292 years) gives a cutoff that is not that
/// many days back (999999 days puts it 184 years ahead, and the purge then
/// deletes every row), exactly as the Go server does with the same setting.
fn purge_cutoff(now_nanos: i128, retention_days: i64) -> i64 {
    const HOUR_NANOS: i64 = 3_600_000_000_000;
    let back = retention_days
        .wrapping_neg()
        .wrapping_mul(24)
        .wrapping_mul(HOUR_NANOS);
    (now_nanos + back as i128).div_euclid(1_000_000_000) as i64
}

/// One tick: the log line first (it must not depend on the database), then
/// the row, then every 24th tick the purge.
async fn tick(pool: &PgPool, app_log: &AppLog, started: Instant, tick: u64, retention_days: i64) {
    let now_nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as i128);
    let unix = (now_nanos / 1_000_000_000) as i64;
    let sample = Sample::take(pool, app_log, started);
    sample.record().log();
    if let Err(e) = insert(pool, &bucket_at(unix), &sample).await {
        crate::logx::Rec::warn("metrics", "runtime telemetry insert failed")
            .err("err", &e)
            .log();
    }
    if tick.is_multiple_of(PURGE_EVERY_N_TICKS) && retention_days > 0 {
        match purge_older_than(pool, purge_cutoff(now_nanos, retention_days)).await {
            Err(e) => crate::logx::Rec::warn("metrics", "runtime telemetry purge failed")
                .err("err", &e)
                .log(),
            Ok(deleted) if deleted > 0 => Rec::info("metrics", "runtime telemetry purged")
                .raw("count", deleted)
                .raw("retention_days", retention_days)
                .log(),
            Ok(_) => {}
        }
    }
}

/// The running logger; `stop` is startRuntimeStatsLogger's stop func.
pub struct RuntimeStats {
    stop: tokio::sync::watch::Sender<bool>,
}

impl RuntimeStats {
    /// Halts the ticker. Like Go's `close(stop)` it does not wait: a tick
    /// that is being written finishes on its own.
    pub fn stop(&self) {
        let _ = self.stop.send(true);
    }
}

/// startRuntimeStatsLogger: the first sample one interval from now.
pub fn start(
    pool: PgPool,
    app_log: AppLog,
    started: Instant,
    interval: Duration,
    retention_days: i64,
) -> RuntimeStats {
    let (stop, mut stopped) = tokio::sync::watch::channel(false);
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval_at(tokio::time::Instant::now() + interval, interval);
        // time.Ticker drops ticks a slow receiver missed.
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut n: u64 = 0;
        loop {
            tokio::select! {
                _ = stopped.changed() => return,
                _ = ticker.tick() => {
                    n += 1;
                    tick(&pool, &app_log, started, n, retention_days).await;
                }
            }
        }
    });
    RuntimeStats { stop }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env_of(value: Option<&'static str>) -> impl Fn(&str) -> Option<String> {
        move |key| {
            assert_eq!(key, "TELEMETRY_RETENTION_DAYS");
            value.map(str::to_string)
        }
    }

    #[test]
    fn retention_days_follow_config_load() {
        assert_eq!(retention_days(env_of(None)), 30);
        assert_eq!(retention_days(env_of(Some(""))), 30);
        assert_eq!(retention_days(env_of(Some("7"))), 7);
        assert_eq!(retention_days(env_of(Some("+9"))), 9);
        for bad in ["0", "-3", "x", " 5", "1.5", "5d", "99999999999999999999"] {
            assert_eq!(retention_days(env_of(Some(bad))), 30, "{bad}");
        }
    }

    /// Vectors from Go: `now.Add(-time.Duration(days) * 24 * time.Hour)` for
    /// now = time.Unix(1797934272, 123456789), as PurgeOlderThan formats it.
    #[test]
    fn the_purge_cutoff_wraps_like_go_durations() {
        let now = 1_797_934_272_i128 * 1_000_000_000 + 123_456_789;
        for (days, unix, text) in [
            (1, 1_797_847_872, "2026-12-21 10:11:12"),
            (30, 1_795_342_272, "2026-11-22 10:11:12"),
            // The last retention the product holds: 292 years back.
            (106_751, -7_425_352_128, "1734-09-13 10:11:12"),
            // One day more wraps: a cutoff in the future, every row goes.
            (106_752, 11_021_305_545, "2319-04-03 09:45:45"),
            (999_999, 7_631_741_040, "2211-11-04 08:04:00"),
            (213_504, 1_797_932_745, "2026-12-22 09:45:45"),
            (2_147_483_647, -3_437_273_158, "1861-01-28 17:54:02"),
            (i64::MAX, 1_798_020_672, "2026-12-23 10:11:12"),
        ] {
            assert_eq!(purge_cutoff(now, days), unix, "{days}");
            assert_eq!(
                crate::voice::localtime::sql_text(purge_cutoff(now, days), false),
                text,
                "{days}"
            );
        }
    }

    #[test]
    fn the_bucket_is_the_utc_minute() {
        // 2026-12-22 10:11:12 UTC.
        assert_eq!(bucket_at(1_797_934_272), "2026-12-22 10:11:00");
        assert_eq!(bucket_at(1_797_934_260), "2026-12-22 10:11:00");
        assert_eq!(bucket_at(1_797_934_319), "2026-12-22 10:11:00");
        assert_eq!(bucket_at(1_797_934_320), "2026-12-22 10:12:00");
        assert_eq!(bucket_at(0), "1970-01-01 00:00:00");
    }

    fn sample() -> Sample {
        let health = "{\"error_queue\":1,\"normal_queue\":2,\"error_capacity\":512,\"normal_capacity\":256,\
            \"dropped_error\":3,\"dropped_warn\":4,\"dropped_info\":5,\"write_failures\":6,\"failed_events\":0,\
            \"excluded_deleted\":0,\"grouped_events\":0,\"last_success_at\":\"\",\"retention_days\":7}";
        Sample {
            goroutines: 12,
            heap_alloc_bytes: 3456,
            online_users: 2,
            db_max_open: 8,
            db_open_conns: 3,
            db_in_use: 1,
            db_idle: 2,
            db_wait_count: 0,
            ws_dispatch_total: 9,
            ws_rate_limit_drops_total: 1,
            http: http_stats::Window {
                requests: 4,
                server_errs: 1,
                max_latency_ms: 30,
                avg_latency_ms: 10.25,
                routes: "{\"GET /api/health\":{\"http_5xx\":0,\"p50_ms_upper\":25,\"p95_ms_upper\":25,\"p99_ms_upper\":25,\"requests\":4}}".into(),
            },
            log_health: LogHealth::parse(health.to_string()),
            uptime_seconds: 61,
        }
    }

    #[test]
    fn diagnostics_is_gos_sorted_map() {
        let s = sample();
        let d = s.diagnostics();
        assert!(
            d.starts_with("{\"app_log\":{\"error_queue\":1,\"normal_queue\":2,"),
            "{d}"
        );
        assert!(d.ends_with(
            "\"retention_days\":7},\"db_max_open\":8,\"db_wait_count_delta\":0,\"db_wait_duration_ms_delta\":0,\
             \"http_routes\":{\"GET /api/health\":{\"http_5xx\":0,\"p50_ms_upper\":25,\"p95_ms_upper\":25,\"p99_ms_upper\":25,\"requests\":4}}}"
        ), "{d}");
        let doc: serde_json::Value = serde_json::from_str(&d).expect("valid JSON");
        let keys: Vec<&String> = doc.as_object().expect("object").keys().collect();
        assert_eq!(
            keys,
            [
                "app_log",
                "db_max_open",
                "db_wait_count_delta",
                "db_wait_duration_ms_delta",
                "http_routes"
            ]
        );
    }

    #[test]
    fn the_log_line_carries_every_attribute_in_gos_order() {
        let attributes = sample().attributes();
        let keys: Vec<&str> = attributes.iter().map(|(k, _)| *k).collect();
        assert_eq!(
            keys,
            [
                "db_max_open",
                "db_wait_count_delta",
                "db_wait_duration_ms_delta",
                "db_max_idle_closed_delta",
                "db_max_idle_time_closed_delta",
                "db_max_lifetime_closed_delta",
                "http_routes",
                "app_log_error_queue",
                "app_log_normal_queue",
                "app_log_dropped_error",
                "app_log_dropped_warn",
                "app_log_dropped_info",
                "app_log_write_failures",
                "goroutines",
                "heap_alloc_bytes",
                "online_users",
                "db_open_conns",
                "db_in_use",
                "db_idle",
                "db_wait_count",
                "ws_dispatch_total",
                "ws_rate_limit_drops_total",
                "ws_unregister_queue_drops_total",
                "ws_unregister_queue_len",
                "http_requests",
                "http_5xx",
                "http_max_latency_ms",
                "http_avg_latency_ms",
                "uptime_seconds",
            ]
        );
        let text: Vec<String> = attributes.iter().map(|(k, v)| format!("{k}={v}")).collect();
        let line = text.join(" ");
        assert!(line.contains(" app_log_error_queue=1 app_log_normal_queue=2 app_log_dropped_error=3 app_log_dropped_warn=4 app_log_dropped_info=5 app_log_write_failures=6 goroutines=12 heap_alloc_bytes=3456 "));
        assert!(line.ends_with(" http_requests=4 http_5xx=1 http_max_latency_ms=30 http_avg_latency_ms=10.25 uptime_seconds=61"));
    }

    #[test]
    fn the_ws_counters_only_grow() {
        let (d, r) = (
            WS_DISPATCH.load(Ordering::Relaxed),
            WS_RATE_LIMIT_DROPS.load(Ordering::Relaxed),
        );
        count_ws_dispatch();
        count_ws_dispatch();
        count_ws_rate_limit_drop();
        assert!(WS_DISPATCH.load(Ordering::Relaxed) >= d + 2);
        assert!(WS_RATE_LIMIT_DROPS.load(Ordering::Relaxed) > r);
    }
}
