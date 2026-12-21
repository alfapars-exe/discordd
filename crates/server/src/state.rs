//! Process-wide state shared by handlers.

use sqlx::PgPool;
use std::sync::RwLock;
use std::time::{Duration, Instant};

/// health.go readinessSnapshot.
#[derive(Clone, Copy)]
pub struct Readiness {
    pub db_ok: bool,
    pub livekit_ok: bool,
    pub checked_at: Instant,
}

pub struct State {
    pub pool: PgPool,
    pub started: Instant,
    /// routes_static.go startupID: changes on every start, drives the client's
    /// "update available" banner.
    pub startup_id: String,
    pub livekit_configured: bool,
    readiness: RwLock<Option<Readiness>>,
    livekit_reachable: RwLock<bool>,
}

pub const READINESS_INTERVAL: Duration = Duration::from_secs(30);
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(2);

impl State {
    pub fn new(pool: PgPool, livekit_configured: bool) -> Self {
        State {
            pool,
            started: Instant::now(),
            startup_id: uuid::Uuid::new_v4().to_string(),
            livekit_configured,
            readiness: RwLock::new(None),
            livekit_reachable: RwLock::new(false),
        }
    }

    pub async fn ping(&self) -> bool {
        tokio::time::timeout(PROBE_TIMEOUT, sqlx::query("SELECT 1").execute(&self.pool))
            .await
            .is_ok_and(|r| r.is_ok())
    }

    /// startReadinessChecker: one probe now, then every 30 s.
    pub async fn poll_readiness(&self) {
        let snap = Readiness {
            db_ok: self.ping().await,
            livekit_ok: self.livekit_configured,
            checked_at: Instant::now(),
        };
        *self.readiness.write().expect("readiness lock") = Some(snap);
    }

    pub fn readiness(&self) -> Option<Readiness> {
        *self.readiness.read().expect("readiness lock")
    }

    /// readinessCache.ReportLiveKitReachable(true): only a positive
    /// report is kept.
    pub fn report_livekit_reachable(&self) {
        *self.livekit_reachable.write().expect("livekit lock") = true;
    }

    pub fn livekit_reachable(&self) -> bool {
        *self.livekit_reachable.read().expect("livekit lock")
    }

    pub fn uptime_seconds(&self) -> u64 {
        self.started.elapsed().as_secs()
    }
}
