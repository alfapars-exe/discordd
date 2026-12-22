//! Operational background services of the Go server:
//!
//! - `runtime_stats`: health.go's startRuntimeStatsLogger, the per-minute
//!   process sample that is logged and stored as one `runtime_telemetry`
//!   row, fed by `http_stats` (runtime_telemetry.go's httpStatsAggregator)
//!   and `heap` (the live heap bytes Go reads from runtime.MemStats);
//! - `backup`: services/backup_service*.go as it behaves on PostgreSQL;
//! - `hetzner`: the two Hetzner Cloud API calls hcloud-go makes for the
//!   metrics collector and the admin live-metrics route.
//!
//! What each one covers, and what differs from Go, is in
//! `parity-notes/w8-ops.md`.

pub mod backup;
pub mod heap;
pub mod hetzner;
pub mod http_stats;
pub mod runtime_stats;
