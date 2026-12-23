//! The backup service with a recorded sink and a fake `hf`, plus the real
//! subprocess runner against the system shell.

use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

type Calls = Arc<Mutex<Vec<(Vec<(String, String)>, String, Vec<String>, Duration)>>>;

struct Rig {
    backup: Backup,
    events: Arc<Mutex<Vec<Event>>>,
    calls: Calls,
    dir: std::path::PathBuf,
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Rig {
    fn events(&self) -> Vec<Event> {
        self.events.lock().expect("lock").clone()
    }
    fn lines(&self) -> Vec<String> {
        self.events()
            .into_iter()
            .filter_map(|e| match e {
                Event::Line(l) => Some(l),
                _ => None,
            })
            .collect()
    }
    fn rows(&self) -> Vec<(&'static str, &'static str, BTreeMap<String, String>)> {
        self.events()
            .into_iter()
            .filter_map(|e| match e {
                Event::Info(m, meta) => Some(("info", m, meta)),
                Event::Error(m, meta) => Some(("error", m, meta)),
                Event::Line(_) => None,
            })
            .collect()
    }
    fn calls(&self) -> usize {
        self.calls.lock().expect("lock").len()
    }
}

fn scratch() -> std::path::PathBuf {
    static N: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "hichat-backup-test-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::SeqCst)
    ));
    std::fs::create_dir_all(&dir).expect("scratch");
    dir
}

fn meta(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// A service whose `hf` answers `result` and whose uploads directory
/// exists, with the delays given.
fn rig_with(
    enabled: bool,
    delay: Duration,
    interval: Duration,
    result: impl Fn(&Invocation) -> (Vec<u8>, Option<String>) + Send + Sync + 'static,
) -> Rig {
    let nanos = i64::try_from(interval.as_nanos()).expect("a Go duration");
    rig_nanos(enabled, delay, nanos, result)
}

/// The same with cfg.Backup.Interval as Go's nanoseconds.
fn rig_nanos(
    enabled: bool,
    delay: Duration,
    interval: i64,
    result: impl Fn(&Invocation) -> (Vec<u8>, Option<String>) + Send + Sync + 'static,
) -> Rig {
    let dir = scratch();
    let uploads = dir.join("uploads");
    std::fs::create_dir_all(&uploads).expect("uploads");
    let cfg = Config {
        enabled,
        hf_token: if enabled {
            "hf_test".into()
        } else {
            String::new()
        },
        hf_bucket: "team/bucket".into(),
        interval,
        upload_dir: uploads.display().to_string(),
        work_dir: dir.join("work").join("deep").display().to_string(),
    };
    let events = Arc::new(Mutex::new(Vec::new()));
    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let (seen, recorded) = (events.clone(), calls.clone());
    let sink: Sink = Arc::new(move |e| seen.lock().expect("lock").push(e));
    let runner: Runner = Arc::new(move |inv| {
        recorded.lock().expect("lock").push((
            inv.env.clone(),
            inv.name.clone(),
            inv.args.clone(),
            inv.timeout,
        ));
        result(&inv)
    });
    Rig {
        backup: Backup::with(cfg, sink, runner, delay),
        events,
        calls,
        dir,
    }
}

fn rig(result: impl Fn(&Invocation) -> (Vec<u8>, Option<String>) + Send + Sync + 'static) -> Rig {
    rig_with(
        true,
        Duration::from_millis(5),
        Duration::from_secs(3600),
        result,
    )
}

fn env_of(pairs: &[(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
    let pairs = pairs.to_vec();
    move |key| {
        pairs
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v.to_string())
    }
}

#[test]
fn config_follows_config_load() {
    let cfg = Config::load(env_of(&[("DATABASE_URL", "postgres://h/db")])).expect("defaults");
    assert_eq!(
        cfg,
        Config {
            enabled: false,
            hf_token: String::new(),
            hf_bucket: "argeinfina/discord".into(),
            interval: 3_600_000_000_000,
            upload_dir: "./data/uploads".into(),
            work_dir: "/tmp/hichat-backup".into(),
        }
    );
    let cfg = Config::load(env_of(&[
        ("HF_TOKEN", "hf_x"),
        ("HF_BUCKET", "me/b"),
        ("UPLOAD_DIR", "/u"),
        ("BACKUP_WORKDIR", "/w"),
        ("BACKUP_INTERVAL_HOURS", "6"),
    ]))
    .expect("set");
    assert!(cfg.enabled);
    assert_eq!(
        (
            cfg.hf_bucket.as_str(),
            cfg.upload_dir.as_str(),
            cfg.work_dir.as_str()
        ),
        ("me/b", "/u", "/w")
    );
    assert_eq!(cfg.interval, 6 * 3_600_000_000_000);

    let interval = |pairs: &[(&'static str, &'static str)]| {
        Config::load(env_of(pairs)).map(|c| c.interval / 1_000_000_000)
    };
    // Below one hour is one hour.
    assert_eq!(interval(&[("BACKUP_INTERVAL_HOURS", "0")]), Ok(3600));
    assert_eq!(interval(&[("BACKUP_INTERVAL_HOURS", "-4")]), Ok(3600));
    assert_eq!(interval(&[("BACKUP_INTERVAL_HOURS", "+2")]), Ok(7200));
    // Minutes win from 15 up, and are ignored below.
    assert_eq!(interval(&[("BACKUP_INTERVAL_MINUTES", "15")]), Ok(900));
    assert_eq!(interval(&[("BACKUP_INTERVAL_MINUTES", "14")]), Ok(3600));
    assert_eq!(
        interval(&[
            ("BACKUP_INTERVAL_HOURS", "3"),
            ("BACKUP_INTERVAL_MINUTES", "45")
        ]),
        Ok(2700)
    );
    assert_eq!(interval(&[("BACKUP_INTERVAL_MINUTES", "")]), Ok(3600));
    // Not an integer stops the boot; an empty hours value counts as set.
    for (pairs, want) in [
        (
            vec![("BACKUP_INTERVAL_HOURS", "x")],
            "invalid BACKUP_INTERVAL_HOURS: strconv.Atoi: parsing \"x\": invalid syntax",
        ),
        (
            vec![("BACKUP_INTERVAL_HOURS", "")],
            "invalid BACKUP_INTERVAL_HOURS: strconv.Atoi: parsing \"\": invalid syntax",
        ),
        (
            vec![("BACKUP_INTERVAL_HOURS", "1.5")],
            "invalid BACKUP_INTERVAL_HOURS: strconv.Atoi: parsing \"1.5\": invalid syntax",
        ),
        (
            vec![("BACKUP_INTERVAL_HOURS", "99999999999999999999")],
            "invalid BACKUP_INTERVAL_HOURS: strconv.Atoi: parsing \"99999999999999999999\": value out of range",
        ),
        (
            vec![("BACKUP_INTERVAL_MINUTES", "30m")],
            "invalid BACKUP_INTERVAL_MINUTES: strconv.Atoi: parsing \"30m\": invalid syntax",
        ),
        // Hours are read first.
        (
            vec![
                ("BACKUP_INTERVAL_HOURS", "h"),
                ("BACKUP_INTERVAL_MINUTES", "m"),
            ],
            "invalid BACKUP_INTERVAL_HOURS: strconv.Atoi: parsing \"h\": invalid syntax",
        ),
    ] {
        assert_eq!(interval(&pairs), Err(want.to_string()));
    }
    // A bad BACKUP_DAILY_KEEP only warns.
    for keep in ["0", "-1", "many", "7"] {
        assert!(Config::load(env_of(&[("BACKUP_DAILY_KEEP", keep)])).is_ok());
    }
}

#[test]
fn truncation_cuts_bytes_like_go() {
    assert_eq!(truncate("abc", 3), "abc");
    assert_eq!(truncate("abcd", 3), "abc…");
    // A cut inside "é" leaves a byte the log pipeline replaces.
    assert_eq!(truncate("abé", 3), "ab\u{fffd}…");
    assert_eq!(truncate(&"x".repeat(600), 512).len(), 512 + "…".len());
}

#[tokio::test]
async fn a_cycle_copies_the_uploads_and_never_deletes() {
    let rig = rig(|_| (b"synced".to_vec(), None));
    rig.backup.run_cycle().await;
    let uploads = rig.dir.join("uploads").display().to_string();
    assert_eq!(
        *rig.calls.lock().expect("lock"),
        [(
            vec![
                ("HF_TOKEN".to_string(), "hf_test".to_string()),
                ("HF_XET_HIGH_PERFORMANCE".to_string(), "1".to_string()),
            ],
            "hf".to_string(),
            vec![
                "sync".to_string(),
                uploads,
                "hf://buckets/team/bucket/latest/uploads".to_string(),
            ],
            Duration::from_secs(3600),
        )]
    );
    // The work directory was made, parents included.
    assert!(rig.dir.join("work").join("deep").is_dir());
    let lines = rig.lines();
    assert_eq!(lines.len(), 4, "{lines:?}");
    assert_eq!(lines[0], "cycle start db_only=false");
    assert_eq!(
        lines[1],
        "db snapshot skipped: remote DSN, upstream is already persistent dsn=***"
    );
    assert!(
        lines[2].starts_with("uploads sync ok duration="),
        "{lines:?}"
    );
    assert!(
        lines[3].starts_with("cycle complete duration="),
        "{lines:?}"
    );
    assert_eq!(
        rig.rows(),
        [
            (
                "info",
                "backup cycle started",
                meta(&[("db_only", "false")])
            ),
            (
                "info",
                "backup cycle complete",
                meta(&[
                    ("bucket", "team/bucket"),
                    ("db_only", "false"),
                    ("duration_seconds", "0"),
                ])
            ),
        ]
    );
}

#[tokio::test]
async fn a_failed_sync_is_reported_and_the_cycle_still_completes() {
    let rig = rig(|_| {
        (
            b"boom: token=abc123 denied\n".to_vec(),
            Some("exit status 3".into()),
        )
    });
    rig.backup.run_cycle().await;
    let rows = rig.rows();
    assert_eq!(rows.len(), 3);
    assert_eq!(
        rows[1],
        (
            "error",
            "backup step failed",
            meta(&[
                ("step", "hf sync uploads"),
                // pkg.ErrText masks what looks like a credential.
                (
                    "error",
                    "hf sync: exit status 3 (output: boom: token=*** denied\n)"
                ),
            ])
        )
    );
    assert_eq!(rows[2].1, "backup cycle complete");
    assert!(!rig.lines().iter().any(|l| l.starts_with("uploads sync ok")));

    // The output is cut at 1024 bytes, the whole text at 512.
    let rig = super::tests::rig(|_| (vec![b'x'; 5000], Some("exit status 1".into())));
    rig.backup.run_cycle().await;
    let error = rig.rows()[1].2["error"].clone();
    assert!(error.starts_with("hf sync: exit status 1 (output: xxxx"));
    assert_eq!(error.len(), 512 + "…".len());
    assert!(error.ends_with('…'));
}

#[tokio::test]
async fn a_missing_uploads_directory_is_skipped_without_calling_hf() {
    let rig = rig(|_| (Vec::new(), None));
    let uploads = rig.dir.join("uploads");
    std::fs::remove_dir_all(&uploads).expect("remove");
    rig.backup.run_cycle().await;
    assert_eq!(rig.calls(), 0);
    let lines = rig.lines();
    assert_eq!(
        lines[2],
        format!("source dir missing, skipping src_dir={}", uploads.display())
    );
    assert!(lines[3].starts_with("uploads sync ok duration="));
    assert_eq!(
        rig.rows().iter().map(|r| r.1).collect::<Vec<_>>(),
        ["backup cycle started", "backup cycle complete"]
    );
}

#[tokio::test]
async fn a_work_directory_that_cannot_be_made_ends_the_cycle() {
    let mut rig = rig(|_| (Vec::new(), None));
    let blocker = rig.dir.join("blocker");
    std::fs::write(&blocker, b"file").expect("file");
    let cfg = Config {
        work_dir: blocker.join("under").join("it").display().to_string(),
        ..rig.backup.inner.cfg.clone()
    };
    let (sink, runner) = (
        rig.backup.inner.sink.clone(),
        rig.backup.inner.runner.clone(),
    );
    rig.backup = Backup::with(cfg, sink, runner, Duration::ZERO);
    rig.backup.run_cycle().await;
    assert_eq!(rig.calls(), 0);
    assert_eq!(rig.lines(), ["cycle start db_only=false"]);
    assert_eq!(
        rig.rows(),
        [
            (
                "info",
                "backup cycle started",
                meta(&[("db_only", "false")])
            ),
            (
                "error",
                "backup step failed",
                meta(&[
                    ("step", "workdir mkdir"),
                    (
                        "error",
                        &format!("mkdir {}: {}", blocker.display(), not_a_directory())
                    ),
                ])
            ),
        ]
    );
}

#[tokio::test]
async fn a_disabled_service_only_says_so() {
    let rig = rig_with(false, Duration::ZERO, Duration::from_millis(5), |_| {
        (Vec::new(), None)
    });
    rig.backup.start();
    rig.backup.start();
    tokio::time::sleep(Duration::from_millis(60)).await;
    rig.backup.stop().await;
    rig.backup.shutdown().await;
    assert_eq!(rig.calls(), 0);
    assert_eq!(
        rig.events(),
        [
            Event::Line("disabled (HF_TOKEN not set)".into()),
            Event::Line("disabled (HF_TOKEN not set)".into()),
            Event::Line("shutdown backup skipped: disabled (HF_TOKEN not set)".into()),
        ]
    );
}

#[tokio::test]
async fn the_schedule_starts_once_and_stop_ends_it() {
    let rig = rig_with(
        true,
        Duration::from_millis(40),
        Duration::from_millis(60),
        |_| (Vec::new(), None),
    );
    let started = Instant::now();
    rig.backup.start();
    rig.backup.start();
    assert_eq!(rig.lines(), ["enabled bucket=team/bucket interval=60ms"]);
    // The first cycle after the initial delay, not before, then at most one
    // per interval, however late a busy machine is with them.
    loop {
        let calls = rig.calls();
        let ms = started.elapsed().as_millis();
        let due = if ms < 40 { 0 } else { 1 + (ms - 40) / 60 };
        assert!(calls as u128 <= due, "{calls} after {ms} ms");
        if calls >= 4 {
            break;
        }
        assert!(ms < 30_000, "{calls} after {ms} ms");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    rig.backup.stop().await;
    rig.backup.stop().await;
    let stopped = rig.calls();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(rig.calls(), stopped);
    // Stop is terminal.
    rig.backup.start();
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(rig.calls(), stopped);
    rig.backup.shutdown().await;
    assert_eq!(
        rig.lines().last().map(String::as_str),
        Some("shutdown backup skipped: remote DSN, already persistent")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn stop_cancels_a_running_sync_and_waits_for_the_cycle() {
    let rig = rig_with(true, Duration::ZERO, Duration::from_secs(3600), |inv| {
        // A child that only ends when it is killed.
        let started = Instant::now();
        while !*inv.cancelled.borrow() && started.elapsed() < Duration::from_secs(20) {
            std::thread::sleep(Duration::from_millis(5));
        }
        (Vec::new(), Some("exit status 1".into()))
    });
    rig.backup.start();
    let started = Instant::now();
    while rig.calls() == 0 && started.elapsed() < Duration::from_secs(10) {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(rig.calls(), 1);
    // Two callers: both return only after the cycle has ended.
    let (a, b) = (rig.backup.clone(), rig.backup.clone());
    let first = tokio::spawn(async move { a.stop().await });
    b.stop().await;
    first.await.expect("join");
    assert!(started.elapsed() < Duration::from_secs(10));
    let rows = rig.rows();
    assert_eq!(
        rows.iter().map(|r| r.1).collect::<Vec<_>>(),
        [
            "backup cycle started",
            "backup step failed",
            "backup cycle complete"
        ]
    );
    assert_eq!(rows[1].2["error"], "hf sync: exit status 1 (output: )");
}

#[tokio::test]
async fn a_stop_before_the_first_cycle_runs_nothing() {
    let rig = rig_with(
        true,
        Duration::from_secs(3600),
        Duration::from_secs(3600),
        |_| (Vec::new(), None),
    );
    rig.backup.start();
    let started = Instant::now();
    rig.backup.stop().await;
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(rig.calls(), 0);
    assert!(rig.rows().is_empty());
    // A cycle asked for after Stop does nothing either.
    rig.backup.run_cycle().await;
    assert!(rig.rows().is_empty());
}

// ---- the real runner ------------------------------------------------------

fn shell(script: &str) -> (String, Vec<String>) {
    if cfg!(windows) {
        ("cmd".into(), vec!["/c".into(), script.to_string()])
    } else {
        ("sh".into(), vec!["-c".into(), script.to_string()])
    }
}

fn invoke(
    name: &str,
    args: Vec<String>,
    env: &[(&str, &str)],
    timeout: Duration,
) -> (watch::Sender<bool>, Invocation) {
    let (tx, rx) = watch::channel(false);
    let inv = Invocation {
        env: env
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
        name: name.to_string(),
        args,
        timeout,
        cancelled: rx,
    };
    (tx, inv)
}

#[test]
fn the_runner_returns_both_streams_and_the_exit_status() {
    let script = if cfg!(windows) {
        "echo out& echo err 1>&2& echo %HF_PROBE%& exit 3"
    } else {
        "echo out; echo err 1>&2; echo $HF_PROBE; exit 3"
    };
    let (name, args) = shell(script);
    let (_tx, inv) = invoke(
        &name,
        args,
        &[("HF_PROBE", "seen")],
        Duration::from_secs(30),
    );
    let (out, err) = run_command(inv);
    // cmd's echo keeps the space before a redirection.
    let text = String::from_utf8_lossy(&out)
        .replace("\r\n", "\n")
        .replace(" \n", "\n");
    assert_eq!(text, "out\nerr\nseen\n");
    assert_eq!(err.as_deref(), Some("exit status 3"));

    let (name, args) = shell("echo fine");
    let (_tx, inv) = invoke(&name, args, &[], Duration::from_secs(30));
    let (out, err) = run_command(inv);
    assert_eq!(String::from_utf8_lossy(&out).trim(), "fine");
    assert_eq!(err, None);
}

#[test]
fn a_missing_program_reads_like_exec_lookpath() {
    let (_tx, inv) = invoke(
        "hichat-no-such-program",
        vec![],
        &[],
        Duration::from_secs(5),
    );
    let (out, err) = run_command(inv);
    assert!(out.is_empty());
    let var = if cfg!(windows) { "%PATH%" } else { "$PATH" };
    assert_eq!(
        err,
        Some(format!(
            "exec: \"hichat-no-such-program\": executable file not found in {var}"
        ))
    );
}

/// A command that runs for a long time on its own.
fn sleeper() -> (String, Vec<String>) {
    if cfg!(windows) {
        (
            "ping".into(),
            vec!["-n".into(), "60".into(), "127.0.0.1".into()],
        )
    } else {
        ("sleep".into(), vec!["60".into()])
    }
}

#[test]
fn the_runner_kills_the_child_on_cancel_and_at_the_limit() {
    let killed = if cfg!(windows) {
        "exit status 1"
    } else {
        "signal: killed"
    };
    let (name, args) = sleeper();
    let (tx, inv) = invoke(&name, args, &[], Duration::from_secs(120));
    let started = Instant::now();
    let canceller = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        tx.send_replace(true);
        tx
    });
    let (_, err) = run_command(inv);
    let _tx = canceller.join().expect("join");
    assert_eq!(err.as_deref(), Some(killed));
    assert!(started.elapsed() < Duration::from_secs(30));

    let (name, args) = sleeper();
    let (_tx, inv) = invoke(&name, args, &[], Duration::from_millis(300));
    let started = Instant::now();
    let (_, err) = run_command(inv);
    assert_eq!(err.as_deref(), Some(killed));
    assert!(started.elapsed() < Duration::from_secs(30));
}

#[test]
fn directories_are_made_like_mkdirall() {
    let dir = scratch();
    let deep = dir.join("a").join("b").join("c");
    assert_eq!(mkdir_all(&deep, 0o750), Ok(()));
    assert!(deep.is_dir());
    assert_eq!(mkdir_all(&deep, 0o750), Ok(()));
    let file = dir.join("file");
    std::fs::write(&file, b"x").expect("file");
    assert_eq!(
        mkdir_all(&file, 0o750),
        Err(format!("mkdir {}: {}", file.display(), not_a_directory()))
    );
    assert_eq!(
        mkdir_all(&file.join("x").join("y"), 0o750),
        Err(format!("mkdir {}: {}", file.display(), not_a_directory()))
    );
    // syscall.ENOTDIR: a fixed text on Unix, the system's message for
    // ERROR_PATH_NOT_FOUND on Windows (never Rust's "(os error 3)" tail).
    let reason = not_a_directory();
    assert!(
        !reason.is_empty() && !reason.contains("os error"),
        "{reason}"
    );
    #[cfg(unix)]
    assert_eq!(reason, "not a directory");
    let _ = std::fs::remove_dir_all(&dir);
}

/// (*os.ProcessState).String(): every Linux signal by the name Go's
/// syscall table gives it, "signal N" past the table, the core-dump tail.
#[cfg(unix)]
#[test]
fn exit_text_names_signals_as_go_does() {
    use std::os::unix::process::ExitStatusExt;
    let status = std::process::ExitStatus::from_raw;
    assert_eq!(exit_text(status(1 << 8)), "exit status 1");
    assert_eq!(exit_text(status(255 << 8)), "exit status 255");
    assert_eq!(exit_text(status(9)), "signal: killed");
    assert_eq!(exit_text(status(15)), "signal: terminated");
    assert_eq!(exit_text(status(7)), "signal: bus error");
    assert_eq!(exit_text(status(10)), "signal: user defined signal 1");
    assert_eq!(exit_text(status(24)), "signal: CPU time limit exceeded");
    assert_eq!(exit_text(status(31)), "signal: bad system call");
    assert_eq!(exit_text(status(34)), "signal: signal 34");
    assert_eq!(
        exit_text(status(11 | 0x80)),
        "signal: segmentation fault (core dumped)"
    );
}

/// defaultRunCmd on an absolute path that is not there, as Go 1.27.5's
/// exec.Command(...).CombinedOutput() reports it: os.StartProcess's error
/// on Unix; on Windows lookExtensions' LookPath error without an extension
/// and the CreateProcess error (ERROR_FILE_NOT_FOUND's text) with ".exe".
#[test]
fn a_missing_program_reads_like_go() {
    let dir = scratch();
    let bin = dir.join("no-such-program");
    let run = |name: &std::path::Path| {
        let (_tx, inv) = invoke(
            name.to_str().expect("utf-8"),
            Vec::new(),
            &[],
            Duration::from_secs(10),
        );
        run_command(inv).1.expect("an error")
    };
    let text = run(&bin);
    let exe = run(&bin.with_extension("exe"));
    let _ = std::fs::remove_dir_all(&dir);
    if cfg!(windows) {
        assert_eq!(
            text,
            format!(
                "exec: {}: executable file not found in %PATH%",
                crate::social::go_quote(bin.to_str().unwrap())
            )
        );
        assert_eq!(
            exe,
            format!(
                "fork/exec {}: {}",
                bin.with_extension("exe").display(),
                os_text(&std::io::Error::from_raw_os_error(2))
            )
        );
    } else {
        assert_eq!(
            text,
            format!("fork/exec {}: no such file or directory", bin.display())
        );
    }
}

/// syscall.Signal.String() on the platform's table (zerrors_*.go).
#[test]
fn signals_have_go_names() {
    // The numbers every Unix shares.
    for (n, name) in [
        (1, "hangup"),
        (2, "interrupt"),
        (3, "quit"),
        (4, "illegal instruction"),
        (8, "floating point exception"),
        (9, "killed"),
        (11, "segmentation fault"),
        (13, "broken pipe"),
        (14, "alarm clock"),
        (15, "terminated"),
    ] {
        assert_eq!(signal_name(n), name, "{n}");
    }
    #[cfg(target_os = "linux")]
    for (n, name) in [
        (5, "trace/breakpoint trap"),
        (6, "aborted"),
        (7, "bus error"),
        (10, "user defined signal 1"),
        (12, "user defined signal 2"),
        (16, "stack fault"),
        (17, "child exited"),
        (24, "CPU time limit exceeded"),
        (25, "file size limit exceeded"),
        (31, "bad system call"),
    ] {
        assert_eq!(signal_name(n), name, "{n}");
    }
    #[cfg(target_os = "macos")]
    for (n, name) in [
        (6, "abort trap"),
        (10, "bus error"),
        (12, "bad system call"),
        (30, "user defined signal 1"),
        (31, "user defined signal 2"),
    ] {
        assert_eq!(signal_name(n), name, "{n}");
    }
    // Outside the table: "signal N".
    for n in [0, 32, 64, -1] {
        assert_eq!(signal_name(n), format!("signal {n}"));
    }
}

/// A killed `hf` (exec.CommandContext's cancel) reads "signal: killed".
/// Unix only: not run on Windows, where a process has no signals.
#[cfg(unix)]
#[test]
fn a_killed_child_reads_as_its_signal() {
    let mut child = std::process::Command::new("sleep")
        .arg("30")
        .spawn()
        .expect("sleep");
    child.kill().expect("kill");
    assert_eq!(exit_text(child.wait().expect("wait")), "signal: killed");
    let mut child = std::process::Command::new("sleep")
        .arg("30")
        .spawn()
        .expect("sleep");
    let status = std::process::Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .expect("kill");
    assert!(status.success());
    assert_eq!(exit_text(child.wait().expect("wait")), "signal: terminated");
}

/// `time.Duration(n) * time.Hour` (or `* time.Minute`) wraps in Go; the
/// interval and its "enabled" line are Go's for any value. Vectors from Go.
#[test]
fn the_interval_wraps_like_go_durations() {
    for (key, value, nanos, text) in [
        (
            "BACKUP_INTERVAL_HOURS",
            "2562047",
            9_223_369_200_000_000_000,
            "2562047h0m0s",
        ),
        (
            "BACKUP_INTERVAL_HOURS",
            "2562048",
            -9_223_371_273_709_551_616,
            "-2562047h34m33.709551616s",
        ),
        (
            "BACKUP_INTERVAL_HOURS",
            "5124096",
            1_526_290_448_384,
            "25m26.290448384s",
        ),
        ("BACKUP_INTERVAL_HOURS", "4611686018427387904", 0, "0s"),
        (
            "BACKUP_INTERVAL_HOURS",
            "9223372036854775807",
            -3_600_000_000_000,
            "-1h0m0s",
        ),
        (
            "BACKUP_INTERVAL_MINUTES",
            "153722867",
            9_223_372_020_000_000_000,
            "2562047h47m0s",
        ),
        (
            "BACKUP_INTERVAL_MINUTES",
            "153722868",
            -9_223_371_993_709_551_616,
            "-2562047h46m33.709551616s",
        ),
        (
            "BACKUP_INTERVAL_MINUTES",
            "307445735",
            26_290_448_384,
            "26.290448384s",
        ),
    ] {
        let cfg = Config::load(env_of(&[(key, value)])).expect("loads");
        assert_eq!(cfg.interval, nanos, "{key}={value}");
        assert_eq!(
            crate::duration::format_go_nanos(nanos),
            text,
            "{key}={value}"
        );
    }
    assert_eq!(
        crate::duration::format_go_nanos(i64::MIN),
        "-2562047h47m16.854775808s"
    );
}

/// An interval that is not positive: time.NewTicker panics after the first
/// cycle, logx.Go recovers it, and no further cycle runs.
#[tokio::test]
async fn a_non_positive_interval_ends_the_schedule_after_one_cycle() {
    for nanos in [0, -3_600_000_000_000] {
        let rig = rig_nanos(true, Duration::from_millis(20), nanos, |_| {
            (Vec::new(), None)
        });
        rig.backup.start();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(rig.calls(), 1, "{nanos}");
        assert_eq!(
            rig.lines().first().map(String::as_str),
            Some(if nanos == 0 {
                "enabled bucket=team/bucket interval=0s"
            } else {
                "enabled bucket=team/bucket interval=-1h0m0s"
            })
        );
        rig.backup.stop().await;
        assert_eq!(rig.calls(), 1);
    }
}
