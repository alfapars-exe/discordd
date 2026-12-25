//! The remote yt-dlp executor's server side (music_worker_bridge.go and
//! musicworker/{api,broker}.go), on with `HICHAT_MUSIC_WORKER_TOKEN`.
//!
//! Three programs take part. This server admits one worker over an
//! authenticated WebSocket and hands it jobs ([`broker`]). For a play, a
//! search or a lookup it starts `hichat-media-exec` where it would start
//! yt-dlp, with the same arguments; that helper sends the job to `POST /run`
//! on a private Unix socket ([`private`]) and copies the result to its
//! stdout. `hichat-music-worker`, on another machine, runs the real yt-dlp;
//! the cookies are there and never reach this process. Both helpers are the
//! Go programs of `server/cmd`: their wire formats are this module's
//! contract.

mod broker;
mod private;
#[cfg(test)]
mod tests;

pub use broker::Broker;

use super::ctx::CancelToken;
use super::metadata::look_path;
use crate::gojson::{self, Kind};
use crate::routes::{Gate, Route};
use crate::web::{App, Ctx, Handler, HandlerFuture, finish_unread};
use axum::body::Body;
use axum::http::{Response, StatusCode};
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};

pub const CONTROL_PATH: &str = "/api/internal/music-worker/control";
pub const JOB_PATH: &str = "/api/internal/music-worker/job";
/// The program that stands in for yt-dlp while the bridge is up.
pub const EXECUTOR: &str = "hichat-media-exec";
const TOKEN_ENV: &str = "HICHAT_MUSIC_WORKER_TOKEN";
const SOCKET_ENV: &str = "HICHAT_MUSIC_EXECUTOR_SOCKET";
const MAX_METADATA_BYTES: usize = 4 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Operation {
    Metadata,
    Search,
    Audio,
}

/// Request: the complete worker instruction set.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Request {
    operation: Operation,
    input: String,
    seek_seconds: i64,
}

impl Request {
    /// ExecutorHandler's decoding (DisallowUnknownFields, one document) and
    /// Request.validate; None is "invalid_request".
    fn parse(body: &[u8]) -> Option<Request> {
        let spec = [
            ("operation", Kind::Str),
            ("input", Kind::Str),
            ("seek_seconds", Kind::Int),
        ];
        let (fields, ok) = gojson::decode_single(body, &spec, true);
        if !ok {
            return None;
        }
        let operation = match fields[0].string().as_str() {
            "metadata" => Operation::Metadata,
            "search" => Operation::Search,
            "audio" => Operation::Audio,
            _ => return None,
        };
        let input = fields[1].string();
        let seek_seconds = fields[2].int().unwrap_or(0);
        if input.trim().is_empty()
            || input.len() > 4096
            || input.contains(['\0', '\r', '\n'])
            || !(0..=7 * 24 * 60 * 60).contains(&seek_seconds)
            || (operation != Operation::Audio && seek_seconds != 0)
        {
            return None;
        }
        Some(Request {
            operation,
            input,
            seek_seconds,
        })
    }

    /// json.Marshal.
    fn to_json(&self) -> String {
        let operation = match self.operation {
            Operation::Metadata => "metadata",
            Operation::Search => "search",
            Operation::Audio => "audio",
        };
        let input = crate::goresp::json_string(&self.input);
        let seek = match self.seek_seconds {
            0 => String::new(),
            n => format!(",\"seek_seconds\":{n}"),
        };
        format!("{{\"operation\":\"{operation}\",\"input\":{input}{seek}}}")
    }
}

/// safeCode: only these reach the executor; provider output never does.
fn safe_code(code: &str) -> &'static str {
    const CODES: [&str; 15] = [
        "forbidden",
        "bot_check",
        "unavailable",
        "age_restricted",
        "geo_blocked",
        "rate_limited",
        "network",
        "stalled",
        "tool_missing",
        "unknown",
        "offline",
        "busy",
        "canceled",
        "invalid_request",
        "output_limit",
    ];
    CODES.into_iter().find(|c| *c == code).unwrap_or("unknown")
}

// ---------------------------------------------------------------- the public routes

const fn route(pattern: &'static str, handler: &'static str) -> Route {
    Route {
        method: "GET",
        pattern,
        gate: Gate::Public,
        rate_limit: None,
        handler,
        golden: false,
    }
}

/// startMusicWorkerBridge's registrations: on the mux only with a broker.
/// Both handlers check the worker's token themselves.
pub static ROUTES: &[Route] = &[
    route(CONTROL_PATH, "Broker.ControlHandler"),
    route(JOB_PATH, "Broker.JobHandler"),
];

pub fn register(map: &mut HashMap<&'static str, Handler>) {
    map.insert("Broker.ControlHandler", control);
    map.insert("Broker.JobHandler", job);
}

fn control(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move { answer(&app, ctx, Broker::control).await })
}

fn job(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move { answer(&app, ctx, Broker::job).await })
}

type Endpoint = fn(&Arc<Broker>, &mut axum::extract::Request) -> Response<Body>;

async fn answer(app: &App, ctx: Ctx, endpoint: Endpoint) -> Response<Body> {
    let mut request = ctx.request;
    let res = match &app.music.worker {
        Some(broker) => endpoint(broker, &mut request),
        // Not reached: without a broker the routes are not on the mux.
        None => crate::goresp::http_error(StatusCode::NOT_FOUND, "404 page not found"),
    };
    if res.status() == StatusCode::SWITCHING_PROTOCOLS {
        return res;
    }
    finish_unread(&mut request, res).await
}

// ---------------------------------------------------------------- the bridge

/// The private socket while the bridge is up. Go keeps it in the process's
/// own environment; here it is given to the children that need it.
static SOCKET: Mutex<Option<PathBuf>> = Mutex::new(None);

fn socket() -> std::sync::MutexGuard<'static, Option<PathBuf>> {
    SOCKET.lock().unwrap_or_else(|e| e.into_inner())
}

/// What stands for yt-dlp in this process (ytDlpPath's choice).
pub fn ytdlp_name() -> &'static str {
    if socket().is_some() {
        EXECUTOR
    } else {
        "yt-dlp"
    }
}

/// The child's `HICHAT_MUSIC_EXECUTOR_SOCKET`: the bridge's, never one this
/// process was started with.
pub fn pass_socket(cmd: &mut Command) {
    match &*socket() {
        Some(path) => cmd.env(SOCKET_ENV, path),
        None => cmd.env_remove(SOCKET_ENV),
    };
}

/// os.Getenv(HICHAT_MUSIC_WORKER_TOKEN) when it is set to something.
fn token_from_env() -> Option<Vec<u8>> {
    std::env::var_os(TOKEN_ENV)
        .map(|v| v.into_encoded_bytes())
        .filter(|v| !v.is_empty())
}

/// The broker of a usable token. An unusable one ends the start in
/// [`Bridge::start`], where Go looks at it.
pub fn broker_from_env() -> Option<Arc<Broker>> {
    Broker::new(token_from_env()?).map(Arc::new)
}

/// musicWorkerBridge.
pub struct Bridge {
    broker: Arc<Broker>,
    dir: PathBuf,
    /// server.Close.
    stop: CancelToken,
}

impl Bridge {
    /// startMusicWorkerBridge: None without a token. The text of an error is
    /// logged by logx.Fatal.
    pub fn start(broker: Option<&Arc<Broker>>) -> Result<Option<Bridge>, &'static str> {
        if token_from_env().is_none() {
            return Ok(None);
        }
        if look_path(EXECUTOR).is_none() {
            return Err("music worker enabled but hichat-media-exec is missing");
        }
        let broker = broker.ok_or("invalid music worker configuration")?;
        let bridge = Bridge::open(broker.clone())?;
        *socket() = Some(bridge.dir.join("executor.sock"));
        crate::logx::Rec::info("boot", "remote music executor enabled").log();
        Ok(Some(bridge))
    }

    /// The private directory (0700) and socket (0600), served.
    fn open(broker: Arc<Broker>) -> Result<Bridge, &'static str> {
        let dir =
            private::make_dir().map_err(|_| "cannot create private music executor directory")?;
        let bridge = Bridge {
            broker,
            dir,
            stop: CancelToken::default(),
        };
        let path = bridge.dir.join("executor.sock");
        match private::listen(&path) {
            Ok(listener) => {
                tokio::spawn(listener.serve(bridge.broker.clone(), bridge.stop.clone()));
                Ok(bridge)
            }
            Err(e) => {
                bridge.close();
                Err(match e {
                    private::ListenError::Listen => {
                        "cannot listen on private music executor socket"
                    }
                    #[cfg(unix)]
                    private::ListenError::Restrict => {
                        "cannot restrict music executor socket permissions"
                    }
                })
            }
        }
    }

    /// Close; a second call finds nothing left to do.
    pub fn close(&self) {
        self.broker.close();
        self.stop.cancel();
        let mut current = socket();
        if current.as_deref().and_then(|p| p.parent()) == Some(self.dir.as_path()) {
            *current = None;
        }
        drop(current);
        private::wake(&self.dir.join("executor.sock"));
        // `dir` was made by `make_dir` above, never supplied by anyone.
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}
