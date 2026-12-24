//! The temporary network diagnostics of a Hugging Face Space
//! (server/music_network_probe.go): once per process, in the background, a
//! fixed Python script asks fixed targets and its answer becomes boot log
//! records. Never a request endpoint and nothing waits for it. Go's note
//! holds here too: remove it together with the call in `log_deps`.

use crate::logx::Rec;
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, Instant};

/// server/music_network_probe.py; a test holds the two equal.
const SCRIPT: &str = include_str!("network_probe.py");
const PYTHON: &str = "/usr/bin/python3";
const TIMEOUT: Duration = Duration::from_secs(25);
/// cmd.WaitDelay.
const WAIT_DELAY: Duration = Duration::from_millis(500);
const OUTPUT_BYTES: usize = 16 << 10;

/// musicProbeOutput: a write that does not fit is refused whole.
#[derive(Default)]
struct Output {
    buf: Vec<u8>,
    overflow: bool,
}

impl Output {
    fn write(&mut self, p: &[u8]) -> bool {
        if p.len() > OUTPUT_BYTES - self.buf.len() {
            self.overflow = true;
            return false;
        }
        self.buf.extend(p);
        true
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Report {
    inventory: Inventory,
    probes: Vec<Probe>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Inventory {
    python: String,
    openssl: String,
    yt_dlp: String,
    handlers: Vec<String>,
    packages: HashMap<String, String>,
    proxy_present: bool,
}

#[derive(Clone, Default, Deserialize)]
#[serde(default)]
struct Probe {
    target: String,
    family: String,
    outcome: String,
    exit_code: i64,
    http_code: i64,
    dns_ms: f64,
    tcp_ms: f64,
    tls_ms: f64,
    total_ms: f64,
}

impl Probe {
    fn valid(&self) -> bool {
        matches!(self.target.as_str(), "youtube" | "google" | "huggingface")
            && matches!(self.family.as_str(), "default" | "ipv4")
            && matches!(
                self.outcome.as_str(),
                "complete" | "timeout" | "unavailable"
            )
            && (0..=255).contains(&self.exit_code)
            && (0..=599).contains(&self.http_code)
            && [self.dns_ms, self.tcp_ms, self.tls_ms, self.total_ms]
                .iter()
                .all(|ms| (0.0..=30000.0).contains(ms))
    }
}

/// startMusicNetworkProbe: only in a Space (isHFSpace).
pub(super) fn start() {
    static STARTED: Once = Once::new();
    let set = |key| std::env::var_os(key).is_some_and(|v| !v.is_empty());
    if set("SPACE_ID") || set("SDK_SPACE") {
        STARTED.call_once(|| {
            let _ = std::thread::Builder::new()
                .name("music-probe".into())
                .spawn(|| {
                    records(run(Command::new(PYTHON), TIMEOUT))
                        .into_iter()
                        .for_each(Rec::log)
                });
        });
    }
}

/// Why a run has no output to read.
#[derive(Debug, PartialEq, Eq)]
struct Incomplete {
    deadline: bool,
    output_limit: bool,
}

/// cmd.Run with the script on stdin, stderr discarded.
fn run(mut cmd: Command, timeout: Duration) -> Result<Vec<u8>, Incomplete> {
    let failed = |deadline, output_limit| {
        Err(Incomplete {
            deadline,
            output_limit,
        })
    };
    let end = Instant::now() + timeout;
    let child = cmd
        .arg("-")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    let Ok(mut child) = child else {
        return failed(false, false);
    };
    let (mut stdin, mut stdout) = match (child.stdin.take(), child.stdout.take()) {
        (Some(i), Some(o)) => (i, o),
        _ => return failed(false, false),
    };
    std::thread::spawn(move || {
        // The checkout may have given the file CRLF line ends.
        let _ = stdin.write_all(SCRIPT.replace('\r', "").as_bytes());
    });
    let output = Arc::new(Mutex::new(Output::default()));
    let (tx, rx) = channel::<()>();
    let into = output.clone();
    std::thread::spawn(move || {
        let mut chunk = [0u8; 32 << 10];
        while let Ok(n @ 1..) = stdout.read(&mut chunk) {
            let mut out = into.lock().unwrap_or_else(|e| e.into_inner());
            if !out.write(&chunk[..n]) {
                break;
            }
        }
        drop(tx);
    });
    let mut late = false;
    let ok = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) if Instant::now() >= end => {
                late = true;
                let _ = child.kill();
                let _ = child.wait();
                break false;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(_) => break false,
        }
    };
    // What a child of the script still holds open is not waited for.
    let drained = rx.recv_timeout(WAIT_DELAY) == Err(RecvTimeoutError::Disconnected);
    let mut out = output.lock().unwrap_or_else(|e| e.into_inner());
    if !ok || !drained || out.overflow {
        return failed(late || Instant::now() >= end, out.overflow);
    }
    Ok(std::mem::take(&mut out.buf))
}

/// musicProbeSafeVersion.
fn safe_version(value: &str) -> &str {
    let safe = |b: u8| b.is_ascii_alphanumeric() || b".+_ ()/-".contains(&b);
    if (1..=96).contains(&value.len()) && value.bytes().all(safe) {
        value
    } else {
        "unavailable"
    }
}

/// runMusicNetworkProbe's records.
fn records(run: Result<Vec<u8>, Incomplete>) -> Vec<Rec> {
    let out = match run {
        Ok(out) => out,
        Err(e) => {
            return vec![
                Rec::warn("boot", "temporary music network probe incomplete")
                    .raw("deadline", e.deadline)
                    .raw("output_limit", e.output_limit),
            ];
        }
    };
    let Ok(report) = serde_json::from_slice::<Report>(&out) else {
        let text = "temporary music network probe invalid output";
        return vec![Rec::warn("boot", text)];
    };
    let mut inventory = report.inventory;
    inventory.handlers.retain(|h| {
        matches!(
            h.as_str(),
            "Urllib" | "Requests" | "CurlCFFI" | "Websockets"
        )
    });
    let mut recs = vec![
        Rec::info("boot", "temporary music network inventory")
            .str("python", safe_version(&inventory.python))
            .str("openssl", safe_version(&inventory.openssl))
            .str("yt_dlp", safe_version(&inventory.yt_dlp))
            .list("handlers", &inventory.handlers)
            .raw("proxy_present", inventory.proxy_present),
    ];
    for name in ["requests", "urllib3", "curl_cffi", "certifi"] {
        let version = inventory.packages.get(name).map_or("", String::as_str);
        recs.push(
            Rec::info("boot", "temporary music network package")
                .str("package", name)
                .str("version", safe_version(version)),
        );
    }
    let mut seen = HashSet::new();
    for p in report.probes.iter().filter(|p| p.valid()) {
        if !seen.insert((&p.target, &p.family)) {
            continue;
        }
        recs.push(
            Rec::info("boot", "temporary music network probe")
                .str("target", &p.target)
                .str("family", &p.family)
                .str("outcome", &p.outcome)
                .raw("exit_code", p.exit_code)
                .raw("http_code", p.http_code)
                .raw("dns_ms", super::go_float(p.dns_ms))
                .raw("tcp_ms", super::go_float(p.tcp_ms))
                .raw("tls_ms", super::go_float(p.tls_ms))
                .raw("total_ms", super::go_float(p.total_ms)),
        );
    }
    recs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_script_is_gos() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../server/music_network_probe.py"
        );
        // Not in the image's build context.
        let Ok(go) = std::fs::read_to_string(path) else {
            return;
        };
        assert_eq!(SCRIPT.replace('\r', ""), go.replace('\r', ""));
    }

    // TestMusicProbeOutputBound.
    #[test]
    fn output_is_bounded() {
        let mut out = Output::default();
        assert!(out.write(&vec![b'x'; OUTPUT_BYTES]) && !out.overflow);
        assert!(!out.write(b"x") && out.overflow);
        assert_eq!(out.buf.len(), OUTPUT_BYTES);
    }

    // TestMusicProbeRejectsUnsafeFields.
    #[test]
    fn unsafe_fields_are_refused() {
        let long = "x".repeat(97);
        for v in ["https://host/?token=secret", "version\nforged", &long, ""] {
            assert_eq!(safe_version(v), "unavailable", "{v:?}");
        }
        assert_eq!(
            safe_version("OpenSSL 3.0.16 11 Feb 2025"),
            "OpenSSL 3.0.16 11 Feb 2025"
        );
        let valid = Probe {
            target: "youtube".into(),
            family: "ipv4".into(),
            outcome: "complete".into(),
            http_code: 204,
            tls_ms: 42.0,
            ..Probe::default()
        };
        assert!(valid.valid());
        let changes: [fn(&mut Probe); 9] = [
            |p| p.target = "https://secret.invalid".into(),
            |p| p.family = "environment".into(),
            |p| p.outcome = "raw error token=secret".into(),
            |p| p.tls_ms = f64::INFINITY,
            |p| p.total_ms = f64::NAN,
            |p| p.tcp_ms = -1.0,
            |p| p.dns_ms = 30000.5,
            |p| p.exit_code = 256,
            |p| p.http_code = 600,
        ];
        for (i, change) in changes.iter().enumerate() {
            let mut p = valid.clone();
            change(&mut p);
            assert!(!p.valid(), "change {i}");
        }
    }

    #[test]
    fn only_checked_fields_reach_the_log() {
        let texts = |run| -> Vec<String> { records(run).iter().map(Rec::shown).collect() };
        let e = Incomplete {
            deadline: true,
            output_limit: false,
        };
        assert_eq!(
            texts(Err(e)),
            ["temporary music network probe incomplete deadline=true output_limit=false"]
        );
        assert_eq!(
            texts(Ok(b"{".to_vec())),
            ["temporary music network probe invalid output"]
        );
        let report = br#"{"inventory":{"python":"3.12.1","openssl":"a\nb","yt_dlp":"2025.1",
            "handlers":["Urllib","token=x","CurlCFFI"],"packages":{"requests":"2.32"},"proxy_present":true},
            "probes":[
            {"target":"google","family":"default","outcome":"complete","http_code":204,"dns_ms":1.5,"total_ms":30},
            {"target":"google","family":"default","outcome":"timeout"},
            {"target":"evil","family":"default","outcome":"complete"}]}"#;
        assert_eq!(
            texts(Ok(report.to_vec())),
            [
                "temporary music network inventory python=3.12.1 openssl=unavailable yt_dlp=2025.1 handlers=[Urllib CurlCFFI] proxy_present=true",
                "temporary music network package package=requests version=2.32",
                "temporary music network package package=urllib3 version=unavailable",
                "temporary music network package package=curl_cffi version=unavailable",
                "temporary music network package package=certifi version=unavailable",
                "temporary music network probe target=google family=default outcome=complete exit_code=0 http_code=204 dns_ms=1.5 tcp_ms=0 tls_ms=0 total_ms=30",
            ]
        );
    }

    // A stand-in for Python: the script itself asks the network.
    #[cfg(unix)]
    #[test]
    fn runs_end_like_gos_command() {
        let sh = |script: &str, timeout| {
            let mut cmd = Command::new("/bin/sh");
            // "-" becomes $0.
            cmd.arg("-c").arg(script);
            run(cmd, Duration::from_millis(timeout))
        };
        let failed = |deadline, output_limit| {
            Err(Incomplete {
                deadline,
                output_limit,
            })
        };
        // The script arrives whole, without carriage returns.
        let want = SCRIPT.replace('\r', "").len().to_string();
        let got = sh("wc -c | tr -d ' \\n'", 5000).unwrap();
        assert_eq!(String::from_utf8(got).unwrap(), want);
        assert_eq!(sh("exit 3", 5000), failed(false, false));
        assert_eq!(sh("head -c 20000 /dev/zero", 5000), failed(false, true));
        assert_eq!(sh("exec sleep 30", 200), failed(true, false));
        assert_eq!(sh("echo x; sleep 3 &", 5000), failed(false, false));
        let none = run(Command::new("/no/such/python3"), Duration::from_secs(1));
        assert_eq!(none, failed(false, false));
    }
}
