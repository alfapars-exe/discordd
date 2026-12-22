//! services/metrics_collector.go: every 5 minutes (and once at start) each
//! LiveKit instance's /metrics is scraped into livekit_metrics_history,
//! snapshots older than 30 days are purged, and a reachable instance marks
//! /api/health's livekit_reachable. CPU and bandwidth come from the Hetzner
//! Cloud API when HETZNER_API_TOKEN is set and the instance names its
//! Hetzner server (`ops::hetzner`), else from counter deltas between two
//! scrapes. The two sources fail independently: a snapshot is "unavailable"
//! only when both did.

use crate::export::pgcancel;
use crate::shutdown::Cancel;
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

#[derive(Default, Debug, PartialEq)]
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
    crate::logx::line(crate::logx::Sev::named(level), "service.metrics", msg);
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
    // metricsLogger.Info("starting", "interval", c.interval, …): a Duration.
    crate::logx::Rec::info("service.metrics", "starting")
        .dur("interval", std::time::Duration::from_secs(300))
        .raw("retention_days", RETENTION_DAYS)
        .log();
    let (stop, mut stopped) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(async move {
        let collector = Live {
            app,
            memory: Memory::default(),
        };
        run(&mut stopped, INTERVAL, collector).await;
    });
    Collector {
        stop,
        task: tokio::sync::Mutex::new(Some(task)),
    }
}

/// One collection (collectAll), to be finished by `deadline`.
///
/// `cancel` is the collector's lifecycle. A collection it interrupts ends
/// where Go's does. The LiveKit scrape and the instance list end without a
/// record. A Hetzner request, the snapshot's insert and the purge fail
/// with the context's error, which is logged like any other ("hetzner API
/// error", "insert failed" or "insert unavailable snapshot failed", "purge
/// failed") before the collection returns.
trait Collect: Send {
    fn collect(&mut self, deadline: Instant, cancel: Cancel) -> impl Future<Output = ()> + Send;
}

/// The real one: every platform instance of the database.
struct Live {
    app: Arc<App>,
    memory: Memory,
}

impl Collect for Live {
    async fn collect(&mut self, deadline: Instant, mut cancel: Cancel) {
        let state = &self.app.state;
        collect_all(&state.pool, state, &mut self.memory, deadline, &mut cancel).await;
    }
}

/// The worker of metricsCollector.Start: one collection now, then one per
/// interval, each within collectAll's 60 s context, which Stop cancels.
///
/// Where Go says "stopped": its worker checks the lifecycle silently before
/// and after the first collection, and only the select of the ticker loop
/// logs. So a stop before or during the first collection ends without the
/// line; a stop while waiting for a tick, or during any later collection
/// (which then returns to that select), prints it.
async fn run(
    stopped: &mut tokio::sync::watch::Receiver<bool>,
    interval: Duration,
    mut collector: impl Collect,
) {
    // time.NewTicker(c.interval) comes after the first collectAll returns
    // (metrics_collector.go:144-148): the schedule is anchored at its end.
    let mut ticker: Option<tokio::time::Interval> = None;
    loop {
        match &mut ticker {
            None => {
                if *stopped.borrow() {
                    return;
                }
            }
            Some(ticker) => {
                tokio::select! {
                    biased;
                    _ = stopped.wait_for(|s| *s) => {
                        log("INFO", "stopped");
                        return;
                    }
                    _ = ticker.tick() => {}
                }
            }
        }
        let first = ticker.is_none();
        // collectAll's 60 s context under the lifecycle.
        let deadline = Instant::now() + Duration::from_secs(60);
        let cancel = Cancel::new(stopped.clone());
        let _ = tokio::time::timeout_at(deadline.into(), collector.collect(deadline, cancel)).await;
        if *stopped.borrow() {
            if !first {
                log("INFO", "stopped");
            }
            return;
        }
        if first {
            let mut t = tokio::time::interval_at(tokio::time::Instant::now() + interval, interval);
            // A Go ticker holds one missed tick and keeps its phase.
            t.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            ticker = Some(t);
        }
    }
}

/// One repository call under collectAll's context (the lifecycle with a
/// 60 s deadline), as database/sql and pgx run it: a context that ends
/// first fails the call with Go's text (`pgcancel::Ended::text`), the
/// statement it cut off is cancelled on the server and its connection
/// closed in the background. The caller logs the error as Go's does.
async fn under<T>(
    pool: &PgPool,
    cancel: &mut Cancel,
    deadline: Instant,
    work: impl AsyncFnOnce(&mut sqlx::PgConnection) -> Result<T, sqlx::Error>,
) -> Result<T, String> {
    let mut session = pgcancel::Session::new(pool);
    let out = tokio::select! {
        biased;
        ended = pgcancel::ended(cancel, Some(deadline.into())) => Err(ended),
        done = async {
            let conn = session.conn().await?;
            work(conn).await
        } => Ok(done),
    };
    match out {
        Ok(done) => {
            session.finish();
            done.map_err(|e| crate::logx::db_err_text(&e))
        }
        Err(ended) => {
            let text = ended.text(session.holds());
            session.abort();
            Err(text)
        }
    }
}

/// ctx.Err() != nil for collectAll's context.
fn ctx_done(cancel: &Cancel, deadline: Instant) -> bool {
    cancel.is_cancelled() || Instant::now() >= deadline
}

async fn collect_all(
    pool: &PgPool,
    state: &State,
    memory: &mut Memory,
    deadline: Instant,
    cancel: &mut Cancel,
) {
    let listed = under(pool, cancel, deadline, async |c| {
        sqlx::query_as(
            "SELECT id, url, hetzner_server_id FROM livekit_instances ORDER BY priority ASC, created_at ASC",
        )
        .fetch_all(c)
        .await
    })
    .await;
    let instances: Vec<(String, String, String)> = match listed {
        Ok(v) => v,
        // A stop is not a failure (metrics_collector.go:183-186); the
        // collection's own deadline is.
        Err(_) if cancel.is_cancelled() => return,
        Err(e) => {
            crate::logx::Rec::error("service.metrics", "failed to list instances")
                .err("err", &format!("failed to list livekit instances: {e}"))
                .log();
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
        if ctx_done(cancel, deadline) {
            return;
        }
        let hetzner = crate::ops::hetzner::client();
        let measured = measure(state, memory, &instance, hetzner, now, deadline, cancel).await;
        let Some(snapshot) = measured else { return };
        // historyRepo.Insert under the context whatever its state: a stop
        // that comes now fails it, and the failure is logged
        // (metrics_collector.go:334-336, 425-427).
        insert(pool, id, &snapshot, deadline, cancel).await;
    }
    if ctx_done(cancel, deadline) {
        return;
    }
    let unix = now
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    let cutoff = super::localtime::sql_text(unix - RETENTION_DAYS * 86_400, false);
    // PurgeOlderThan, likewise logged when a stop cuts it off
    // (metrics_collector.go:206-213).
    let purged = under(pool, cancel, deadline, async |c| {
        sqlx::query(
            "DELETE FROM livekit_metrics_history WHERE collected_at < $1::text::timestamptz",
        )
        .bind(&cutoff)
        .execute(c)
        .await
    })
    .await;
    match purged {
        Err(e) => crate::logx::Rec::error("service.metrics", "purge failed")
            .err("err", &format!("failed to purge old metrics: {e}"))
            .log(),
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

/// collectOne up to its row: the LiveKit scrape and the Hetzner read are
/// independent; either can fail and the other is still recorded. `hetzner`
/// is the API client when HETZNER_API_TOKEN is set. None when the stop came
/// in between: nothing is recorded then.
async fn measure(
    state: &State,
    memory: &mut Memory,
    instance: &Instance<'_>,
    hetzner_client: Option<&crate::ops::hetzner::Client>,
    now: SystemTime,
    deadline: Instant,
    cancel: &mut Cancel,
) -> Option<Snapshot> {
    let id = instance.id;
    let scraped = cancel
        .alive(super::metrics::scrape(
            instance.url,
            Duration::from_secs(10),
        ))
        .await?;
    // Cancellation is not a LiveKit outage.
    if cancel.is_cancelled() {
        return None;
    }
    if scraped.is_some() {
        state.report_livekit_reachable();
    }
    // CPU and bandwidth: the Hetzner API when it is configured for this
    // instance, the scrape deltas otherwise or when it fails.
    let mut hetzner = None;
    if !instance.hetzner_server_id.is_empty()
        && let Some(client) = hetzner_client
    {
        let unix = now
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        match crate::ops::hetzner::collector_fetch(
            &client.with_cancel(cancel.clone()),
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
    if cancel.is_cancelled() {
        return None;
    }
    if scraped.is_none() && hetzner.is_none() {
        return Some(Snapshot::default());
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
    Some(s)
}

async fn insert(pool: &PgPool, id: &str, s: &Snapshot, deadline: Instant, cancel: &mut Cancel) {
    let r = under(pool, cancel, deadline, async |c| {
        sqlx::query(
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
        .execute(c)
        .await
    })
    .await;
    if let Err(e) = r {
        let what = if s.available {
            "insert failed"
        } else {
            "insert unavailable snapshot failed"
        };
        crate::logx::Rec::error("service.metrics", what)
            .str("instance_id", id)
            .err("err", &format!("failed to insert metrics snapshot: {e}"))
            .log();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::hetzner::tests::{Fake, METRICS_OK, SERVER_OK, json, response, silent};
    use std::sync::Mutex;

    const SCRAPE: &str = "# HELP go_goroutines x\ngo_goroutines 42\nprocess_resident_memory_bytes 1.5e+06\n\
        livekit_room_total 2\nlivekit_participant_total 5\n\
        livekit_packet_bytes{direction=\"incoming\"} 1000\nlivekit_packet_bytes{direction=\"outgoing\"} 2000\n\
        process_cpu_seconds_total 12.5\n";

    fn scrape_ok(body: &str) -> Vec<u8> {
        response(200, &[("Content-Type", "text/plain")], body)
    }

    /// A State that never reaches its database.
    fn state() -> State {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://u:p@127.0.0.1:1/none")
            .expect("lazy pool");
        State::new(pool, true)
    }

    fn soon() -> Instant {
        Instant::now() + Duration::from_secs(20)
    }

    fn at(unix: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(unix)
    }

    async fn measured(
        state: &State,
        memory: &mut Memory,
        livekit: &Fake,
        hetzner: Option<&Fake>,
        hetzner_server_id: &str,
        now: SystemTime,
    ) -> Option<Snapshot> {
        let url = format!("ws://127.0.0.1:{}", livekit.port);
        let instance = Instance {
            id: "lk1",
            url: &url,
            hetzner_server_id,
        };
        let client = hetzner.map(Fake::client);
        measure(
            state,
            memory,
            &instance,
            client.as_ref(),
            now,
            soon(),
            &mut Cancel::never(),
        )
        .await
    }

    /// collectOne with both sources answering: the scrape's counters, the
    /// Hetzner CPU (divided by the vCPU count) and bandwidth.
    #[tokio::test]
    async fn both_sources_make_one_snapshot() {
        let livekit = Fake::start(vec![scrape_ok(SCRAPE)]);
        let hetzner = Fake::start(vec![json(200, SERVER_OK), json(200, METRICS_OK)]);
        let (state, mut memory) = (state(), Memory::default());
        let got = measured(
            &state,
            &mut memory,
            &livekit,
            Some(&hetzner),
            "42",
            at(1_797_934_272),
        )
        .await;
        assert_eq!(
            got,
            Some(Snapshot {
                room_count: 2,
                participant_count: 5,
                memory_bytes: 1_500_000,
                goroutines: 42,
                bytes_in: 1000,
                bytes_out: 2000,
                cpu_pct: 87.5,
                bw_in: 1000.5,
                bw_out: 7.0,
                screen_shares: 0,
                available: true,
            })
        );
        assert!(state.livekit_reachable());
        assert_eq!(memory.vcpus.get(&42), Some(&4));
        assert!(memory.prev.contains_key("lk1"));
        assert!(livekit.requests()[0].starts_with("GET /metrics HTTP/1.1"));
        let asked = hetzner.requests();
        assert_eq!(asked.len(), 2);
        assert!(asked[0].starts_with("GET /v1/servers/42 HTTP/1.1"));
        // The window is the collector's interval, ending now.
        assert!(asked[1].starts_with(
            "GET /v1/servers/42/metrics?end=2026-12-22T10%3A11%3A12Z&start=2026-12-22T10%3A06%3A12Z&type=cpu&type=network "
        ));
    }

    /// LiveKit down, Hetzner up: an available snapshot with Hetzner's
    /// numbers and no counters; reachability is not reported.
    #[tokio::test]
    async fn hetzner_alone_keeps_the_instance_available() {
        let livekit = Fake::start(vec![response(503, &[], "")]);
        let hetzner = Fake::start(vec![json(200, SERVER_OK), json(200, METRICS_OK)]);
        let (state, mut memory) = (state(), Memory::default());
        let got = measured(&state, &mut memory, &livekit, Some(&hetzner), "42", at(600)).await;
        assert_eq!(
            got,
            Some(Snapshot {
                cpu_pct: 87.5,
                bw_in: 1000.5,
                bw_out: 7.0,
                available: true,
                ..Snapshot::default()
            })
        );
        assert!(!state.livekit_reachable());
        assert!(memory.prev.is_empty());
    }

    /// Hetzner failing (or not set up): CPU and bandwidth are the deltas of
    /// two scrapes; both failing is the unavailable snapshot.
    #[tokio::test]
    async fn the_scrape_deltas_stand_in_for_hetzner() {
        let later = SCRAPE
            .replace("\"incoming\"} 1000", "\"incoming\"} 4000")
            .replace("\"outgoing\"} 2000", "\"outgoing\"} 8000")
            .replace(
                "process_cpu_seconds_total 12.5",
                "process_cpu_seconds_total 42.5",
            );
        let livekit = Fake::start(vec![
            scrape_ok(SCRAPE),
            scrape_ok(&later),
            response(500, &[], ""),
        ]);
        let failing = Fake::start(vec![json(500, "{}")]);
        let (state, mut memory) = (state(), Memory::default());
        // First scrape: nothing to compare with.
        let first = measured(
            &state,
            &mut memory,
            &livekit,
            Some(&failing),
            "42",
            at(1000),
        )
        .await
        .expect("snapshot");
        assert_eq!((first.cpu_pct, first.bw_in, first.bw_out), (0.0, 0.0, 0.0));
        assert!(first.available);
        // 300 s later, without a Hetzner server id: 30 CPU seconds is 10 %.
        let second = measured(&state, &mut memory, &livekit, Some(&failing), "", at(1300))
            .await
            .expect("snapshot");
        assert_eq!(
            (second.cpu_pct, second.bw_in, second.bw_out),
            (10.0, 10.0, 20.0)
        );
        // Both sources down: available false, every number zero.
        let third = measured(
            &state,
            &mut memory,
            &livekit,
            Some(&failing),
            "42",
            at(1600),
        )
        .await;
        assert_eq!(third, Some(Snapshot::default()));
    }

    /// Stop during the Hetzner request: the call ends at once (its error is
    /// logged) and the instance gets no row.
    #[tokio::test]
    async fn a_stop_during_the_hetzner_request_ends_the_collection() {
        let livekit = Fake::start(vec![scrape_ok(SCRAPE)]);
        let (port, accepted) = silent();
        let (stop, stopped) = tokio::sync::watch::channel(false);
        let state = state();
        let url = format!("ws://127.0.0.1:{}", livekit.port);
        let work = tokio::spawn(async move {
            let mut memory = Memory::default();
            let instance = Instance {
                id: "lk1",
                url: &url,
                hetzner_server_id: "42",
            };
            let hanging = crate::ops::hetzner::tests::client_at(port);
            let got = measure(
                &state,
                &mut memory,
                &instance,
                Some(&hanging),
                at(600),
                soon(),
                &mut Cancel::new(stopped),
            )
            .await;
            (got, memory.prev.len())
        });
        tokio::task::spawn_blocking(move || accepted.recv_timeout(Duration::from_secs(10)))
            .await
            .expect("join")
            .expect("the Hetzner request never started");
        let stop_at = Instant::now();
        stop.send_replace(true);
        let (got, remembered) = work.await.expect("join");
        assert!(stop_at.elapsed() < Duration::from_secs(2));
        assert_eq!(got, None);
        // The delta reference is not moved by a cancelled collection.
        assert_eq!(remembered, 0);
    }

    /// A collection that takes `takes`, or until it is cancelled.
    struct Slow {
        takes: Duration,
        runs: Arc<Mutex<Vec<bool>>>,
    }

    impl Collect for Slow {
        async fn collect(&mut self, _deadline: Instant, mut cancel: Cancel) {
            let finished = cancel.alive(tokio::time::sleep(self.takes)).await.is_some();
            self.runs.lock().expect("lock").push(finished);
        }
    }

    /// Drives the worker; `stop_after` is when Stop comes. Returns each
    /// collection (true when it ran to its end) once the worker is gone.
    async fn worker(takes: Duration, interval: Duration, stop_after: Duration) -> Vec<bool> {
        let (stop, mut stopped) = tokio::sync::watch::channel(false);
        let runs = Arc::new(Mutex::new(Vec::new()));
        let slow = Slow {
            takes,
            runs: runs.clone(),
        };
        let task = tokio::spawn(async move { run(&mut stopped, interval, slow).await });
        tokio::time::sleep(stop_after).await;
        stop.send_replace(true);
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("the worker ends with the stop")
            .expect("join");
        runs.lock().expect("lock").clone()
    }

    /// The worker's schedule and how a Stop ends it (which of these ends
    /// print "stopped" is in `run`'s comment; the line itself goes to the
    /// process log, which contract/parity/shutdown.mjs reads).
    #[tokio::test]
    async fn the_worker_collects_now_then_every_interval_and_ends_with_the_stop() {
        let ms = Duration::from_millis;
        // Stop while idle after the first collection.
        assert_eq!(worker(ms(10), ms(5000), ms(150)).await, [true]);
        // Stop during the first collection: it is cancelled.
        assert_eq!(worker(ms(5000), ms(5000), ms(100)).await, [false]);
        // Stop during a later collection: the first ran, the second is cut.
        assert_eq!(worker(ms(100), ms(200), ms(370)).await, [true, false]);
        // The ticker starts when the first collection ends: 250 ms in, so
        // the second collection is due at 550 ms and a stop at 400 ms finds
        // the worker idle.
        assert_eq!(worker(ms(250), ms(300), ms(400)).await, [true]);
        // Several intervals.
        let runs = worker(ms(10), ms(100), ms(350)).await;
        assert!(runs.len() >= 3 && runs.iter().all(|r| *r), "{runs:?}");
    }

    /// A collection that records when it began and takes `takes[i]`.
    struct Timed {
        began: tokio::time::Instant,
        takes: Vec<Duration>,
        starts: Arc<Mutex<Vec<Duration>>>,
    }

    impl Collect for Timed {
        async fn collect(&mut self, _deadline: Instant, mut cancel: Cancel) {
            let n = {
                let mut starts = self.starts.lock().expect("lock");
                starts.push(self.began.elapsed());
                starts.len() - 1
            };
            let takes = self.takes.get(n).copied().unwrap_or_default();
            cancel.alive(tokio::time::sleep(takes)).await;
        }
    }

    /// metrics_collector.go:144-148: time.NewTicker comes after the first
    /// collectAll returns, so the schedule counts from that collection's
    /// end; a later collection that overruns the interval is followed by
    /// one held tick, and the ticks keep their phase. With a first
    /// collection of 600 ms and an interval of 200 ms the next ones begin
    /// at 800 ms and 1000 ms (a ticker made before the first collection
    /// would have had a tick waiting at 600 ms, and a burst after it).
    #[tokio::test]
    async fn the_schedule_starts_after_the_first_collection() {
        let ms = Duration::from_millis;
        let (stop, mut stopped) = tokio::sync::watch::channel(false);
        let starts = Arc::new(Mutex::new(Vec::new()));
        let timed = Timed {
            began: tokio::time::Instant::now(),
            takes: vec![ms(600), ms(10), ms(10), ms(10), ms(10)],
            starts: starts.clone(),
        };
        let task = tokio::spawn(async move { run(&mut stopped, ms(200), timed).await });
        tokio::time::sleep(ms(1100)).await;
        stop.send_replace(true);
        task.await.expect("join");
        let starts = starts.lock().expect("lock").clone();
        assert!(starts.len() >= 3, "{starts:?}");
        assert!(starts[1] >= ms(790) && starts[1] < ms(950), "{starts:?}");
        assert!(starts[2] >= ms(990) && starts[2] < ms(1100), "{starts:?}");
    }

    /// A statement under collectAll's context, with a database that takes
    /// the connection and never answers: the stop fails it with
    /// "context canceled", the deadline with "context deadline exceeded"
    /// (the call never got past waiting for a connection). The caller logs
    /// that error as "insert failed" or "purge failed", as Go's does.
    #[tokio::test]
    async fn a_statement_cut_off_fails_with_the_context_error() {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("an ephemeral port");
        let port = listener.local_addr().unwrap().port();
        let held = tokio::spawn(async move {
            let mut open = Vec::new();
            while let Ok((socket, _)) = listener.accept().await {
                open.push(socket);
            }
        });
        let pool = sqlx::postgres::PgPoolOptions::new()
            .acquire_timeout(Duration::from_secs(60))
            .connect_lazy(&format!("postgres://u:p@127.0.0.1:{port}/d"))
            .unwrap();
        let (stop, stopped) = tokio::sync::watch::channel(false);
        let mut cancel = Cancel::new(stopped);
        let stmt =
            async |c: &mut sqlx::PgConnection| sqlx::query("SELECT 1").execute(c).await.map(|_| ());
        let far = Instant::now() + Duration::from_secs(60);
        let stopper = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            stop.send_replace(true);
            stop
        });
        let got = under(&pool, &mut cancel, far, stmt).await;
        assert_eq!(got, Err("context canceled".to_string()));
        drop(stopper.await);
        let mut never = Cancel::never();
        let soon = Instant::now() + Duration::from_millis(100);
        let got = under(&pool, &mut never, soon, stmt).await;
        assert_eq!(got, Err("context deadline exceeded".to_string()));
        held.abort();
    }

    /// A stop that was already called: no collection at all.
    #[tokio::test]
    async fn a_stopped_worker_never_collects() {
        let (stop, mut stopped) = tokio::sync::watch::channel(false);
        stop.send_replace(true);
        let runs = Arc::new(Mutex::new(Vec::new()));
        let slow = Slow {
            takes: Duration::from_millis(1),
            runs: runs.clone(),
        };
        run(&mut stopped, Duration::from_millis(10), slow).await;
        assert!(runs.lock().expect("lock").is_empty());
    }
}
