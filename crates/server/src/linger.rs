//! The connection layer under hyper, as net/http's conn has it.
//!
//! **Closing** (closeWriteAndWait) for every connection the server closes:
//! send FIN, then give the client up to rstAvoidanceDelay (500 ms) before the
//! socket goes away. Closing a socket that still has unread request bytes
//! makes the kernel answer with RST, and a client that is still uploading
//! (an unauthenticated upload past the 256 KiB discard limit, gate-body.mjs)
//! can then lose the response it has not read yet. Bytes that arrive during
//! the wait are discarded; the client closing its side ends the wait early.
//!
//! **Deadlines** of server/main.go's http.Server (ReadTimeout 15 s,
//! WriteTimeout 15 s, IdleTimeout 60 s), kept as deadlines on the socket the
//! way conn.serve and conn.readRequest set them (timeouts.mjs):
//!
//! - A new connection has 15 s from the accept for its whole first request,
//!   head and body. There is no idle wait before the first request.
//! - Between requests the read deadline is 60 s from the end of the previous
//!   response (`Peek(4)` under IdleTimeout). The first four bytes of the next
//!   request start its 15 s.
//! - The read deadline is cleared when the request body is at EOF, or at once
//!   for a request without one (startBackgroundRead), so a handler may run
//!   longer than 15 s. A body nobody finished keeps the deadline.
//! - The write deadline is 15 s from the end of the head, for everything
//!   written until the response is on the socket; then it is cleared. A
//!   handler may move it (ResponseController.SetWriteDeadline, music).
//! - A deadline is a point in time, not a pause length: a read or write that
//!   starts after it fails at once, and one that is blocked fails when it
//!   passes. Both surface as `TimedOut`, on which hyper drops the connection
//!   without an answer, as net/http does (isCommonNetReadError, a failed
//!   flush).
//! - A hijacked connection (a 101) has none of this: gorilla clears the
//!   deadlines and the hub's ping and pong deadlines take over.
//!
//! The stream cannot see request boundaries, so `web::entry` reports them
//! through the connection's [`Conn`]: the start of a request, the end of its
//! body, the end of its response, a hijack.
//!
//! **Unread request bodies** (chunkWriter.writeHeader): before the answer to
//! a request whose body the handler did not read to its end, up to 256 KiB of
//! the rest is read and discarded, for as long as the read deadline allows;
//! what cannot be read that way closes the connection, with
//! `Connection: close` on the answer ([`Turn::respond`]).
//!
//! **TCP_NODELAY** on every accepted socket, as net's newTCPConn sets it.
//!
//! **Shutdown and Close** of http.Server ([`Handle`]): the listener and the
//! connections it accepted are one server, as `Server.activeConn` has them.
//! `Handle::shutdown` is `Server.Shutdown(ctx)`: the listener closes, then
//! connections are polled (1 ms, doubling up to 500 ms) and every idle one is
//! closed; a connection whose first request has not been read yet counts as
//! idle only once it is more than five seconds old; one with a request in
//! hand is waited for; a hijacked one is not the server's any more. An
//! answer written while the server shuts down says `Connection: close`
//! (doKeepAlives). `Handle::close` is `Server.Close()`: everything is closed
//! at once, without an answer.

use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::task::{Context, Poll, Waker, ready};
use std::time::Duration;

use axum::body::{Body, BodyDataStream, Bytes, HttpBody};
use axum::extract::connect_info::Connected;
use axum::extract::{ConnectInfo, Request};
use axum::http::{HeaderValue, Response, Version, header};
use axum::serve::{IncomingStream, Listener};
use futures_util::Stream;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::{Instant, Sleep};

use crate::conn_head::{Beside, HeadReader, Refusal, Verdict};

/// net/http rstAvoidanceDelay.
const RST_AVOIDANCE_DELAY: Duration = Duration::from_millis(500);

/// http.Server's timeouts.
#[derive(Clone, Copy)]
struct Timeouts {
    read: Duration,
    write: Duration,
    idle: Duration,
}

/// server/main.go, step 18.
const SERVER: Timeouts = Timeouts {
    read: Duration::from_secs(15),
    write: Duration::from_secs(15),
    idle: Duration::from_secs(60),
};

/// serveMaintenance's server (maintenance_mode.go:25): ReadHeaderTimeout 5 s
/// and IdleTimeout 60 s; its handler clears the other two
/// ([`Turn::clear_deadlines`]).
const MAINTENANCE: Timeouts = Timeouts {
    read: Duration::from_secs(5),
    write: Duration::from_secs(5),
    idle: Duration::from_secs(60),
};

/// conn.serve's `Peek(4)`: this many bytes of the next request end the idle
/// wait.
const PEEK: usize = 4;

pub struct LingerListener {
    /// None once the server closed it (closeListenersLocked).
    listener: Option<TcpListener>,
    addr: io::Result<SocketAddr>,
    server: Arc<Server>,
    close: tokio::sync::watch::Receiver<bool>,
    timeouts: Timeouts,
}

impl LingerListener {
    /// The listener and the handle that shuts its server down.
    pub fn new(listener: TcpListener) -> (LingerListener, Handle) {
        Self::with(listener, SERVER)
    }

    /// The maintenance listener's: a deadline for the head only.
    pub fn header_timeout_only(listener: TcpListener) -> (LingerListener, Handle) {
        Self::with(listener, MAINTENANCE)
    }

    fn with(listener: TcpListener, timeouts: Timeouts) -> (LingerListener, Handle) {
        let server = Arc::new(Server::default());
        let close = server.close_listener.subscribe();
        let addr = listener.local_addr();
        (
            LingerListener {
                listener: Some(listener),
                addr,
                server: server.clone(),
                close,
                timeouts,
            },
            Handle(server),
        )
    }
}

impl Listener for LingerListener {
    type Io = LingerStream;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            let Some(listener) = self.listener.as_mut() else {
                // http.Server.Serve returns ErrServerClosed; this loop has
                // no way to return, so it accepts nothing more.
                return std::future::pending().await;
            };
            tokio::select! {
                biased;
                _ = self.close.wait_for(|closed| *closed) => {
                    // Dropping the socket is what refuses new connections.
                    self.listener = None;
                    self.server.listener_gone.send_replace(true);
                }
                (stream, addr) = Listener::accept(listener) => {
                    let stream = LingerStream::new(stream, self.timeouts, Some(&self.server));
                    // sockaddrToTCP: an IPv4 client of a dual-stack socket
                    // (listen.rs) has its IPv4 address.
                    let addr = SocketAddr::new(addr.ip().to_canonical(), addr.port());
                    return (stream, addr);
                }
            }
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        match &self.addr {
            Ok(addr) => Ok(*addr),
            Err(e) => Err(io::Error::new(e.kind(), e.to_string())),
        }
    }
}

// ---------------------------------------------------------------- the server

/// http.Server's side of its connections: `inShutdown`, the listener and
/// `activeConn`.
struct Server {
    shutting_down: AtomicBool,
    close_listener: tokio::sync::watch::Sender<bool>,
    /// The accept loop dropped the listening socket.
    listener_gone: tokio::sync::watch::Sender<bool>,
    conns: Mutex<HashMap<u64, Weak<Conn>>>,
    next_id: AtomicU64,
}

impl Default for Server {
    fn default() -> Server {
        Server {
            shutting_down: AtomicBool::new(false),
            close_listener: tokio::sync::watch::Sender::new(false),
            listener_gone: tokio::sync::watch::Sender::new(false),
            conns: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(0),
        }
    }
}

/// net/http's ConnState, as far as Shutdown looks at it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ConnState {
    /// Accepted; the first request has not been read yet.
    New,
    /// A request was read and its response is not on the socket yet.
    Active,
    /// Between requests.
    Idle,
    Hijacked,
}

impl Server {
    fn conns(&self) -> MutexGuard<'_, HashMap<u64, Weak<Conn>>> {
        self.conns.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn track(&self, conn: &Arc<Conn>) -> u64 {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        self.conns().insert(id, Arc::downgrade(conn));
        id
    }

    /// Server.closeIdleConns: closes every idle connection and reports
    /// whether none is left. (Issue 22682: a new connection is idle once its
    /// first request has not been read for over five seconds.)
    fn close_idle(&self) -> bool {
        let now = unix_now();
        let mut quiescent = true;
        self.conns().retain(|_, weak| {
            let Some(conn) = weak.upgrade() else {
                return false;
            };
            let (state, since) = conn.state();
            match at_shutdown(state, since, now) {
                AtShutdown::Forget => false,
                AtShutdown::Wait => {
                    quiescent = false;
                    true
                }
                AtShutdown::Close => {
                    conn.kill();
                    false
                }
            }
        });
        quiescent
    }

    /// inShutdown and closeListenersLocked.
    fn close_listener(&self) {
        self.shutting_down.store(true, Ordering::SeqCst);
        self.close_listener.send_replace(true);
    }
}

/// What closeIdleConns does with one connection.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum AtShutdown {
    /// Hijacked (trackConn(c, false)): not the server's any more.
    Forget,
    /// Serving a request, or too young to be called idle.
    Wait,
    Close,
}

/// `since` is the Unix second the connection was accepted, `now` the
/// current one: `st == StateNew && unixSec < time.Now().Unix()-5` counts
/// as idle.
fn at_shutdown(state: ConnState, since: i64, now: i64) -> AtShutdown {
    match state {
        ConnState::Hijacked => AtShutdown::Forget,
        ConnState::Active => AtShutdown::Wait,
        ConnState::New if since >= now - 5 => AtShutdown::Wait,
        ConnState::New | ConnState::Idle => AtShutdown::Close,
    }
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// shutdownPollIntervalMax.
const SHUTDOWN_POLL_MAX: Duration = Duration::from_millis(500);

/// The server of one listener.
#[derive(Clone)]
pub struct Handle(Arc<Server>);

impl Handle {
    /// `Server.Shutdown(ctx)` with a context of `limit`: true when every
    /// connection was idle and closed (nil), false when the limit passed
    /// first (`context deadline exceeded`). The caller then calls `close`.
    pub async fn shutdown(&self, limit: Duration) -> bool {
        let deadline = Instant::now() + limit;
        let server = &self.0;
        server.close_listener();
        // listenerGroup.Wait(): the accept loop has let go of the socket.
        // (Not waited for past the limit: an accept loop that is no longer
        // polled has nothing to accept with either.)
        let mut gone = server.listener_gone.subscribe();
        let _ = tokio::time::timeout_at(deadline, gone.wait_for(|g| *g)).await;
        let mut base = Duration::from_millis(1);
        loop {
            if server.close_idle() {
                return true;
            }
            // Add 10% jitter; double and clamp for next time.
            let jitter = base.as_nanos() as u64 / 10;
            let wait = base + Duration::from_nanos(random_below(jitter));
            base = (base * 2).min(SHUTDOWN_POLL_MAX);
            tokio::select! {
                biased;
                _ = tokio::time::sleep_until(deadline) => return false,
                _ = tokio::time::sleep(wait) => {}
            }
        }
    }

    /// `Server.Close()`: the listener and every connection the server still
    /// tracks, at once.
    pub fn close(&self) {
        let server = &self.0;
        server.close_listener();
        let conns: Vec<Weak<Conn>> = server.conns().drain().map(|(_, c)| c).collect();
        for conn in conns.iter().filter_map(Weak::upgrade) {
            if conn.state().0 != ConnState::Hijacked {
                conn.kill();
            }
        }
    }
}

/// rand.IntN(n), 0 for n == 0.
fn random_below(n: u64) -> u64 {
    if n == 0 {
        return 0;
    }
    (uuid::Uuid::new_v4().as_u128() % n as u128) as u64
}

/// What `into_make_service_with_connect_info` hands every request of a
/// connection: the peer address and the connection's deadlines.
#[derive(Clone)]
pub struct Peer {
    pub addr: SocketAddr,
    pub conn: Arc<Conn>,
}

impl Connected<IncomingStream<'_, LingerListener>> for Peer {
    fn connect_info(stream: IncomingStream<'_, LingerListener>) -> Self {
        Peer {
            addr: *stream.remote_addr(),
            conn: stream.io().conn.clone(),
        }
    }
}

// ---------------------------------------------------------------- deadlines

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Phase {
    /// Between requests: `Peek(4)` under the idle deadline.
    Idle,
    /// readRequest: the head is arriving.
    Head,
    /// From the end of the head until the response is on the socket.
    Request,
}

struct Deadlines {
    timeouts: Timeouts,
    /// conn.rwc's read and write deadlines.
    read: Option<Instant>,
    write: Option<Instant>,
    phase: Phase,
    /// The request counter: what a request reports late (a body that ends
    /// after the next request began) must not touch that next request.
    turn: u64,
    /// The request body is at EOF.
    body_done: bool,
    /// A read of the request body failed.
    body_failed: bool,
    /// The response was handed to hyper in full; the next flush of the
    /// stream puts its last byte on the socket.
    response_done: bool,
    /// Bytes that arrived for a request that has not begun (the idle wait's
    /// `Peek`, or a pipelined request read while its predecessor ran).
    ahead: usize,
    hijacked: bool,
    /// The server closed the connection (Server.Close, or closeIdleConns):
    /// every read and write fails from here on.
    killed: bool,
    /// closeWriteAndWait is under way: the server sent FIN and gives the
    /// client its half second. conn.serve has not returned yet, so the
    /// connection still counts as active.
    closing: bool,
    /// The tasks blocked in a read and in a write, woken by `kill`.
    read_waker: Option<Waker>,
    write_waker: Option<Waker>,
    /// What the head gate has for the request it let through beside its
    /// head. One place is enough: the gate lets the next head through only
    /// after the answer to this request.
    beside: Beside,
}

/// One connection's deadlines, shared by its stream and `web::entry`.
pub struct Conn {
    deadlines: Mutex<Deadlines>,
    /// conn.curState's time: the accept, in Unix seconds.
    accepted: i64,
    server: Option<Arc<Server>>,
}

impl Conn {
    fn new(timeouts: Timeouts, server: Option<&Arc<Server>>) -> Self {
        Conn {
            deadlines: Mutex::new(Deadlines {
                timeouts,
                // The first readRequest: its deadline counts from the accept.
                read: Some(Instant::now() + timeouts.read),
                write: None,
                phase: Phase::Head,
                turn: 0,
                body_done: false,
                body_failed: false,
                response_done: false,
                ahead: 0,
                hijacked: false,
                killed: false,
                closing: false,
                read_waker: None,
                write_waker: None,
                beside: Beside::default(),
            }),
            accepted: unix_now(),
            server: server.cloned(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Deadlines> {
        self.deadlines.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// conn.getState for Shutdown: the state and, for a new connection, the
    /// second it was accepted in.
    fn state(&self) -> (ConnState, i64) {
        let d = self.lock();
        let state = if d.hijacked {
            ConnState::Hijacked
        } else if d.phase == Phase::Request || d.closing {
            ConnState::Active
        } else if d.turn == 0 {
            ConnState::New
        } else {
            ConnState::Idle
        };
        (state, self.accepted)
    }

    /// c.rwc.Close() from the server's side.
    fn kill(&self) {
        let (read, write) = {
            let mut d = self.lock();
            d.killed = true;
            (d.read_waker.take(), d.write_waker.take())
        };
        for waker in [read, write].into_iter().flatten() {
            waker.wake();
        }
    }

    fn is_killed(&self) -> bool {
        self.lock().killed
    }

    /// Remembers the task a pending read or write belongs to, so `kill`
    /// can wake it. True when the connection was killed meanwhile.
    fn park(&self, cx: &mut Context<'_>, read: bool) -> bool {
        let mut d = self.lock();
        if d.killed {
            return true;
        }
        let slot = if read {
            &mut d.read_waker
        } else {
            &mut d.write_waker
        };
        if !slot.as_ref().is_some_and(|w| w.will_wake(cx.waker())) {
            *slot = Some(cx.waker().clone());
        }
        false
    }

    /// Server.shuttingDown() for this connection's server.
    fn shutting_down(&self) -> bool {
        self.server
            .as_ref()
            .is_some_and(|s| s.shutting_down.load(Ordering::SeqCst))
    }

    /// readRequest returned: the head is parsed and the handler is about to
    /// run. Returns the request's turn for the later reports.
    pub fn request_started(&self) -> u64 {
        let mut d = self.lock();
        let now = Instant::now();
        // A request whose head the stream never saw arrive on its own (it
        // came in with earlier bytes): its 15 s start here.
        if d.phase != Phase::Head || d.response_done {
            d.read = Some(now + d.timeouts.read);
        }
        d.phase = Phase::Request;
        d.turn += 1;
        d.body_done = false;
        d.body_failed = false;
        d.response_done = false;
        d.ahead = 0;
        d.write = Some(now + d.timeouts.write);
        d.turn
    }

    /// A read of the request body failed (the deadline passed, the framing
    /// was wrong).
    fn body_failed(&self, turn: u64) {
        let mut d = self.lock();
        if d.turn == turn && d.phase == Phase::Request {
            d.body_failed = true;
        }
    }

    fn has_body_failed(&self, turn: u64) -> bool {
        let d = self.lock();
        d.turn == turn && d.body_failed
    }

    fn is_body_done(&self, turn: u64) -> bool {
        let d = self.lock();
        d.turn == turn && d.body_done
    }

    /// The request body reached EOF (or there is none): startBackgroundRead
    /// clears the read deadline.
    pub fn body_done(&self, turn: u64) {
        let mut d = self.lock();
        if d.turn == turn && d.phase == Phase::Request && !d.body_done {
            d.body_done = true;
            d.read = None;
        }
    }

    /// The whole response is with hyper; the stream's next flush ends the
    /// request (finishRequest).
    pub fn response_done(&self, turn: u64) {
        let mut d = self.lock();
        if d.turn == turn && d.phase == Phase::Request {
            d.response_done = true;
        }
    }

    /// ResponseController.SetWriteDeadline(now + by) for the running
    /// request. (A handler runs only while its request is the connection's
    /// current one: when the connection goes away first, nothing is written
    /// on it again.)
    fn set_write_deadline(&self, by: Duration) {
        let mut d = self.lock();
        if d.phase == Phase::Request && !d.hijacked {
            d.write = Some(Instant::now() + by);
        }
    }

    /// The connection was hijacked (a 101): no HTTP deadline applies again.
    pub fn hijack(&self) {
        let mut d = self.lock();
        d.hijacked = true;
        d.read = None;
        d.write = None;
    }

    /// `n` bytes arrived.
    fn received(&self, n: usize) {
        let mut d = self.lock();
        match d.phase {
            Phase::Idle => {
                d.ahead += n;
                if d.ahead >= PEEK {
                    d.phase = Phase::Head;
                    d.read = Some(Instant::now() + d.timeouts.read);
                }
            }
            // Past the end of the running request: the next one's bytes.
            Phase::Request if d.body_done => d.ahead += n,
            _ => {}
        }
    }

    /// The stream's write buffer is empty. After the end of a response this
    /// is finishRequest: the write deadline is cleared and the idle wait
    /// begins (or, with four bytes of the next request already here, its
    /// 15 s). `held`: the bytes of the next request the head gate holds,
    /// those that came in one read with this request's own included.
    /// Returns the new read deadline to arm.
    fn flushed(&self, held: usize) -> Option<Instant> {
        let mut d = self.lock();
        if d.hijacked || !d.response_done || d.phase != Phase::Request {
            return None;
        }
        d.response_done = false;
        d.write = None;
        d.ahead = d.ahead.max(held);
        let now = Instant::now();
        if d.ahead >= PEEK {
            d.phase = Phase::Head;
            d.read = Some(now + d.timeouts.read);
        } else {
            d.phase = Phase::Idle;
            d.read = Some(now + d.timeouts.idle);
        }
        let (read, waker) = (d.read, d.read_waker.take());
        drop(d);
        // The next head waits for this answer (`Gate::Head`).
        if let Some(waker) = waker {
            waker.wake();
        }
        read
    }

    fn is_hijacked(&self) -> bool {
        self.lock().hijacked
    }

    fn set_beside(&self, beside: Beside) {
        self.lock().beside = beside;
    }

    fn take_beside(&self) -> Beside {
        std::mem::take(&mut self.lock().beside)
    }

    fn read_deadline(&self) -> Option<Instant> {
        self.lock().read
    }

    fn write_deadline(&self) -> Option<Instant> {
        self.lock().write
    }
}

fn timed_out() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, "i/o timeout")
}

/// net.ErrClosed, as a read or write on a connection the server closed.
fn closed() -> io::Error {
    io::Error::new(
        io::ErrorKind::ConnectionAborted,
        "use of closed network connection",
    )
}

/// Wakes the task at `at`; true when that moment has passed.
fn arm(timer: &mut Option<Pin<Box<Sleep>>>, at: Instant, cx: &mut Context<'_>) -> bool {
    match timer {
        Some(sleep) if sleep.deadline() == at => {}
        Some(sleep) => sleep.as_mut().reset(at),
        None => *timer = Some(Box::pin(tokio::time::sleep_until(at))),
    }
    timer
        .as_mut()
        .is_some_and(|sleep| sleep.as_mut().poll(cx).is_ready())
}

// ---------------------------------------------------------------- the stream

/// net.ListenConfig's keep-alive on an accepted socket (newTCPConn with
/// KeepAlive 0, KeepAliveConfig unset: net/dial.go defaultTCPKeepAliveIdle
/// and Interval 15 s, Count 9; tcpsockopt_windows.go sets all three).
const KEEP_ALIVE_IDLE: Duration = Duration::from_secs(15);
const KEEP_ALIVE_INTERVAL: Duration = Duration::from_secs(15);
const KEEP_ALIVE_COUNT: u32 = 9;

fn set_keep_alive(stream: &TcpStream) {
    let keep_alive = socket2::TcpKeepalive::new()
        .with_time(KEEP_ALIVE_IDLE)
        .with_interval(KEEP_ALIVE_INTERVAL)
        .with_retries(KEEP_ALIVE_COUNT);
    let _ = socket2::SockRef::from(stream).set_tcp_keepalive(&keep_alive);
}

enum State {
    Open,
    Waiting(Pin<Box<Sleep>>),
    Closed,
}

pub struct LingerStream {
    inner: TcpStream,
    state: State,
    conn: Arc<Conn>,
    /// The connection's key in its server's `activeConn`.
    tracked: Option<u64>,
    read_timer: Option<Pin<Box<Sleep>>>,
    write_timer: Option<Pin<Box<Sleep>>>,
    gate: HeadGate,
}

/// Where the head gate is in the byte stream (see `conn_head`).
enum Gate {
    /// The next bytes are a request head: they are held until it is
    /// complete and judged.
    Head,
    /// A head went through: this many bytes of its body go on to hyper
    /// before the next head; None until the end of the response (a
    /// chunked body whose framing the gate could not follow).
    Body(Option<u64>),
    /// A chunked body: it goes on to hyper as far as its framing is
    /// followed, and the next head starts after its last chunk and
    /// trailer.
    Chunked(Chunk),
    /// Go's answer to a refused head is being written.
    Refusing {
        answer: Vec<u8>,
        written: usize,
        lingers: bool,
    },
    /// After a refusal, or a client that closed before the next request:
    /// the connection reads as ended.
    Refused,
    /// A CONNECT went through, or the connection was hijacked: the gate
    /// stands aside for good.
    Off,
}

struct HeadGate {
    at: Gate,
    /// Bytes read from the socket and not handed on yet.
    pending: Vec<u8>,
    /// Bytes for hyper (a head as it came, or as rewritten).
    out: Vec<u8>,
    /// The client closed its side.
    eof: bool,
    /// The next head, as far as the pending bytes have it.
    reader: HeadReader,
    /// A head went through and its answer is not on the socket yet: the
    /// next one is not looked at before it is.
    in_flight: bool,
}

impl HeadGate {
    fn new() -> HeadGate {
        HeadGate {
            at: Gate::Head,
            pending: Vec::new(),
            out: Vec::new(),
            eof: false,
            reader: HeadReader::first(),
            in_flight: false,
        }
    }

    fn refuse(&mut self, refusal: &Refusal) {
        self.at = Gate::Refusing {
            answer: refusal.answer(),
            written: 0,
            lingers: refusal.lingers(),
        };
    }
}

/// Where a chunked body (net/http/internal/chunked.go) is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Chunk {
    /// In a chunk-size line: the size so far, and whether its digits ended
    /// (an extension or the line end follows).
    Size {
        size: u64,
        digits: usize,
        ended: bool,
    },
    /// In a chunk's data: this many bytes left.
    Data(u64),
    /// After a chunk's data, up to its line end.
    DataEnd,
    /// In the trailer: the length of the line so far (an empty line ends
    /// the body).
    Trailer(usize),
    Done,
    /// The framing is not one a reader accepts: hyper finds that out.
    Bad,
}

impl Chunk {
    fn new() -> Chunk {
        Chunk::Size {
            size: 0,
            digits: 0,
            ended: false,
        }
    }

    /// Follows the framing through `bytes`: how many of them belong to the
    /// body (all of them unless it ended inside them).
    fn advance(&mut self, bytes: &[u8]) -> usize {
        let mut i = 0;
        while i < bytes.len() {
            match *self {
                Chunk::Done | Chunk::Bad => return i,
                Chunk::Data(left) => {
                    // A whole run of data at once.
                    let take = (bytes.len() - i).min(usize::try_from(left).unwrap_or(usize::MAX));
                    let left = left - take as u64;
                    *self = if left == 0 {
                        Chunk::DataEnd
                    } else {
                        Chunk::Data(left)
                    };
                    i += take;
                    continue;
                }
                _ => {}
            }
            let b = bytes[i];
            *self = match *self {
                Chunk::Size {
                    size,
                    digits,
                    ended,
                } => match b {
                    b'\n' if digits == 0 => Chunk::Bad,
                    b'\n' if size == 0 => Chunk::Trailer(0),
                    b'\n' => Chunk::Data(size),
                    _ if !ended && b.is_ascii_hexdigit() && digits < 16 => Chunk::Size {
                        size: size << 4 | u64::from((b as char).to_digit(16).unwrap_or(0)),
                        digits: digits + 1,
                        ended,
                    },
                    _ if digits == 0 || (!ended && b.is_ascii_hexdigit()) => Chunk::Bad,
                    _ => Chunk::Size {
                        size,
                        digits,
                        ended: true,
                    },
                },
                Chunk::DataEnd => match b {
                    b'\n' => Chunk::new(),
                    b'\r' => Chunk::DataEnd,
                    _ => Chunk::Bad,
                },
                Chunk::Trailer(len) => match b {
                    b'\n' if len == 0 => Chunk::Done,
                    b'\n' => Chunk::Trailer(0),
                    b'\r' => Chunk::Trailer(len),
                    _ => Chunk::Trailer(len + 1),
                },
                other => other,
            };
            i += 1;
            if *self == Chunk::Done {
                return i;
            }
        }
        i
    }
}

/// Hands as much of `from` to hyper as fits (at most `limit`); what was
/// handed over is removed.
fn hand_over(from: &mut Vec<u8>, buf: &mut ReadBuf<'_>, limit: usize) -> usize {
    let n = from.len().min(buf.remaining()).min(limit);
    buf.put_slice(&from[..n]);
    from.drain(..n);
    n
}

impl Drop for LingerStream {
    fn drop(&mut self) {
        if let (Some(id), Some(server)) = (self.tracked, &self.conn.server) {
            server.conns().remove(&id);
        }
    }
}

impl LingerStream {
    fn new(inner: TcpStream, timeouts: Timeouts, server: Option<&Arc<Server>>) -> Self {
        // newTCPConn: setNoDelay(fd, true).
        let _ = inner.set_nodelay(true);
        set_keep_alive(&inner);
        let conn = Arc::new(Conn::new(timeouts, server));
        let tracked = server.map(|s| s.track(&conn));
        LingerStream {
            inner,
            state: State::Open,
            conn,
            tracked,
            read_timer: None,
            write_timer: None,
            gate: HeadGate::new(),
        }
    }

    /// A read from the socket under the read deadline.
    fn poll_socket(&mut self, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        if self.conn.is_killed() {
            return Poll::Ready(Err(closed()));
        }
        let deadline = self.conn.read_deadline();
        if deadline.is_some_and(|at| Instant::now() >= at) {
            return Poll::Ready(Err(timed_out()));
        }
        let before = buf.filled().len();
        match Pin::new(&mut self.inner).poll_read(cx, buf) {
            Poll::Ready(Ok(())) => {
                let n = buf.filled().len() - before;
                if n > 0 {
                    self.conn.received(n);
                }
                Poll::Ready(Ok(()))
            }
            Poll::Ready(Err(e)) => Poll::Ready(Err(e)),
            Poll::Pending => match deadline {
                Some(at) if arm(&mut self.read_timer, at, cx) => Poll::Ready(Err(timed_out())),
                _ if self.conn.park(cx, true) => Poll::Ready(Err(closed())),
                _ => Poll::Pending,
            },
        }
    }

    /// Reads more of the socket into the gate's pending bytes (or notes
    /// the end of the client's side).
    fn fill(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let mut scratch = [0u8; 16 << 10];
        let mut tmp = ReadBuf::new(&mut scratch);
        ready!(self.poll_socket(cx, &mut tmp))?;
        if tmp.filled().is_empty() {
            self.gate.eof = true;
        }
        self.gate.pending.extend_from_slice(tmp.filled());
        Poll::Ready(Ok(()))
    }

    /// The read hyper makes, through the head gate: every request head is
    /// judged by net/http's rules before hyper sees it (`conn_head`).
    fn poll_gated(&mut self, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        loop {
            if !self.gate.out.is_empty() {
                hand_over(&mut self.gate.out, buf, usize::MAX);
                return Poll::Ready(Ok(()));
            }
            // A WebSocket (any hijacked) connection is not HTTP any more.
            if self.conn.is_hijacked() {
                self.gate.at = Gate::Off;
            }
            match &mut self.gate.at {
                Gate::Off | Gate::Body(None) => {
                    if !self.gate.pending.is_empty() {
                        hand_over(&mut self.gate.pending, buf, usize::MAX);
                        return Poll::Ready(Ok(()));
                    }
                    return self.poll_socket(cx, buf);
                }
                Gate::Body(Some(0)) | Gate::Chunked(Chunk::Done) => self.gate.at = Gate::Head,
                Gate::Chunked(Chunk::Bad) => self.gate.at = Gate::Body(None),
                Gate::Chunked(chunk) => {
                    if !self.gate.pending.is_empty() {
                        let room = self.gate.pending.len().min(buf.remaining());
                        let n = chunk.advance(&self.gate.pending[..room]);
                        hand_over(&mut self.gate.pending, buf, n);
                        if n > 0 {
                            return Poll::Ready(Ok(()));
                        }
                        continue;
                    }
                    if self.gate.eof {
                        return Poll::Ready(Ok(()));
                    }
                    ready!(self.fill(cx))?;
                }
                Gate::Body(Some(left)) => {
                    if !self.gate.pending.is_empty() {
                        let limit = usize::try_from(*left).unwrap_or(usize::MAX);
                        let n = hand_over(&mut self.gate.pending, buf, limit);
                        *left -= n as u64;
                        return Poll::Ready(Ok(()));
                    }
                    if self.gate.eof {
                        return Poll::Ready(Ok(()));
                    }
                    ready!(self.fill(cx))?;
                }
                Gate::Refused => return Poll::Ready(Ok(())),
                Gate::Refusing {
                    answer,
                    written,
                    lingers,
                } => {
                    while *written < answer.len() {
                        let n =
                            ready!(Pin::new(&mut self.inner).poll_write(cx, &answer[*written..]))?;
                        if n == 0 {
                            return Poll::Ready(Err(io::ErrorKind::WriteZero.into()));
                        }
                        *written += n;
                    }
                    // conn.serve returns: a plain close, or for the 431
                    // closeWriteAndWait (poll_shutdown's FIN and wait).
                    if !*lingers {
                        self.state = State::Closed;
                    }
                    self.gate.at = Gate::Refused;
                }
                Gate::Head => {
                    if self.gate.pending.is_empty() {
                        if self.gate.eof {
                            return Poll::Ready(Ok(()));
                        }
                        ready!(self.fill(cx))?;
                        continue;
                    }
                    // conn.serve reads one request at a time: the next head
                    // waits, accepted or refused, until this request's
                    // answer is out (`Conn::flushed` wakes the read). As
                    // Go's background read, nothing more is read meanwhile.
                    if self.gate.in_flight {
                        if let Some(at) = self.conn.read_deadline()
                            && arm(&mut self.read_timer, at, cx)
                        {
                            return Poll::Ready(Err(timed_out()));
                        }
                        if self.conn.park(cx, true) {
                            return Poll::Ready(Err(closed()));
                        }
                        return Poll::Pending;
                    }
                    match self.gate.reader.judge(&self.gate.pending, self.gate.eof) {
                        Verdict::More => match ready!(self.fill(cx)) {
                            Err(e) if e.kind() == io::ErrorKind::TimedOut => {
                                match self.gate.reader.cut_off(&self.gate.pending) {
                                    Some(refusal) => self.gate.refuse(&refusal),
                                    None => return Poll::Ready(Err(e)),
                                }
                            }
                            other => other?,
                        },
                        Verdict::Ended => self.gate.at = Gate::Refused,
                        Verdict::Accept(head) => {
                            let rest = self.gate.pending.split_off(head.consumed);
                            let raw = std::mem::replace(&mut self.gate.pending, rest);
                            self.gate.out = head.rewritten.unwrap_or(raw);
                            self.gate.reader = HeadReader::next(head.method == "POST");
                            self.gate.in_flight = true;
                            self.gate.at = match head.body {
                                _ if head.method == "CONNECT" => Gate::Off,
                                None => Gate::Chunked(Chunk::new()),
                                some => Gate::Body(some),
                            };
                            self.conn.set_beside(head.beside);
                        }
                        Verdict::Refuse(refusal) => self.gate.refuse(&refusal),
                    }
                }
            }
        }
    }

    /// The end of a response: a body of unknown length has been read (or
    /// the connection closes), so the next bytes are a head again.
    fn response_ended(&mut self) {
        self.gate.in_flight = false;
        if matches!(self.gate.at, Gate::Body(None)) {
            self.gate.at = Gate::Head;
        }
    }

    /// A write under the write deadline.
    fn poll_write_with(
        &mut self,
        cx: &mut Context<'_>,
        write: impl FnOnce(Pin<&mut TcpStream>, &mut Context<'_>) -> Poll<io::Result<usize>>,
    ) -> Poll<io::Result<usize>> {
        if self.conn.is_killed() {
            return Poll::Ready(Err(closed()));
        }
        let deadline = self.conn.write_deadline();
        if deadline.is_some_and(|at| Instant::now() >= at) {
            return Poll::Ready(Err(timed_out()));
        }
        match write(Pin::new(&mut self.inner), cx) {
            Poll::Pending => match deadline {
                Some(at) if arm(&mut self.write_timer, at, cx) => Poll::Ready(Err(timed_out())),
                _ if self.conn.park(cx, false) => Poll::Ready(Err(closed())),
                _ => Poll::Pending,
            },
            ready => ready,
        }
    }
}

impl AsyncRead for LingerStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if this.conn.is_killed() {
            return Poll::Ready(Err(closed()));
        }
        this.poll_gated(cx, buf)
    }
}

impl AsyncWrite for LingerStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.get_mut()
            .poll_write_with(cx, |inner, cx| inner.poll_write(cx, buf))
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        self.get_mut()
            .poll_write_with(cx, |inner, cx| inner.poll_write_vectored(cx, bufs))
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if this.conn.is_killed() {
            return Poll::Ready(Err(closed()));
        }
        ready!(Pin::new(&mut this.inner).poll_flush(cx))?;
        // hyper flushes the stream only once its own write buffer is empty,
        // so after the end of a response this is its last byte going out.
        // The read that waits for the next request may already be pending
        // (hyper watches for EOF while a handler runs) and will not be
        // polled again, so the idle deadline is armed here.
        if let Some(at) = this.conn.flushed(this.gate.pending.len()) {
            this.response_ended();
            let _ = arm(&mut this.read_timer, at, cx);
        }
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        // A connection the server closed goes away at once (rwc.Close()).
        if this.conn.is_killed() {
            this.state = State::Closed;
        }
        loop {
            match &mut this.state {
                State::Open => {
                    // A peer that is already gone has nothing left to protect.
                    if ready!(Pin::new(&mut this.inner).poll_shutdown(cx)).is_err() {
                        this.state = State::Closed;
                        continue;
                    }
                    this.conn.lock().closing = true;
                    this.state = State::Waiting(Box::pin(tokio::time::sleep(RST_AVOIDANCE_DELAY)));
                }
                State::Waiting(_) => {
                    if drain_until_eof(&mut this.inner, cx) {
                        this.state = State::Closed;
                        continue;
                    }
                    let State::Waiting(sleep) = &mut this.state else {
                        unreachable!()
                    };
                    if sleep.as_mut().poll(cx).is_pending() {
                        if this.conn.park(cx, true) {
                            this.state = State::Closed;
                            continue;
                        }
                        return Poll::Pending;
                    }
                    this.state = State::Closed;
                }
                State::Closed => return Poll::Ready(Ok(())),
            }
        }
    }
}

/// Reads and drops whatever is buffered. True once the peer closed its side
/// (or the read failed); false when it would block.
fn drain_until_eof(stream: &mut TcpStream, cx: &mut Context<'_>) -> bool {
    let mut scratch = [0u8; 8192];
    loop {
        let mut buf = ReadBuf::new(&mut scratch);
        match Pin::new(&mut *stream).poll_read(cx, &mut buf) {
            Poll::Ready(Ok(())) if buf.filled().is_empty() => return true,
            Poll::Ready(Ok(())) => {}
            Poll::Ready(Err(_)) => return true,
            Poll::Pending => return false,
        }
    }
}

// ---------------------------------------------------------------- one request

/// One request of a connection, as `web::entry` reports it to the
/// connection's deadlines. Outside a served connection (no connect info)
/// every report is a no-op.
pub struct Turn(Option<Open>);

struct Open {
    conn: Arc<Conn>,
    turn: u64,
    /// The request body, shared with the handler's side of it; None when
    /// the request has none.
    body: Option<Arc<Mutex<Body>>>,
    /// The connection closes after this answer whatever happens to the body
    /// (response.wantsClose, or a request older than HTTP/1.1).
    closing: bool,
    /// The client waits for `100 Continue` (`expects_continue`).
    expects_continue: bool,
    /// The method is CONNECT.
    connect: bool,
    /// HTTP/1.1 or later (ProtoAtLeast(1, 1)).
    http11: bool,
}

/// In a request's extensions: the head gate saw an absolute-form target
/// without a path (`GET http://host HTTP/1.1`). Go's r.URL.Path is "" there
/// and the mux answers with a 307 to "/"; the http crate reads the path as
/// "/".
#[derive(Clone, Copy)]
pub struct EmptyPath;

/// In a request's extensions: r.URL.RawQuery, when it has bytes the http
/// crate does not take and `Uri::query` has them escaped.
#[derive(Clone)]
pub struct RawQuery(pub Vec<u8>);

/// conn.serve (net/http server.go:2131): the request is given an
/// expectContinueReader. An HTTP/1.0 client's `Expect: 100-continue` changes
/// nothing. (Neither does one without a body; the callers look at that.)
pub(crate) fn expects_continue(request: &Request) -> bool {
    request.version() >= Version::HTTP_11
        && request
            .headers()
            .get(header::EXPECT)
            .is_some_and(|v| crate::conn_head::has_token(v.as_bytes(), b"100-continue"))
}

/// net/http's maxPostHandlerReadBytes: what the server reads of a body the
/// handler left unread before it answers, to keep the connection usable.
pub const MAX_POST_HANDLER_READ: u64 = 256 << 10;

fn lock_body(body: &Mutex<Body>) -> MutexGuard<'_, Body> {
    body.lock().unwrap_or_else(|e| e.into_inner())
}

impl Turn {
    /// The head is parsed: the write deadline starts, and the request body
    /// is watched for its end. Also puts the peer address where the handlers
    /// look for it.
    pub fn begin(request: &mut Request) -> Turn {
        let Some(ConnectInfo(peer)) = request.extensions().get::<ConnectInfo<Peer>>().cloned()
        else {
            return Turn(None);
        };
        request.extensions_mut().insert(ConnectInfo(peer.addr));
        let beside = peer.conn.take_beside();
        if beside.empty_path {
            request.extensions_mut().insert(EmptyPath);
        }
        if let Some(query) = beside.raw_query {
            request.extensions_mut().insert(RawQuery(query));
        }
        for (name, value) in beside.aside {
            request.headers_mut().append(name, value);
        }
        let turn = peer.conn.request_started();
        let body = if request.body().is_end_stream() {
            peer.conn.body_done(turn);
            None
        } else {
            let body = Arc::new(Mutex::new(std::mem::take(request.body_mut())));
            *request.body_mut() = Body::from_stream(RequestBody {
                body: body.clone(),
                conn: peer.conn.clone(),
                turn,
            });
            Some(body)
        };
        let first = |name| request.headers().get(name).map(HeaderValue::as_bytes);
        let closing = request.version() < Version::HTTP_11
            || first(header::CONNECTION).is_some_and(|v| {
                v.split(|b| *b == b',')
                    .any(|t| t.trim_ascii().eq_ignore_ascii_case(b"close"))
            });
        let connect = request.method() == axum::http::Method::CONNECT;
        let http11 = request.version() >= Version::HTTP_11;
        let expects_continue = expects_continue(request);
        Turn(Some(Open {
            conn: peer.conn,
            turn,
            body,
            closing,
            expects_continue,
            connect,
            http11,
        }))
    }

    /// A server without ReadTimeout and WriteTimeout: once the head is read
    /// (readRequest: hdrDeadline differs from wholeReqDeadline, which is
    /// zero) no deadline applies until the next request.
    pub fn clear_deadlines(&self) {
        if let Some(open) = &self.0 {
            let mut d = open.conn.lock();
            d.read = None;
            d.write = None;
        }
    }

    /// The response is a 101: gorilla's Upgrade clears the deadlines the
    /// server set (`netConn.SetDeadline(time.Time{})`).
    pub fn hijacked(&self) {
        if let Some(open) = &self.0 {
            open.conn.hijack();
        }
    }

    /// The response as hyper gets it: the request ends when its last byte
    /// is on the socket.
    ///
    /// First, what chunkWriter.writeHeader does with a request body the
    /// handler did not read to its end, when the connection is to stay
    /// open: up to 256 KiB of it is read and discarded before the answer
    /// goes out, however long the client takes to send it (the read
    /// deadline is the limit). A body known to be longer, one still waiting
    /// for `100 Continue`, and one whose rest cannot be read ("a read
    /// timeout, or corrupt chunked encoding") close the connection instead,
    /// and the answer says so. hyper alone answers at once and closes
    /// without the header.
    pub async fn respond(self, mut response: Response<Body>) -> Response<Body> {
        let Some(open) = self.0 else {
            return response;
        };
        let (conn, turn) = (open.conn, open.turn);
        let closes = |response: &Response<Body>| {
            open.closing
                || response
                    .headers()
                    .get(header::CONNECTION)
                    .is_some_and(|v| v.as_bytes() == b"close")
        };
        // "Don't reuse a connection after a CONNECT, even if we reject it"
        // (chunkWriter.writeHeader): no unread body is waited for, and the
        // answer says so unless it is a 2xx (or the request is HTTP/1.0).
        if open.connect {
            if open.http11 && !response.status().is_success() {
                response
                    .headers_mut()
                    .insert(header::CONNECTION, HeaderValue::from_static("close"));
            }
            return finish(response, conn, turn);
        }
        // doKeepAlives is false while the server shuts down: the answer
        // says `Connection: close` and no unread body is waited for.
        let mut close = conn.has_body_failed(turn) || conn.shutting_down();
        let unread = !close && !closes(&response) && !conn.is_body_done(turn);
        if let Some(body) = open.body.filter(|_| unread) {
            let rest = lock_body(&body).size_hint().exact();
            close = open.expects_continue
                || rest.is_some_and(|n| n >= MAX_POST_HANDLER_READ)
                || discard(body, &conn, turn).await;
        }
        if close {
            response
                .headers_mut()
                .insert(header::CONNECTION, HeaderValue::from_static("close"));
        }
        finish(response, conn, turn)
    }
}

/// The response goes to hyper: its request ends with its last byte.
fn finish(response: Response<Body>, conn: Arc<Conn>, turn: u64) -> Response<Body> {
    // A body of known length is a single frame (bytes, or nothing): hyper
    // buffers it together with the head, before it flushes the stream
    // again.
    if response.body().size_hint().exact().is_some() {
        conn.response_done(turn);
        return response;
    }
    // A streamed body ends when hyper drops it.
    let (parts, body) = response.into_parts();
    let body = Body::from_stream(ResponseBody {
        stream: body.into_data_stream(),
        _end: ResponseEnd { conn, turn },
    });
    Response::from_parts(parts, body)
}

/// `http.NewResponseController(w).SetWriteDeadline(time.Now().Add(by))` for
/// the request's response.
pub fn set_write_deadline(request: &Request, by: Duration) {
    if let Some(ConnectInfo(peer)) = request.extensions().get::<ConnectInfo<Peer>>() {
        peer.conn.set_write_deadline(by);
    }
}

/// True when a read of this request's body failed (the read deadline passed,
/// the framing was wrong). `read_body` hands a handler what arrived before
/// the failure, which is what a json.Decoder on r.Body works with; a handler
/// whose Go original reads the body with io.ReadAll gets an error there and
/// asks here.
pub fn body_failed(request: &Request) -> bool {
    request
        .extensions()
        .get::<ConnectInfo<Peer>>()
        .is_some_and(|ConnectInfo(peer)| peer.conn.lock().body_failed)
}

/// Reads what is left of a request body, up to 256 KiB. True when the
/// connection has to close: there was more, or the read failed.
async fn discard(body: Arc<Mutex<Body>>, conn: &Arc<Conn>, turn: u64) -> bool {
    use futures_util::StreamExt;
    let mut rest = RequestBody {
        body,
        conn: conn.clone(),
        turn,
    };
    let mut read = 0u64;
    while let Some(chunk) = rest.next().await {
        let Ok(chunk) = chunk else {
            return true;
        };
        read += chunk.len() as u64;
        if read > MAX_POST_HANDLER_READ {
            return true;
        }
    }
    false
}

/// The request body as a stream that reports its end. net/http reports EOF
/// with the body's last bytes (a Content-Length body) or after the last
/// chunk, and so does this. The body itself is shared with the request's
/// `Turn`, which reads on where the handler stopped.
struct RequestBody {
    body: Arc<Mutex<Body>>,
    conn: Arc<Conn>,
    turn: u64,
}

impl Stream for RequestBody {
    type Item = Result<Bytes, axum::Error>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        let mut body = lock_body(&this.body);
        loop {
            match ready!(Pin::new(&mut *body).poll_frame(cx)) {
                Some(Ok(frame)) => {
                    // Trailers are dropped, as Body::into_data_stream does.
                    if let Ok(data) = frame.into_data() {
                        if body.is_end_stream() {
                            this.conn.body_done(this.turn);
                        }
                        return Poll::Ready(Some(Ok(data)));
                    }
                }
                Some(Err(e)) => {
                    this.conn.body_failed(this.turn);
                    return Poll::Ready(Some(Err(e)));
                }
                None => {
                    this.conn.body_done(this.turn);
                    return Poll::Ready(None);
                }
            }
        }
    }
}

struct ResponseEnd {
    conn: Arc<Conn>,
    turn: u64,
}

impl Drop for ResponseEnd {
    fn drop(&mut self) {
        self.conn.response_done(self.turn);
    }
}

/// A streamed response body that reports when hyper is done with it.
struct ResponseBody {
    stream: BodyDataStream,
    _end: ResponseEnd,
}

impl Stream for ResponseBody {
    type Item = Result<Bytes, axum::Error>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Pin::new(&mut self.get_mut().stream).poll_next(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// Short deadlines with the server's proportions.
    const FAST: Timeouts = Timeouts {
        read: Duration::from_millis(400),
        write: Duration::from_millis(400),
        idle: Duration::from_millis(1600),
    };

    async fn pair_with(timeouts: Timeouts) -> (LingerStream, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let client = tokio::spawn(TcpStream::connect(addr));
        let (server, _) = listener.accept().await.unwrap();
        (
            LingerStream::new(server, timeouts, None),
            client.await.unwrap().unwrap(),
        )
    }

    async fn pair() -> (LingerStream, TcpStream) {
        pair_with(SERVER).await
    }

    /// `elapsed` is `want`, give or take the scheduler.
    fn near(elapsed: Duration, want: Duration) -> bool {
        elapsed + Duration::from_millis(30) >= want && elapsed < want + Duration::from_millis(350)
    }

    async fn read_some(server: &mut LingerStream) -> io::Result<usize> {
        let mut buf = [0u8; 64];
        server.read(&mut buf).await
    }

    /// A whole request and its response, as `web::entry` reports them.
    async fn serve_one(server: &mut LingerStream) {
        let turn = server.conn.request_started();
        server.conn.body_done(turn);
        server.write_all(b"HTTP/1.1 200 OK\r\n\r\n").await.unwrap();
        server.conn.response_done(turn);
        server.flush().await.unwrap();
    }

    #[tokio::test]
    async fn shutdown_ends_early_when_the_client_closes() {
        let (mut server, mut client) = pair().await;
        client.write_all(b"unread request bytes").await.unwrap();
        server.write_all(b"HTTP/1.1 401").await.unwrap();
        let reader = tokio::spawn(async move {
            let mut got = Vec::new();
            client.read_to_end(&mut got).await.unwrap();
            got
        });
        let started = std::time::Instant::now();
        server.shutdown().await.unwrap();
        assert!(started.elapsed() < RST_AVOIDANCE_DELAY);
        assert_eq!(reader.await.unwrap(), b"HTTP/1.1 401");
    }

    #[tokio::test]
    async fn shutdown_waits_at_most_the_delay_for_a_silent_client() {
        let (mut server, _client) = pair().await;
        let started = std::time::Instant::now();
        server.shutdown().await.unwrap();
        let waited = started.elapsed();
        assert!(waited >= RST_AVOIDANCE_DELAY - Duration::from_millis(20));
        assert!(waited < RST_AVOIDANCE_DELAY * 4);
    }

    #[tokio::test]
    async fn accepted_sockets_have_nodelay() {
        let (mut listener, _handle) =
            LingerListener::new(TcpListener::bind("127.0.0.1:0").await.unwrap());
        let addr = listener.local_addr().unwrap();
        let client = tokio::spawn(TcpStream::connect(addr));
        let (server, _) = listener.accept().await;
        assert!(server.inner.nodelay().unwrap());
        drop(client);
    }

    #[tokio::test]
    async fn the_first_request_has_the_read_timeout_from_the_accept() {
        let started = Instant::now();
        let (mut server, mut client) = pair_with(FAST).await;
        // Bytes that arrive do not move the deadline (the head gate holds
        // an unfinished head back).
        tokio::time::sleep(Duration::from_millis(150)).await;
        client.write_all(b"GET / HTTP/1.1\r\n").await.unwrap();
        let err = read_some(&mut server).await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(
            near(started.elapsed(), FAST.read),
            "{:?}",
            started.elapsed()
        );
        // And it stays expired: a later read fails at once.
        let again = Instant::now();
        assert!(read_some(&mut server).await.is_err());
        assert!(again.elapsed() < Duration::from_millis(100));
    }

    #[tokio::test]
    async fn the_read_deadline_covers_the_body_and_ends_with_it() {
        // A body that is still arriving keeps the deadline of its request.
        let started = Instant::now();
        let (mut server, _client) = pair_with(FAST).await;
        server.conn.request_started();
        let err = read_some(&mut server).await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(
            near(started.elapsed(), FAST.read),
            "{:?}",
            started.elapsed()
        );
        // A body at EOF clears it: the handler may take its time.
        let (mut server, _client) = pair_with(FAST).await;
        let turn = server.conn.request_started();
        server.conn.body_done(turn);
        let read = tokio::time::timeout(FAST.read * 2, read_some(&mut server)).await;
        assert!(read.is_err(), "the read should still be waiting");
    }

    #[tokio::test]
    async fn the_idle_wait_starts_when_the_response_is_flushed() {
        let (mut server, mut client) = pair_with(FAST).await;
        serve_one(&mut server).await;
        let flushed = Instant::now();
        // Three bytes do not end the idle wait (Peek(4)).
        server.gate.reader = HeadReader::next(false);
        tokio::time::sleep(Duration::from_millis(100)).await;
        client.write_all(b"GET").await.unwrap();
        let err = read_some(&mut server).await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(
            near(flushed.elapsed(), FAST.idle),
            "{:?}",
            flushed.elapsed()
        );
    }

    #[tokio::test]
    async fn four_bytes_start_the_next_request() {
        let (mut server, mut client) = pair_with(FAST).await;
        serve_one(&mut server).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        client.write_all(b"GET ").await.unwrap();
        let began = Instant::now();
        // "GET " is a request line to Go when the deadline passes: a 400.
        assert_eq!(read_some(&mut server).await.unwrap(), 0);
        assert!(near(began.elapsed(), FAST.read), "{:?}", began.elapsed());
    }

    #[tokio::test]
    async fn the_idle_deadline_fires_for_a_read_that_was_already_waiting() {
        // hyper's EOF watch: a read pending since before the response ended
        // is not polled again when the connection goes idle.
        let (server, _client) = pair_with(FAST).await;
        let conn = server.conn.clone();
        let turn = conn.request_started();
        conn.body_done(turn);
        let (mut rd, mut wr) = tokio::io::split(server);
        let flushed = Instant::now();
        let mut buf = [0u8; 8];
        let (read, ()) = tokio::join!(rd.read(&mut buf), async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            conn.response_done(turn);
            wr.flush().await.unwrap();
        });
        assert_eq!(read.unwrap_err().kind(), io::ErrorKind::TimedOut);
        let want = FAST.idle + Duration::from_millis(50);
        assert!(near(flushed.elapsed(), want), "{:?}", flushed.elapsed());
    }

    #[tokio::test]
    async fn bytes_of_a_pipelined_request_start_its_deadline_at_the_flush() {
        let (server, mut client) = pair_with(FAST).await;
        let turn = server.conn.request_started();
        server.conn.body_done(turn);
        client.write_all(b"GET /next HTTP/1.1\r\n").await.unwrap();
        // hyper's read while the handler runs: the gate holds the bytes.
        let conn = server.conn.clone();
        let (mut rd, mut wr) = tokio::io::split(server);
        let mut buf = [0u8; 64];
        let read = tokio::time::timeout(Duration::from_millis(100), rd.read(&mut buf)).await;
        assert!(read.is_err(), "an unfinished head is held back");
        let mut flushed = Instant::now();
        let (read, ()) = tokio::join!(rd.read(&mut buf), async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            conn.response_done(turn);
            wr.flush().await.unwrap();
            flushed = Instant::now();
        });
        let err = read.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(
            near(flushed.elapsed(), FAST.read),
            "{:?}",
            flushed.elapsed()
        );
    }

    #[tokio::test]
    async fn the_write_deadline_runs_from_the_head_to_the_flush() {
        // A reader that stopped reading: the blocked write fails on time.
        let (mut server, _client) = pair_with(FAST).await;
        server.conn.request_started();
        let started = Instant::now();
        let chunk = vec![0u8; 256 << 10];
        let err = loop {
            if let Err(e) = server.write_all(&chunk).await {
                break e;
            }
        };
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(
            near(started.elapsed(), FAST.write),
            "{:?}",
            started.elapsed()
        );

        // A handler that answers late: the write fails at once.
        let (mut server, _client) = pair_with(FAST).await;
        server.conn.request_started();
        tokio::time::sleep(FAST.write + Duration::from_millis(50)).await;
        let err = server
            .write_all(b"HTTP/1.1 200 OK\r\n\r\n")
            .await
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);

        // Between requests there is no write deadline.
        let (mut server, _client) = pair_with(FAST).await;
        serve_one(&mut server).await;
        assert!(server.conn.write_deadline().is_none());

        // A handler can move it (ResponseController.SetWriteDeadline).
        let (mut server, _client) = pair_with(FAST).await;
        server.conn.request_started();
        server.conn.set_write_deadline(FAST.write * 4);
        tokio::time::sleep(FAST.write + Duration::from_millis(50)).await;
        server.write_all(b"HTTP/1.1 200 OK\r\n\r\n").await.unwrap();
    }

    #[tokio::test]
    async fn a_hijacked_connection_has_no_deadlines() {
        let (mut server, mut client) = pair_with(FAST).await;
        let turn = server.conn.request_started();
        server.conn.hijack();
        // What the request reports afterwards changes nothing.
        server.conn.response_done(turn);
        server.flush().await.unwrap();
        tokio::time::sleep(FAST.read + Duration::from_millis(100)).await;
        server.write_all(b"frame").await.unwrap();
        let read = tokio::time::timeout(Duration::from_millis(200), read_some(&mut server)).await;
        assert!(read.is_err(), "the read should still be waiting");
        client.write_all(b"pong").await.unwrap();
        assert_eq!(read_some(&mut server).await.unwrap(), 4);
        assert!(server.conn.read_deadline().is_none());
        assert!(server.conn.write_deadline().is_none());
    }

    #[tokio::test]
    async fn a_late_report_does_not_touch_the_next_request() {
        let (mut server, _client) = pair_with(FAST).await;
        let first = server.conn.request_started();
        serve_one_after(&mut server, first).await;
        let second = server.conn.request_started();
        assert_ne!(first, second);
        // The first request's body ends (in a task that outlived it).
        server.conn.body_done(first);
        server.conn.response_done(first);
        server.flush().await.unwrap();
        assert!(server.conn.read_deadline().is_some());
        assert!(server.conn.write_deadline().is_some());
    }

    /// The response of a request already started; its body is left unread.
    async fn serve_one_after(server: &mut LingerStream, turn: u64) {
        server.conn.response_done(turn);
        server.flush().await.unwrap();
    }

    // ------------------------------------------------ Shutdown and Close

    #[test]
    fn close_idle_conns_rules() {
        use AtShutdown::*;
        let now = 1_000;
        assert_eq!(at_shutdown(ConnState::Idle, now, now), Close);
        assert_eq!(at_shutdown(ConnState::Active, now - 100, now), Wait);
        assert_eq!(at_shutdown(ConnState::Hijacked, now, now), Forget);
        // A connection that has not sent its first request is idle only
        // once it is over five seconds old, in whole seconds.
        assert_eq!(at_shutdown(ConnState::New, now, now), Wait);
        assert_eq!(at_shutdown(ConnState::New, now - 5, now), Wait);
        assert_eq!(at_shutdown(ConnState::New, now - 6, now), Close);
    }

    /// A server as main.rs runs it, with a handler shaped like web::entry:
    /// the turn begins, the body is read, the answer goes out through the
    /// turn. Returns its address and the http.Server handle.
    async fn serve() -> (std::net::SocketAddr, Handle) {
        let (listener, handle) =
            LingerListener::new(TcpListener::bind("127.0.0.1:0").await.unwrap());
        let addr = listener.local_addr().unwrap();
        let router = axum::Router::new().fallback(|mut request: Request| async move {
            let turn = Turn::begin(&mut request);
            let body = axum::body::to_bytes(std::mem::take(request.body_mut()), 1 << 20).await;
            let text = match body {
                Ok(b) => format!("got {}", b.len()),
                Err(_) => "body failed".to_string(),
            };
            turn.respond(Response::new(Body::from(text))).await
        });
        tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                router.into_make_service_with_connect_info::<Peer>(),
            )
            .await;
        });
        (addr, handle)
    }

    /// Reads until the peer closes; what arrived.
    async fn read_to_close(client: &mut TcpStream) -> String {
        let mut all = Vec::new();
        let _ = client.read_to_end(&mut all).await;
        String::from_utf8_lossy(&all).into_owned()
    }

    async fn read_answer(client: &mut TcpStream) -> String {
        let mut all = Vec::new();
        let mut buf = [0u8; 1024];
        while !String::from_utf8_lossy(&all).contains("got ") {
            match client.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => all.extend_from_slice(&buf[..n]),
            }
        }
        String::from_utf8_lossy(&all).into_owned()
    }

    #[tokio::test]
    async fn shutdown_closes_idle_connections_and_waits_for_requests() {
        let (addr, handle) = serve().await;
        // An idle keep-alive connection.
        let mut idle = TcpStream::connect(addr).await.unwrap();
        idle.write_all(b"GET / HTTP/1.1\r\nHost: x\r\n\r\n")
            .await
            .unwrap();
        let first = read_answer(&mut idle).await;
        assert!(first.starts_with("HTTP/1.1 200"), "{first}");
        assert!(
            !first.to_lowercase().contains("connection: close"),
            "{first}"
        );
        // A request whose body is still arriving.
        let mut slow = TcpStream::connect(addr).await.unwrap();
        slow.write_all(b"POST / HTTP/1.1\r\nHost: x\r\nContent-Length: 10\r\n\r\n12345")
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;

        let started = Instant::now();
        let stopping = handle.clone();
        let shutdown = tokio::spawn(async move { stopping.shutdown(Duration::from_secs(5)).await });
        // The idle one is closed at once, without a byte.
        let closed = tokio::time::timeout(Duration::from_secs(1), read_to_close(&mut idle)).await;
        assert_eq!(closed.as_deref(), Ok(""));
        // The listener is closed: nobody answers a new connection.
        let mut late =
            match tokio::time::timeout(Duration::from_secs(3), TcpStream::connect(addr)).await {
                Ok(Ok(late)) => Some(late),
                _ => None,
            };
        if let Some(late) = &mut late {
            let _ = late.write_all(b"GET / HTTP/1.1\r\nHost: x\r\n\r\n").await;
            let got = tokio::time::timeout(Duration::from_millis(300), read_answer(late)).await;
            assert!(
                !matches!(got.as_deref(), Ok(a) if a.contains("200")),
                "{got:?}"
            );
        }
        // Shutdown is still waiting for the request.
        assert!(!shutdown.is_finished());
        slow.write_all(b"67890").await.unwrap();
        // Its answer says the connection closes (doKeepAlives is false).
        let answer = read_to_close(&mut slow).await;
        assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
        assert!(
            answer.to_lowercase().contains("connection: close"),
            "{answer}"
        );
        assert!(answer.ends_with("got 10"), "{answer}");
        assert!(shutdown.await.unwrap(), "Shutdown returns nil");
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "{:?}",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn shutdown_gives_up_at_its_deadline_and_close_drops_the_rest() {
        let (addr, handle) = serve().await;
        let mut stuck = TcpStream::connect(addr).await.unwrap();
        stuck
            .write_all(b"POST / HTTP/1.1\r\nHost: x\r\nContent-Length: 10\r\n\r\n12345")
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        let started = Instant::now();
        // context deadline exceeded, at the deadline.
        assert!(!handle.shutdown(Duration::from_millis(600)).await);
        assert!(
            near(started.elapsed(), Duration::from_millis(600)),
            "{:?}",
            started.elapsed()
        );
        // The request is still open until Close.
        let mut buf = [0u8; 16];
        let open = tokio::time::timeout(Duration::from_millis(150), stuck.read(&mut buf)).await;
        assert!(
            open.is_err(),
            "nothing happens to the connection before Close"
        );
        handle.close();
        let closed = tokio::time::timeout(Duration::from_secs(1), read_to_close(&mut stuck)).await;
        assert_eq!(closed.as_deref(), Ok(""), "closed without an answer");
    }

    #[tokio::test]
    async fn shutdown_keeps_a_new_connection_and_leaves_a_hijacked_one_alone() {
        let server = Arc::new(Server::default());
        let handle = Handle(server.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        // A hijacked connection (a WebSocket): not the server's.
        let hijacked_client = tokio::spawn(TcpStream::connect(addr));
        let (inner, _) = listener.accept().await.unwrap();
        let mut hijacked = LingerStream::new(inner, FAST, Some(&server));
        let mut hijacked_client = hijacked_client.await.unwrap().unwrap();
        hijacked.conn.request_started();
        hijacked.conn.hijack();
        // A connection that has sent nothing yet.
        let fresh_client = tokio::spawn(TcpStream::connect(addr));
        let (inner, _) = listener.accept().await.unwrap();
        let fresh = LingerStream::new(inner, FAST, Some(&server));
        let _fresh_client = fresh_client.await.unwrap().unwrap();
        // No accept loop holds this server's listener.
        server.listener_gone.send_replace(true);

        // The new connection is under five seconds old: Shutdown waits for
        // it to the deadline.
        assert!(!handle.shutdown(Duration::from_millis(300)).await);
        assert!(!fresh.conn.is_killed());
        assert!(fresh.conn.shutting_down());
        // Close drops it and leaves the hijacked one working.
        handle.close();
        assert!(fresh.conn.is_killed());
        assert!(!hijacked.conn.is_killed());
        hijacked.write_all(b"frame").await.unwrap();
        hijacked.flush().await.unwrap();
        let mut buf = [0u8; 5];
        hijacked_client.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"frame");
        // With only hijacked connections left, Shutdown is done at once.
        let started = Instant::now();
        assert!(handle.shutdown(Duration::from_secs(5)).await);
        assert!(started.elapsed() < Duration::from_millis(200));
    }

    #[tokio::test]
    async fn accepted_sockets_have_go_keep_alive() {
        let (server, _client) = pair().await;
        let sock = socket2::SockRef::from(&server.inner);
        assert!(sock.keepalive().unwrap());
        assert_eq!(sock.tcp_keepalive_retries().unwrap(), KEEP_ALIVE_COUNT);
    }

    /// The head gate (conn_head): a refused head gets Go's raw answer and
    /// the connection reads as ended; an accepted one goes on, rewritten
    /// where hyper would read it differently, and its body after it.
    #[tokio::test]
    async fn the_head_gate_answers_and_rewrites_as_go_reads() {
        let (mut server, mut client) = pair().await;
        client
            .write_all(b"G(T / HTTP/1.1\r\nHost: x\r\n\r\n")
            .await
            .unwrap();
        assert_eq!(read_some(&mut server).await.unwrap(), 0);
        drop(server);
        let mut got = Vec::new();
        client.read_to_end(&mut got).await.unwrap();
        assert_eq!(got, crate::conn_head::Refusal::BadRequest.answer());

        let (mut server, mut client) = pair().await;
        client
            .write_all(
                b"POST /a HTTP/1.2\r\nHost: x\r\nX-A: a\r\n b\r\nContent-Length: 2\r\n\r\nhi",
            )
            .await
            .unwrap();
        let mut got = Vec::new();
        let mut buf = [0u8; 256];
        while !got.ends_with(b"hi") {
            let n = server.read(&mut buf).await.unwrap();
            got.extend_from_slice(&buf[..n]);
        }
        assert_eq!(
            got,
            b"POST /a HTTP/1.1\r\nHost: x\r\nX-A: a b\r\nContent-Length: 2\r\n\r\nhi"
        );
        // A pipelined head that is refused waits for the answer in hand.
        client.write_all(b"BAD\r\n\r\n").await.unwrap();
        let held = tokio::time::timeout(Duration::from_millis(200), read_some(&mut server)).await;
        assert!(held.is_err(), "the refusal waits for the first answer");
    }

    /// conn.serve reads one request at a time: the second head is not handed
    /// on, nor what goes beside it, before the first answer is out; and a
    /// refusal comes after every answer owed.
    #[tokio::test]
    async fn the_next_head_waits_for_the_answer() {
        let (mut server, mut client) = pair().await;
        let lines = "X-A: a\r\n".repeat(150);
        let sent = format!(
            "GET http://x HTTP/1.1\r\nHost: x\r\n\r\nGET /b HTTP/1.1\r\nHost: x\r\n{lines}\r\nBAD\r\n\r\n"
        );
        client.write_all(sent.as_bytes()).await.unwrap();
        let mut buf = [0u8; 4096];
        for (head, empty_path, aside) in [
            ("GET / HTTP/1.1\r\nHost: x\r\n\r\n", true, 0),
            ("GET /b HTTP/1.1\r\nHost: x\r\n\r\n", false, 150),
        ] {
            let n = server.read(&mut buf).await.unwrap();
            assert_eq!(std::str::from_utf8(&buf[..n]), Ok(head));
            // hyper reads on before the request's service has begun.
            let ahead = tokio::time::timeout(Duration::from_millis(100), server.read(&mut buf));
            assert!(ahead.await.is_err(), "{head}: the next head waits");
            let beside = server.conn.take_beside();
            assert_eq!(beside.empty_path, empty_path);
            assert_eq!(beside.aside.len(), aside);
            serve_one(&mut server).await;
        }
        assert_eq!(server.read(&mut buf).await.unwrap(), 0);
        drop(server);
        let mut got = Vec::new();
        client.read_to_end(&mut got).await.unwrap();
        let mut want = b"HTTP/1.1 200 OK\r\n\r\n".repeat(2);
        want.extend(Refusal::BadRequest.answer());
        assert_eq!(got, want);
    }

    /// Bytes of a next head that came in one read with the request before it
    /// count for its deadline: 15 s from the answer, not the idle 60 s.
    #[tokio::test]
    async fn half_a_next_head_in_the_same_read_has_the_read_timeout() {
        let (mut server, mut client) = pair_with(FAST).await;
        client
            .write_all(b"GET / HTTP/1.1\r\nHost: x\r\n\r\nGET /b HTTP/1.1\r\nHo")
            .await
            .unwrap();
        let mut buf = [0u8; 64];
        assert_eq!(server.read(&mut buf).await.unwrap(), 27);
        serve_one(&mut server).await;
        let began = Instant::now();
        // The line that was cut short is answered, a 400.
        assert_eq!(server.read(&mut buf).await.unwrap(), 0);
        assert!(near(began.elapsed(), FAST.read), "{:?}", began.elapsed());
    }

    /// A head that arrives a byte at a time is judged as one that came
    /// whole, wherever the pieces end: accepted, folded, or refused.
    #[tokio::test]
    async fn a_head_in_single_bytes_is_judged_like_a_whole_one() {
        let (mut server, mut client) = pair().await;
        client.set_nodelay(true).unwrap();
        let send = tokio::spawn(async move {
            for b in b"GET /a HTTP/1.1\r\nHost: x\r\nX-A: a\r\n b\r\n\r\n" {
                client.write_all(&[*b]).await.unwrap();
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            client
        });
        let want = b"GET /a HTTP/1.1\r\nHost: x\r\nX-A: a b\r\n\r\n";
        let mut got = Vec::new();
        let mut buf = [0u8; 256];
        while got.len() < want.len() {
            let n = server.read(&mut buf).await.unwrap();
            assert!(n > 0);
            got.extend_from_slice(&buf[..n]);
        }
        assert_eq!(got, want);
        drop(send.await.unwrap());

        // A line with no colon is refused as soon as it ends.
        let (mut server, mut client) = pair().await;
        client.set_nodelay(true).unwrap();
        let send = tokio::spawn(async move {
            for b in b"GET /a HTTP/1.1\r\nHost\r\n" {
                client.write_all(&[*b]).await.unwrap();
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            let mut got = Vec::new();
            client.read_to_end(&mut got).await.unwrap();
            got
        });
        assert_eq!(read_some(&mut server).await.unwrap(), 0);
        drop(server);
        assert_eq!(
            send.await.unwrap(),
            crate::conn_head::Refusal::BadRequest.answer()
        );
    }

    /// The header lines that went around hyper are on the request.
    #[tokio::test]
    async fn lines_put_aside_are_back_on_the_request() {
        let conn = Arc::new(Conn::new(SERVER, None));
        let name = axum::http::HeaderName::from_static("x-one");
        conn.set_beside(Beside {
            aside: vec![
                (name.clone(), HeaderValue::from_static("1")),
                (name, HeaderValue::from_static("2")),
            ],
            ..Beside::default()
        });
        let mut request = Request::new(Body::empty());
        request.extensions_mut().insert(ConnectInfo(Peer {
            addr: SocketAddr::from(([127, 0, 0, 1], 1)),
            conn: conn.clone(),
        }));
        let _turn = Turn::begin(&mut request);
        let values: Vec<_> = request.headers().get_all("x-one").iter().collect();
        assert_eq!(values, ["1", "2"]);
        assert!(conn.take_beside().aside.is_empty(), "taken once");
    }

    #[test]
    fn the_chunked_framing_is_followed_to_its_end() {
        let body = b"5;ext=1\r\nhello\r\n10\r\n0123456789abcdef\r\n0\r\nX-T: v\r\n\r\nGET /next";
        let end = body.len() - b"GET /next".len();
        // In one piece, and a byte at a time.
        let mut chunk = Chunk::new();
        assert_eq!(chunk.advance(body), end);
        assert_eq!(chunk, Chunk::Done);
        let mut chunk = Chunk::new();
        let mut taken = 0;
        for b in body.iter() {
            taken += chunk.advance(std::slice::from_ref(b));
        }
        assert_eq!(taken, end);
        let mut chunk = Chunk::new();
        chunk.advance(b"zz\r\n");
        assert_eq!(chunk, Chunk::Bad);
    }

    /// A pipelined head after a chunked body, split across reads, reaches
    /// hyper whole.
    #[tokio::test]
    async fn a_head_after_a_chunked_body_is_judged_from_its_start() {
        let (mut server, mut client) = pair().await;
        client
            .write_all(b"POST /a HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nhi\r\n0\r\n\r\nGET /x HTTP/1.1\r\nHo")
            .await
            .unwrap();
        let mut got = Vec::new();
        let mut buf = [0u8; 256];
        while !got.ends_with(b"0\r\n\r\n") {
            let n = server.read(&mut buf).await.unwrap();
            got.extend_from_slice(&buf[..n]);
        }
        let turn = server.conn.request_started();
        server.conn.body_done(turn);
        server.write_all(b"HTTP/1.1 200 OK\r\n\r\n").await.unwrap();
        server.conn.response_done(turn);
        server.flush().await.unwrap();
        client.write_all(b"st: x\r\n\r\n").await.unwrap();
        let mut next = Vec::new();
        while !next.ends_with(b"\r\n\r\n") {
            let n = server.read(&mut buf).await.unwrap();
            assert!(n > 0);
            next.extend_from_slice(&buf[..n]);
        }
        assert_eq!(next, b"GET /x HTTP/1.1\r\nHost: x\r\n\r\n");
    }
}
