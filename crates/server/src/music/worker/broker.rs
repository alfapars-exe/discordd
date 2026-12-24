//! musicworker/broker.go: one worker, and at most one audio and one
//! metadata or search job.

use super::super::ctx::CancelToken;
use super::super::lk::ws::{BINARY, Conn, ServerRead, TEXT, Writer, accept_key};
use super::{MAX_METADATA_BYTES, Operation, Request, safe_code};
use crate::auth::handlers::query_get;
use crate::auth::repo::random_hex;
use crate::gojson::{self, Kind};
use crate::goresp::http_error;
use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, Method, Response, StatusCode, header};
use hyper::upgrade::OnUpgrade;
use std::collections::HashMap;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::task::{Context, Poll};
use std::time::Duration;
use subtle::ConstantTimeEq;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::{Notify, mpsc};
use tokio::time::{Instant, interval_at};

const FRAME_BYTES: i64 = 64 << 10;
pub(super) const CONTROL_BYTES: usize = 16 << 10;
const SESSION_HEADER: &str = "x-music-worker-session";
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(15);
const HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(45);
pub(super) const ATTACH_TIMEOUT: Duration = Duration::from_secs(10);
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const JOB_KEEPALIVE: &[u8] = br#"{"type":"keepalive"}"#;

/// jobEvent.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Event {
    Data(Vec<u8>),
    /// The end: "" for success, else a safe code.
    End(&'static str),
}

/// brokerSession.
struct Session {
    id: String,
    /// Set once the upgrade is through.
    conn: OnceLock<Writer>,
    stop: CancelToken,
}

impl Session {
    /// brokerSession.stop.
    fn stop(&self) {
        self.stop.cancel();
        if let Some(conn) = self.conn.get() {
            conn.kill();
        }
    }

    /// brokerSession.send. Not to be dropped halfway: that would cut a frame.
    async fn send(&self, message: String) -> Result<(), String> {
        let conn = self.conn.get().ok_or("not connected")?;
        // json.Encoder ends the document with a newline.
        let line = message + "\n";
        conn.write_text(line.as_bytes(), true, WRITE_TIMEOUT).await
    }
}

/// brokerJob.
pub(super) struct Job {
    id: String,
    session: Arc<Session>,
    pub(super) request: Request,
    pub(super) cancel: CancelToken,
    pub(super) attached: Notify,
    /// The job socket's end of the events, there until one claims the job.
    events: Mutex<Option<mpsc::Sender<Event>>>,
    conn: OnceLock<Writer>,
}

impl Job {
    fn claimed(&self) -> bool {
        lock(&self.events).is_none()
    }

    fn cancel(&self) {
        self.cancel.cancel();
        if let Some(conn) = self.conn.get() {
            conn.kill();
        }
    }

    /// The job, sent to the worker over its session.
    pub(super) async fn send(&self) -> Result<(), String> {
        let request = self.request.to_json();
        self.session
            .send(format!(
                "{{\"type\":\"job\",\"id\":\"{}\",\"request\":{request}}}",
                self.id
            ))
            .await
    }
}

#[derive(Default)]
struct State {
    session: Option<Arc<Session>>,
    /// The session's ready message is out.
    ready: bool,
    jobs: HashMap<String, Arc<Job>>,
    audio_busy: bool,
    metadata_busy: bool,
    closed: bool,
}

pub struct Broker {
    token: Vec<u8>,
    state: Mutex<State>,
    pub(super) keepalive: Duration,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// r.Header.Get: the first value's bytes.
fn header<'a>(headers: &'a HeaderMap, name: &str) -> &'a [u8] {
    headers.get(name).map_or(b"", |v| v.as_bytes())
}

/// A job's reservation: release, however the run ends.
pub(super) struct Reserved {
    broker: Arc<Broker>,
    pub(super) job: Arc<Job>,
}

impl Drop for Reserved {
    fn drop(&mut self) {
        self.job.cancel();
        let mut state = lock(&self.broker.state);
        state.jobs.remove(&self.job.id);
        match self.job.request.operation {
            Operation::Audio => state.audio_busy = false,
            _ => state.metadata_busy = false,
        }
    }
}

/// removeSession, however the control connection ends.
struct Attached {
    broker: Arc<Broker>,
    session: Arc<Session>,
}

impl Drop for Attached {
    fn drop(&mut self) {
        self.session.stop();
        let mut state = lock(&self.broker.state);
        if state
            .session
            .as_ref()
            .is_some_and(|s| Arc::ptr_eq(s, &self.session))
        {
            state.session = None;
            state.ready = false;
        }
        // A claimed job goes on over its own socket; a stale session cannot
        // attach new ones.
        for job in state.jobs.values() {
            if Arc::ptr_eq(&job.session, &self.session) && !job.claimed() {
                job.cancel();
            }
        }
    }
}

impl Broker {
    /// NewBroker; None for a token that is not 32 to 512 safe bytes.
    pub fn new(token: Vec<u8>) -> Option<Broker> {
        if !(32..=512).contains(&token.len())
            || token.iter().any(|b| matches!(b, b'\r' | b'\n' | b'\0'))
        {
            return None;
        }
        Some(Broker {
            token,
            state: Mutex::default(),
            keepalive: HEARTBEAT_INTERVAL,
        })
    }

    /// GET with the token, and no browser: an Origin has no role here.
    fn authorized(&self, request: &axum::extract::Request) -> bool {
        let headers = request.headers();
        request.method() == Method::GET
            && header(headers, "origin").is_empty()
            && header(headers, "authorization")
                .strip_prefix(b"Bearer ")
                .is_some_and(|given| bool::from(given.ct_eq(&self.token)))
    }

    /// ControlHandler up to the upgrade; the session runs in its own task.
    pub fn control(self: &Arc<Self>, request: &mut axum::extract::Request) -> Response<Body> {
        if !self.authorized(request) {
            return http_error(StatusCode::UNAUTHORIZED, "unauthorized");
        }
        let mut state = lock(&self.state);
        if state.closed || state.session.is_some() {
            return http_error(StatusCode::CONFLICT, "worker unavailable");
        }
        let (res, upgrade) = match switch(request) {
            Ok(up) => up,
            Err(refusal) => return *refusal,
        };
        let session = Arc::new(Session {
            id: random_hex(32),
            conn: OnceLock::new(),
            stop: CancelToken::default(),
        });
        state.session = Some(session.clone());
        state.ready = false;
        drop(state);
        let attached = Attached {
            broker: self.clone(),
            session,
        };
        tokio::spawn(run_control(attached, upgrade));
        res
    }

    /// JobHandler up to the upgrade.
    pub fn job(self: &Arc<Self>, request: &mut axum::extract::Request) -> Response<Body> {
        if !self.authorized(request) {
            return http_error(StatusCode::UNAUTHORIZED, "unauthorized");
        }
        let id = query_get(request.uri().query(), "id");
        let state = lock(&self.state);
        let job = state.jobs.get(&id).filter(|job| {
            let current = state
                .session
                .as_ref()
                .is_some_and(|s| Arc::ptr_eq(s, &job.session));
            let given = header(request.headers(), SESSION_HEADER);
            !job.claimed()
                && !job.cancel.is_cancelled()
                && current
                && bool::from(given.ct_eq(job.session.id.as_bytes()))
        });
        let Some(job) = job.cloned() else {
            return http_error(StatusCode::GONE, "job unavailable");
        };
        let (res, upgrade) = match switch(request) {
            Ok(up) => up,
            Err(refusal) => return *refusal,
        };
        if let Some(events) = lock(&job.events).take() {
            tokio::spawn(run_job(job.clone(), events, upgrade, self.keepalive));
        }
        job.attached.notify_one();
        res
    }

    /// reserve: the slot, and the job's events; the error is a code.
    pub(super) fn reserve(
        self: &Arc<Self>,
        request: Request,
    ) -> Result<(Reserved, mpsc::Receiver<Event>), &'static str> {
        let mut state = lock(&self.state);
        let session = state
            .session
            .clone()
            .filter(|_| state.ready && !state.closed)
            .ok_or("offline")?;
        let busy = match request.operation {
            Operation::Audio => &mut state.audio_busy,
            _ => &mut state.metadata_busy,
        };
        if std::mem::replace(busy, true) {
            return Err("busy");
        }
        let (tx, rx) = mpsc::channel(1);
        let job = Arc::new(Job {
            id: random_hex(32),
            session,
            request,
            cancel: CancelToken::default(),
            attached: Notify::new(),
            events: Mutex::new(Some(tx)),
            conn: OnceLock::new(),
        });
        state.jobs.insert(job.id.clone(), job.clone());
        drop(state);
        let reserved = Reserved {
            broker: self.clone(),
            job,
        };
        Ok((reserved, rx))
    }

    /// Close: the session and every job end; safe to call again.
    pub fn close(&self) {
        let mut state = lock(&self.state);
        state.closed = true;
        state.ready = false;
        if let Some(session) = state.session.take() {
            session.stop();
        }
        state.jobs.values().for_each(|job| job.cancel());
    }
}

/// workerUpgrader.Upgrade: its refusals, or the 101 and what becomes the
/// connection once that is out.
fn switch(
    request: &mut axum::extract::Request,
) -> Result<(Response<Body>, OnUpgrade), Box<Response<Body>>> {
    let (parts, body) = std::mem::take(request).into_parts();
    let refusal = crate::hub::handshake_refusal(&parts);
    let key = String::from_utf8_lossy(header(&parts.headers, "sec-websocket-key")).into_owned();
    *request = axum::extract::Request::from_parts(parts, body);
    if let Some(res) = refusal {
        return Err(Box::new(res));
    }
    let Some(upgrade) = request.extensions_mut().remove::<OnUpgrade>() else {
        let text = "Internal Server Error";
        let res = http_error(StatusCode::INTERNAL_SERVER_ERROR, text);
        return Err(Box::new(res));
    };
    let mut res = Response::new(Body::empty());
    *res.status_mut() = StatusCode::SWITCHING_PROTOCOLS;
    let headers = res.headers_mut();
    headers.insert(header::UPGRADE, HeaderValue::from_static("websocket"));
    headers.insert(header::CONNECTION, HeaderValue::from_static("Upgrade"));
    if let Ok(accept) = HeaderValue::from_str(&accept_key(&key)) {
        headers.insert(header::SEC_WEBSOCKET_ACCEPT, accept);
    }
    Ok((res, upgrade))
}

/// ControlHandler after the upgrade.
async fn run_control(attached: Attached, upgrade: OnUpgrade) {
    let session = attached.session.clone();
    let io = tokio::select! {
        biased;
        _ = session.stop.cancelled() => return,
        io = upgrade => io,
    };
    let Ok(io) = io else { return };
    let read = ServerRead {
        limit: CONTROL_BYTES as i64,
        idle: Some(HEARTBEAT_TIMEOUT),
    };
    let Conn { mut reader, writer } = Conn::server(Upgraded(io), read);
    let _ = session.conn.set(writer.clone());
    // Stopped before `conn` was there to be killed.
    if session.stop.is_cancelled() {
        writer.kill();
    }
    let hello = format!("{{\"type\":\"ready\",\"session\":\"{}\"}}", session.id);
    if session.send(hello).await.is_ok() {
        {
            let mut state = lock(&attached.broker.state);
            state.ready = state
                .session
                .as_ref()
                .is_some_and(|s| Arc::ptr_eq(s, &session));
        }
        crate::logx::Rec::bare(crate::logx::Sev::Info, "music worker connected").log();
        // The worker sends nothing but pongs, which `read_message` takes in.
        // An end or any message ends the session.
        tokio::select! {
            _ = reader.read_message() => {}
            _ = heartbeat(&writer) => {}
        }
        crate::logx::Rec::bare(crate::logx::Sev::Info, "music worker disconnected").log();
    }
    drop(attached);
    writer.close().await;
}

/// heartbeat: ends when a ping could not be written.
async fn heartbeat(writer: &Writer) {
    let mut ticker = interval_at(Instant::now() + HEARTBEAT_INTERVAL, HEARTBEAT_INTERVAL);
    loop {
        ticker.tick().await;
        if writer.ping(WRITE_TIMEOUT).await.is_err() {
            return;
        }
    }
}

/// JobHandler after the upgrade.
async fn run_job(
    job: Arc<Job>,
    events: mpsc::Sender<Event>,
    upgrade: OnUpgrade,
    keepalive: Duration,
) {
    let io = tokio::select! {
        biased;
        _ = job.cancel.cancelled() => return,
        io = upgrade => io,
    };
    let Ok(io) = io else {
        job.cancel();
        return;
    };
    let read = ServerRead {
        limit: FRAME_BYTES,
        idle: None,
    };
    let Conn { mut reader, writer } = Conn::server(Upgraded(io), read);
    let _ = job.conn.set(writer.clone());
    let work = async {
        let mut total = 0usize;
        loop {
            let Ok((kind, data)) = reader.read_message().await else {
                // A lost socket also ends a write the paused listener
                // holds up; an event behind that write could not.
                job.cancel();
                return;
            };
            let event = match kind {
                BINARY => {
                    total += data.len();
                    if job.request.operation != Operation::Audio && total > MAX_METADATA_BYTES {
                        Event::End("output_limit")
                    } else if data.is_empty() {
                        continue;
                    } else {
                        Event::Data(data)
                    }
                }
                TEXT => Event::End(result_code(&data)),
                _ => Event::End("unknown"),
            };
            let last = matches!(event, Event::End(_));
            if events.send(event).await.is_err() || last {
                return;
            }
        }
    };
    tokio::select! {
        biased;
        _ = job.cancel.cancelled() => {}
        _ = work => {}
        _ = keep_job_alive(&writer, keepalive) => {}
    }
    writer.close().await;
}

/// keepJobAlive: the reverse direction stays active for proxies. A failed
/// write only ends these messages: the worker may have closed after sending
/// everything, and what it sent is still read. Never returns.
async fn keep_job_alive(writer: &Writer, interval: Duration) {
    let mut ticker = interval_at(Instant::now() + interval, interval);
    loop {
        ticker.tick().await;
        if writer
            .write_text(JOB_KEEPALIVE, false, WRITE_TIMEOUT)
            .await
            .is_err()
        {
            return std::future::pending().await;
        }
    }
}

/// The code of a result message: "" for success, "unknown" for anything
/// that is no result.
fn result_code(data: &[u8]) -> &'static str {
    let spec = [
        ("type", Kind::Str),
        ("session", Kind::Str),
        ("id", Kind::Str),
        ("code", Kind::Str),
    ];
    if data.len() > 1024 {
        return "unknown";
    }
    let (fields, ok) = gojson::decode_single(data, &spec, false);
    if !ok || fields[0].string() != "result" {
        return "unknown";
    }
    match fields[3].string().as_str() {
        "" => "",
        code => safe_code(code),
    }
}

/// hyper's upgraded connection for tokio's readers and writers.
struct Upgraded(hyper::upgrade::Upgraded);

impl AsyncRead for Upgraded {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        use hyper::rt::Read;
        let mut inner = hyper::rt::ReadBuf::new(buf.initialize_unfilled());
        std::task::ready!(Pin::new(&mut self.0).poll_read(cx, inner.unfilled()))?;
        let n = inner.filled().len();
        buf.advance(n);
        Poll::Ready(Ok(()))
    }
}

impl AsyncWrite for Upgraded {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        hyper::rt::Write::poll_write(Pin::new(&mut self.0), cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        hyper::rt::Write::poll_flush(Pin::new(&mut self.0), cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        hyper::rt::Write::poll_shutdown(Pin::new(&mut self.0), cx)
    }
}
