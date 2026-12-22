//! services/backup_service*.go as it behaves on PostgreSQL, which is the
//! only database either server starts on.
//!
//! The Go service was written for a local SQLite file: it restored the
//! file from a Hugging Face bucket at boot and uploaded a snapshot of it
//! every cycle, with a daily rotation. None of that runs against
//! PostgreSQL. database.IsRemoteDatabase is true for every PostgreSQL DSN,
//! so the snapshot, its integrity check, the rotation and the prune are
//! skipped, the shutdown backup is skipped, and main.go never calls
//! Restore. **The backup service does not back up the database.**
//!
//! What is left, and what this module does:
//!
//! - without HF_TOKEN: one line, "disabled (HF_TOKEN not set)", nothing
//!   else ever;
//! - with HF_TOKEN: five minutes after start, then every
//!   BACKUP_INTERVAL_HOURS (default 1; BACKUP_INTERVAL_MINUTES ≥ 15 wins),
//!   one cycle that creates BACKUP_WORKDIR, says the database snapshot is
//!   skipped, and copies the uploads directory to the bucket with
//!   `hf sync <UPLOAD_DIR> hf://buckets/<HF_BUCKET>/latest/uploads`
//!   (never `--delete`; 60 minute limit; HF_TOKEN and
//!   HF_XET_HIGH_PERFORMANCE=1 added to the child's environment only);
//! - app_logs rows: info "backup cycle started" and "backup cycle
//!   complete" per cycle, error "backup step failed" (step, error) when the
//!   work directory cannot be made or `hf` fails;
//! - Stop ends the schedule, kills a running `hf` and waits for the cycle;
//!   Shutdown then only says why there is no final backup.
//!
//! There are no admin endpoints and no table of its own.

use crate::admin::applog::{AppLog, Level};
use std::collections::BTreeMap;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::watch;

/// BackupService.Start's delay before the first cycle.
const INITIAL_DELAY: Duration = Duration::from_secs(5 * 60);
/// hfSyncDir's limit for one `hf sync`.
const SYNC_TIMEOUT: Duration = Duration::from_secs(60 * 60);
/// config.defaultBackupDailyKeep (the daily rotation never runs on
/// PostgreSQL; the setting is still validated at boot).
const DEFAULT_DAILY_KEEP: i64 = 7;

/// config.BackupConfig, the parts PostgreSQL leaves in use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub enabled: bool,
    pub hf_token: String,
    pub hf_bucket: String,
    /// cfg.Backup.Interval: a time.Duration, in nanoseconds. Go computes it
    /// as `time.Duration(n) * time.Hour` (or `* time.Minute`), which wraps
    /// for a value of 2562048 hours or more, so it can come out small,
    /// zero or negative; this keeps Go's number.
    pub interval: i64,
    pub upload_dir: String,
    pub work_dir: String,
}

/// strconv.Atoi with its error text.
pub(crate) fn atoi(s: &str) -> Result<i64, String> {
    crate::media::limits::parse_int64(s)
        .map_err(|e| e.replacen("strconv.ParseInt", "strconv.Atoi", 1))
}

impl Config {
    /// config.Load's backup block, in its order: BACKUP_INTERVAL_HOURS and
    /// BACKUP_INTERVAL_MINUTES stop the boot when they are not integers
    /// (Err is the text after "failed to load config"); a bad
    /// BACKUP_DAILY_KEEP only warns.
    pub fn load(env: impl Fn(&str) -> Option<String>) -> Result<Config, String> {
        let or = |key: &str, fallback: &str| env(key).unwrap_or_else(|| fallback.to_string());
        let hours = atoi(&or("BACKUP_INTERVAL_HOURS", "1"))
            .map_err(|e| format!("invalid BACKUP_INTERVAL_HOURS: {e}"))?
            .max(1);
        const HOUR: i64 = 3_600_000_000_000;
        const MINUTE: i64 = 60_000_000_000;
        let mut interval = hours.wrapping_mul(HOUR);
        let minutes = or("BACKUP_INTERVAL_MINUTES", "");
        if !minutes.is_empty() {
            let m = atoi(&minutes).map_err(|e| format!("invalid BACKUP_INTERVAL_MINUTES: {e}"))?;
            if m >= 15 {
                interval = m.wrapping_mul(MINUTE);
            }
        }
        let keep = or("BACKUP_DAILY_KEEP", "");
        if !keep.is_empty() && !atoi(&keep).is_ok_and(|k| k > 0) {
            // slog.Warn before logx.Init (config.go:255).
            crate::logx::Rec::bare(
                crate::logx::Sev::Warn,
                "ignoring invalid BACKUP_DAILY_KEEP env value, using default",
            )
            .str("component", "config")
            .str("value", &keep)
            .raw("default", DEFAULT_DAILY_KEEP)
            .at("config.go:255")
            .log();
        }
        let hf_token = or("HF_TOKEN", "");
        Ok(Config {
            enabled: !hf_token.is_empty(),
            hf_token,
            hf_bucket: or("HF_BUCKET", "argeinfina/discord"),
            interval,
            upload_dir: or("UPLOAD_DIR", "./data/uploads"),
            work_dir: or("BACKUP_WORKDIR", "/tmp/hichat-backup"),
        })
    }
}

/// truncate(s, n): the first n bytes and "…". A cut inside a character
/// leaves bytes Go's log pipeline turns into U+FFFD.
fn truncate(s: &str, n: usize) -> String {
    if s.len() <= n {
        return s.to_string();
    }
    let mut end = n;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = s[..end].to_string();
    if end < n {
        out.push('\u{fffd}');
    }
    out.push('…');
    out
}

/// What the service reports, apart from doing the work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// backupLogger.Info: a process log line (never an app_logs row).
    Line(String),
    /// logInfo: an info row in app_logs.
    Info(&'static str, BTreeMap<String, String>),
    /// logError: an error event (the log line and its app_logs row).
    Error(&'static str, BTreeMap<String, String>),
}

type Sink = Arc<dyn Fn(Event) + Send + Sync>;

/// One subprocess to run: runCmd's arguments, the limit of its context and
/// the service's cancellation.
pub struct Invocation {
    /// Added to the server's own environment.
    pub env: Vec<(String, String)>,
    pub name: String,
    pub args: Vec<String>,
    pub timeout: Duration,
    pub cancelled: watch::Receiver<bool>,
}

/// cmd.CombinedOutput(): the output, and the error text if it failed.
type Runner = Arc<dyn Fn(Invocation) -> (Vec<u8>, Option<String>) + Send + Sync>;

/// (*os.ProcessState).String() for a failed exit, which is also the text
/// of the *exec.ExitError cmd.Run returns.
pub(crate) fn exit_text(status: std::process::ExitStatus) -> String {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            let name = signal_name(signal);
            let core = if status.core_dumped() {
                " (core dumped)"
            } else {
                ""
            };
            return format!("signal: {name}{core}");
        }
    }
    match status.code() {
        // Windows reports large codes in hexadecimal.
        Some(code) if cfg!(windows) && (code as u32) >= 1 << 16 => {
            format!("exit status {:#x}", code as u32)
        }
        Some(code) => format!("exit status {code}"),
        None => "exit status -1".into(),
    }
}

/// syscall.Signal.String(): the name from the platform's signal table
/// (zerrors_linux_*.go, the same on amd64 and arm64; zerrors_darwin_*.go),
/// "signal N" for a number the table does not name.
#[cfg_attr(not(unix), allow(dead_code))]
fn signal_name(signal: i32) -> String {
    #[cfg(target_os = "linux")]
    const SIGNALS: [&str; 32] = [
        "",
        "hangup",
        "interrupt",
        "quit",
        "illegal instruction",
        "trace/breakpoint trap",
        "aborted",
        "bus error",
        "floating point exception",
        "killed",
        "user defined signal 1",
        "segmentation fault",
        "user defined signal 2",
        "broken pipe",
        "alarm clock",
        "terminated",
        "stack fault",
        "child exited",
        "continued",
        "stopped (signal)",
        "stopped",
        "stopped (tty input)",
        "stopped (tty output)",
        "urgent I/O condition",
        "CPU time limit exceeded",
        "file size limit exceeded",
        "virtual timer expired",
        "profiling timer expired",
        "window changed",
        "I/O possible",
        "power failure",
        "bad system call",
    ];
    #[cfg(target_os = "macos")]
    const SIGNALS: [&str; 32] = [
        "",
        "hangup",
        "interrupt",
        "quit",
        "illegal instruction",
        "trace/BPT trap",
        "abort trap",
        "EMT trap",
        "floating point exception",
        "killed",
        "bus error",
        "segmentation fault",
        "bad system call",
        "broken pipe",
        "alarm clock",
        "terminated",
        "urgent I/O condition",
        "suspended (signal)",
        "suspended",
        "continued",
        "child exited",
        "stopped (tty input)",
        "stopped (tty output)",
        "I/O possible",
        "cputime limit exceeded",
        "filesize limit exceeded",
        "virtual timer expired",
        "profiling timer expired",
        "window size changes",
        "information request",
        "user defined signal 1",
        "user defined signal 2",
    ];
    // Any other system: the numbers every Unix shares.
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    const SIGNALS: [&str; 16] = [
        "",
        "hangup",
        "interrupt",
        "quit",
        "illegal instruction",
        "",
        "",
        "",
        "floating point exception",
        "killed",
        "",
        "segmentation fault",
        "",
        "broken pipe",
        "alarm clock",
        "terminated",
    ];
    match usize::try_from(signal).ok().and_then(|n| SIGNALS.get(n)) {
        Some(name) if !name.is_empty() => name.to_string(),
        _ => format!("signal {signal}"),
    }
}

/// exec.Command's program (exec.go Command): a bare name is looked up in
/// PATH; a path is used as it is, except that on Windows an absolute path
/// gets lookExtensions (kept when its extension is in PATHEXT, else looked
/// up with the extensions). The error is LookPath's.
pub(crate) fn command_path(name: &str) -> Result<std::path::PathBuf, String> {
    let not_found = || {
        let var = if cfg!(windows) { "%PATH%" } else { "$PATH" };
        format!(
            "exec: {}: executable file not found in {var}",
            crate::social::go_quote(name)
        )
    };
    let path = std::path::Path::new(name);
    let has_sep = name.contains('/') || (cfg!(windows) && name.contains('\\'));
    if !has_sep {
        return crate::music::metadata::look_path(name).ok_or_else(not_found);
    }
    if cfg!(windows) && path.is_absolute() {
        let pathext = std::env::var("PATHEXT").unwrap_or_else(|_| ".com;.exe;.bat;.cmd".into());
        if let Some(ext) = path.extension().and_then(|e| e.to_str())
            && pathext
                .split(';')
                .any(|e| e.len() > 1 && e[1..].eq_ignore_ascii_case(ext))
        {
            return Ok(path.to_path_buf());
        }
        return crate::music::metadata::look_path(name).ok_or_else(not_found);
    }
    Ok(path.to_path_buf())
}

/// defaultRunCmd: exec.CommandContext(ctx, name, args...) with the given
/// environment, stdout and stderr into one buffer. The child is killed when
/// the service stops or the limit passes, as CommandContext does.
fn run_command(inv: Invocation) -> (Vec<u8>, Option<String>) {
    let bin = match command_path(&inv.name) {
        Ok(bin) => bin,
        Err(e) => return (Vec::new(), Some(e)),
    };
    let fork_err = |e: std::io::Error| {
        (
            Vec::new(),
            Some(format!("fork/exec {}: {}", bin.display(), os_text(&e))),
        )
    };
    // One pipe for both streams keeps their order, as a shared buffer does.
    let (mut reader, writer) = match std::io::pipe() {
        Ok(pair) => pair,
        Err(e) => return fork_err(e),
    };
    let writer2 = match writer.try_clone() {
        Ok(w) => w,
        Err(e) => return fork_err(e),
    };
    let mut command = Command::new(&bin);
    command
        .args(&inv.args)
        .envs(inv.env.iter().map(|(k, v)| (k, v)))
        .stdin(Stdio::null())
        .stdout(writer)
        .stderr(writer2);
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(e) => return fork_err(e),
    };
    // The command still holds the write ends; the reader ends only once
    // they are gone.
    drop(command);
    let output = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = reader.read_to_end(&mut buf);
        buf
    });
    let deadline = Instant::now() + inv.timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                if *inv.cancelled.borrow() || Instant::now() >= deadline {
                    let _ = child.kill();
                    break child.wait().ok();
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(_) => break None,
        }
    };
    let out = output.join().unwrap_or_default();
    let err = match status {
        Some(status) if status.success() => None,
        Some(status) => Some(exit_text(status)),
        None => Some("wait: no child process".into()),
    };
    (out, err)
}

/// A system error's own text, as Go prints an errno.
pub(crate) fn os_text(e: &std::io::Error) -> String {
    let text = e.to_string();
    let text = match text.rfind(" (os error ") {
        Some(i) => text[..i].to_string(),
        None => text,
    };
    if cfg!(unix) {
        // strerror capitalises; Go's table does not.
        let mut chars = text.chars();
        return match chars.next() {
            Some(first) => first.to_lowercase().chain(chars).collect(),
            None => text,
        };
    }
    text
}

/// syscall.ENOTDIR's text. On Windows Go defines it as
/// ERROR_PATH_NOT_FOUND, so the text is the system's own message for that
/// code (in the system's language, on both servers).
fn not_a_directory() -> String {
    if cfg!(windows) {
        os_text(&std::io::Error::from_raw_os_error(3))
    } else {
        "not a directory".into()
    }
}

/// os.MkdirAll(path, mode) with the *PathError text Go gives: the
/// directory that could not be made, then the system's reason.
pub(crate) fn mkdir_all(path: &Path, mode: u32) -> Result<(), String> {
    match std::fs::metadata(path) {
        Ok(meta) if meta.is_dir() => return Ok(()),
        Ok(_) => {
            return Err(format!("mkdir {}: {}", path.display(), not_a_directory()));
        }
        Err(_) => {}
    }
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
        && parent != path
    {
        mkdir_all(parent, mode)?;
    }
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(mode);
    }
    #[cfg(not(unix))]
    let _ = mode;
    match builder.create(path) {
        Ok(()) => Ok(()),
        // Someone else made it meanwhile.
        Err(_) if path.is_dir() => Ok(()),
        Err(e) => Err(format!("mkdir {}: {}", path.display(), os_text(&e))),
    }
}

/// Resolves once the service is stopping.
async fn stopped(stop: &mut watch::Receiver<bool>) {
    let _ = stop.wait_for(|s| *s).await;
}

struct Inner {
    cfg: Config,
    sink: Sink,
    runner: Runner,
    initial_delay: Duration,
    cancel: watch::Sender<bool>,
    /// lifecycleMu's flags.
    state: Mutex<State>,
    /// The periodic task, joined by Stop.
    task: tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// backupMu: one cycle at a time.
    cycle: tokio::sync::Mutex<()>,
}

#[derive(Default)]
struct State {
    stopping: bool,
    periodic_started: bool,
}

/// BackupService.
#[derive(Clone)]
pub struct Backup {
    inner: Arc<Inner>,
}

impl Backup {
    /// NewBackupService.
    pub fn new(cfg: Config, app_log: AppLog) -> Backup {
        let sink: Sink = Arc::new(move |event| match event {
            Event::Line(line) => crate::logx::line(crate::logx::Sev::Info, "service.backup", &line),
            // AppLogService.Log with context.Background().
            Event::Info(message, meta) => {
                app_log.log(Level::Info, "general", None, None, message, &meta, "")
            }
            // logx.EmitAppEvent(…, backupLogger, "error", "general", …).
            Event::Error(message, meta) => {
                let meta: Vec<(&str, &str)> =
                    meta.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
                crate::logx::app_event(
                    "service.backup",
                    Level::Error,
                    "general",
                    None,
                    message,
                    &meta,
                );
            }
        });
        Backup::with(cfg, sink, Arc::new(run_command), INITIAL_DELAY)
    }

    fn with(cfg: Config, sink: Sink, runner: Runner, initial_delay: Duration) -> Backup {
        Backup {
            inner: Arc::new(Inner {
                cfg,
                sink,
                runner,
                initial_delay,
                cancel: watch::channel(false).0,
                state: Mutex::new(State::default()),
                task: tokio::sync::Mutex::new(None),
                cycle: tokio::sync::Mutex::new(()),
            }),
        }
    }

    fn line(&self, text: String) {
        (self.inner.sink)(Event::Line(text));
    }

    fn cancelled(&self) -> bool {
        *self.inner.cancel.borrow()
    }

    /// Start: the first cycle after the initial delay, then one per
    /// interval. Nothing when the service is disabled, already started or
    /// stopped.
    pub fn start(&self) {
        let cfg = &self.inner.cfg;
        if !cfg.enabled {
            self.line("disabled (HF_TOKEN not set)".into());
            return;
        }
        {
            let mut state = self.inner.state.lock().unwrap_or_else(|p| p.into_inner());
            if state.stopping || state.periodic_started {
                return;
            }
            state.periodic_started = true;
        }
        self.line(format!(
            "enabled bucket={} interval={}",
            cfg.hf_bucket,
            crate::duration::format_go_nanos(cfg.interval)
        ));
        let this = self.clone();
        let handle = tokio::spawn(async move {
            let mut stop = this.inner.cancel.subscribe();
            tokio::select! {
                _ = tokio::time::sleep(this.inner.initial_delay) => {}
                _ = stopped(&mut stop) => return,
            }
            this.run_cycle().await;
            // time.NewTicker panics on an interval that is not positive;
            // logx.Go recovers it with an error record and the periodic
            // goroutine ends after its first cycle. (Go's record carries the
            // goroutine's stack, which has no Rust equivalent.)
            let Ok(period) = u64::try_from(this.inner.cfg.interval) else {
                return this.ticker_panic();
            };
            if period == 0 {
                return this.ticker_panic();
            }
            let period = Duration::from_nanos(period);
            let mut ticker = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
            // time.Ticker keeps one missed tick and stays on its schedule.
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    _ = stopped(&mut stop) => return,
                    _ = ticker.tick() => this.run_cycle().await,
                }
            }
        });
        // Nothing else can hold the lock before Start returns.
        if let Ok(mut task) = self.inner.task.try_lock() {
            *task = Some(handle);
        }
    }

    /// logx.Run's record for the recovered `non-positive interval for
    /// NewTicker` panic.
    fn ticker_panic(&self) {
        crate::logx::Rec::error("backup.periodic", "goroutine panic recovered")
            .str("panic_type", "*errors.errorString")
            .str("stack", "")
            .log();
    }

    /// Stop: no further cycles, a running `hf` is killed, and the cycle in
    /// progress is waited for. Repeated and concurrent calls all return
    /// after it has ended.
    pub async fn stop(&self) {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .stopping = true;
        self.inner.cancel.send_replace(true);
        let mut task = self.inner.task.lock().await;
        if let Some(handle) = task.take() {
            let _ = handle.await;
        }
    }

    /// Shutdown: Stop, then the reason no final backup is made. (Go's final
    /// cycle snapshots a local database file; a PostgreSQL DSN is "remote".)
    pub async fn shutdown(&self) {
        self.stop().await;
        if !self.inner.cfg.enabled {
            self.line("shutdown backup skipped: disabled (HF_TOKEN not set)".into());
            return;
        }
        self.line("shutdown backup skipped: remote DSN, already persistent".into());
    }

    /// logError("backup step failed", …).
    fn fail(&self, step: &str, err: &str) {
        let error = truncate(&crate::redact::redact_secrets(err), 512);
        let meta = BTreeMap::from([
            ("step".to_string(), step.to_string()),
            ("error".into(), error),
        ]);
        (self.inner.sink)(Event::Error("backup step failed", meta));
    }

    /// runBackupContext(ctx, false) for a remote database.
    async fn run_cycle(&self) {
        if self.cancelled() {
            return;
        }
        let _one = self.inner.cycle.lock().await;
        if self.cancelled() {
            return;
        }
        let cfg = &self.inner.cfg;
        let started = Instant::now();
        self.line("cycle start db_only=false".into());
        let meta = BTreeMap::from([("db_only".to_string(), "false".to_string())]);
        (self.inner.sink)(Event::Info("backup cycle started", meta));

        if let Err(e) = mkdir_all(Path::new(&cfg.work_dir), 0o750) {
            self.fail("workdir mkdir", &e);
            return;
        }
        // Go passes database.RedactDSN(DBPath) as the "dsn" attribute, and
        // its log pipeline replaces the value of every attribute with that
        // name (pkg.IsSecretLogKey), so what is printed is always "***".
        self.line("db snapshot skipped: remote DSN, upstream is already persistent dsn=***".into());
        if !self.cancelled() {
            let uploads_started = Instant::now();
            match self.hf_sync_dir(&cfg.upload_dir, "uploads").await {
                Err(e) => self.fail("hf sync uploads", &e),
                Ok(()) => self.line(format!(
                    "uploads sync ok duration={}",
                    crate::duration::format_go(uploads_started.elapsed())
                )),
            }
        }
        let total = started.elapsed();
        self.line(format!(
            "cycle complete duration={}",
            crate::duration::format_go(total)
        ));
        let meta = BTreeMap::from([
            (
                "duration_seconds".to_string(),
                format!("{:.0}", total.as_secs_f64()),
            ),
            ("bucket".into(), cfg.hf_bucket.clone()),
            ("db_only".into(), "false".into()),
        ]);
        (self.inner.sink)(Event::Info("backup cycle complete", meta));
    }

    /// hfSyncDir: a copy that never deletes. A missing source is not an
    /// error (a fresh install has no uploads yet).
    async fn hf_sync_dir(&self, src: &str, dest_subpath: &str) -> Result<(), String> {
        if self.cancelled() {
            return Err("context canceled".into());
        }
        if tokio::fs::metadata(src).await.is_err() {
            self.line(format!("source dir missing, skipping src_dir={src}"));
            return Ok(());
        }
        let cfg = &self.inner.cfg;
        let dest = format!("hf://buckets/{}/latest/{dest_subpath}", cfg.hf_bucket);
        let invocation = Invocation {
            // hfEnv: the token only for this child.
            env: vec![
                ("HF_TOKEN".into(), cfg.hf_token.clone()),
                ("HF_XET_HIGH_PERFORMANCE".into(), "1".into()),
            ],
            name: "hf".into(),
            args: vec!["sync".into(), src.to_string(), dest],
            timeout: SYNC_TIMEOUT,
            cancelled: self.inner.cancel.subscribe(),
        };
        let runner = self.inner.runner.clone();
        let (out, err) = tokio::task::spawn_blocking(move || runner(invocation))
            .await
            .unwrap_or_else(|e| (Vec::new(), Some(e.to_string())));
        match err {
            None => Ok(()),
            Some(err) => Err(format!(
                "hf sync: {err} (output: {})",
                truncate(&String::from_utf8_lossy(&out), 1024)
            )),
        }
    }
}

#[cfg(test)]
mod tests;
