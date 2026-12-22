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
    /// What to run when the request in hand is over: its response is on
    /// the socket, or the connection is gone ([`at_request_end`]).
    at_end: Option<Box<dyn FnOnce() + Send>>,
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
                at_end: None,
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
        let (read, write, at_end) = {
            let mut d = self.lock();
            d.killed = true;
            (d.read_waker.take(), d.write_waker.take(), d.at_end.take())
        };
        for waker in [read, write].into_iter().flatten() {
            waker.wake();
        }
        if let Some(f) = at_end {
            f();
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

    /// Runs `f` when the request in hand is over (see `Deadlines::at_end`);
    /// at once when it already is.
    fn at_request_end(&self, turn: u64, f: Box<dyn FnOnce() + Send>) {
        let mut d = self.lock();
        if d.turn == turn && d.phase == Phase::Request && !d.killed && !d.hijacked {
            let previous = d.at_end.replace(f);
            drop(d);
            if let Some(previous) = previous {
                previous();
            }
        } else {
            drop(d);
            f();
        }
    }

    /// The connection is gone (its stream was dropped).
    fn gone(&self) {
        let at_end = self.lock().at_end.take();
        if let Some(f) = at_end {
            f();
        }
    }

    /// readRequest returned: the head is parsed and the handler is about to
    /// run. Returns the request's turn for the later reports.
    pub fn request_started(&self) -> u64 {
        // A previous request's end that no flush reported.
        self.gone();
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
        let at_end = {
            let mut d = self.lock();
            d.hijacked = true;
            d.read = None;
            d.write = None;
            d.at_end.take()
        };
        if let Some(f) = at_end {
            f();
        }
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
    /// 15 s). Returns the new read deadline to arm.
    fn flushed(&self) -> Option<Instant> {
        let mut d = self.lock();
        if d.hijacked || !d.response_done || d.phase != Phase::Request {
            return None;
        }
        d.response_done = false;
        d.write = None;
        let now = Instant::now();
        if d.ahead >= PEEK {
            d.phase = Phase::Head;
            d.read = Some(now + d.timeouts.read);
        } else {
            d.phase = Phase::Idle;
            d.read = Some(now + d.timeouts.idle);
        }
        let (read, at_end) = (d.read, d.at_end.take());
        drop(d);
        if let Some(f) = at_end {
            f();
        }
        read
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
}

impl Drop for LingerStream {
    fn drop(&mut self) {
        if let (Some(id), Some(server)) = (self.tracked, &self.conn.server) {
            server.conns().remove(&id);
        }
        self.conn.gone();
    }
}

impl LingerStream {
    fn new(inner: TcpStream, timeouts: Timeouts, server: Option<&Arc<Server>>) -> Self {
        // newTCPConn: setNoDelay(fd, true).
        let _ = inner.set_nodelay(true);
        let conn = Arc::new(Conn::new(timeouts, server));
        let tracked = server.map(|s| s.track(&conn));
        LingerStream {
            inner,
            state: State::Open,
            conn,
            tracked,
            read_timer: None,
            write_timer: None,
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
        let deadline = this.conn.read_deadline();
        if deadline.is_some_and(|at| Instant::now() >= at) {
            return Poll::Ready(Err(timed_out()));
        }
        let before = buf.filled().len();
        match Pin::new(&mut this.inner).poll_read(cx, buf) {
            Poll::Ready(Ok(())) => {
                let n = buf.filled().len() - before;
                if n > 0 {
                    this.conn.received(n);
                }
                Poll::Ready(Ok(()))
            }
            Poll::Ready(Err(e)) => Poll::Ready(Err(e)),
            Poll::Pending => match deadline {
                Some(at) if arm(&mut this.read_timer, at, cx) => Poll::Ready(Err(timed_out())),
                _ if this.conn.park(cx, true) => Poll::Ready(Err(closed())),
                _ => Poll::Pending,
            },
        }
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
        if let Some(at) = this.conn.flushed() {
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
    /// `Expect: 100-continue`.
    expects_continue: bool,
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
        let expects_continue =
            first(header::EXPECT).is_some_and(|v| v.eq_ignore_ascii_case(b"100-continue"));
        Turn(Some(Open {
            conn: peer.conn,
            turn,
            body,
            closing,
            expects_continue,
        }))
    }

    /// Runs `f` once this request's response is on the socket
    /// (finishRequest), or when its connection goes away first. Outside a
    /// served connection it runs at once.
    pub fn at_end(&self, f: Box<dyn FnOnce() + Send>) {
        match &self.0 {
            Some(open) => open.conn.at_request_end(open.turn, f),
            None => f(),
        }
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
        // A body of known length is a single frame (bytes, or nothing):
        // hyper buffers it together with the head, before it flushes the
        // stream again.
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
        // Bytes that arrive do not move the deadline.
        tokio::time::sleep(Duration::from_millis(150)).await;
        client.write_all(b"GET / HT").await.unwrap();
        assert_eq!(read_some(&mut server).await.unwrap(), 8);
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
        tokio::time::sleep(Duration::from_millis(100)).await;
        client.write_all(b"GET").await.unwrap();
        assert_eq!(read_some(&mut server).await.unwrap(), 3);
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
        assert_eq!(read_some(&mut server).await.unwrap(), 4);
        let began = Instant::now();
        let err = read_some(&mut server).await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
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
        let (mut server, mut client) = pair_with(FAST).await;
        let turn = server.conn.request_started();
        server.conn.body_done(turn);
        client.write_all(b"GET /next").await.unwrap();
        assert_eq!(read_some(&mut server).await.unwrap(), 9);
        server.conn.response_done(turn);
        server.flush().await.unwrap();
        let flushed = Instant::now();
        let err = read_some(&mut server).await.unwrap_err();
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
    async fn a_request_end_is_reported_once_at_the_flush_or_when_the_connection_goes() {
        use std::sync::atomic::AtomicUsize;
        let count = Arc::new(AtomicUsize::new(0));
        let hook = |count: &Arc<AtomicUsize>| -> Box<dyn FnOnce() + Send> {
            let count = count.clone();
            Box::new(move || {
                count.fetch_add(1, Ordering::SeqCst);
            })
        };
        // finishRequest: not when the response is handed over, but when its
        // last byte is flushed.
        let (mut server, _client) = pair_with(FAST).await;
        let turn = server.conn.request_started();
        server.conn.at_request_end(turn, hook(&count));
        server.write_all(b"HTTP/1.1 200 OK\r\n\r\n").await.unwrap();
        assert_eq!(count.load(Ordering::SeqCst), 0);
        server.conn.response_done(turn);
        assert_eq!(count.load(Ordering::SeqCst), 0);
        server.flush().await.unwrap();
        assert_eq!(count.load(Ordering::SeqCst), 1);
        // Registered after the end: at once.
        server.conn.at_request_end(turn, hook(&count));
        assert_eq!(count.load(Ordering::SeqCst), 2);
        // The connection is closed under the request (Server.Close).
        let turn = server.conn.request_started();
        server.conn.at_request_end(turn, hook(&count));
        server.conn.kill();
        assert_eq!(count.load(Ordering::SeqCst), 3);
        server.conn.response_done(turn);
        assert!(server.flush().await.is_err());
        assert_eq!(count.load(Ordering::SeqCst), 3);
        // The stream is dropped under the request (the client went away).
        let (server, _client) = pair_with(FAST).await;
        let turn = server.conn.request_started();
        server.conn.at_request_end(turn, hook(&count));
        drop(server);
        assert_eq!(count.load(Ordering::SeqCst), 4);
        // A hijack ends the HTTP request too.
        let (server, _client) = pair_with(FAST).await;
        let turn = server.conn.request_started();
        server.conn.at_request_end(turn, hook(&count));
        server.conn.hijack();
        assert_eq!(count.load(Ordering::SeqCst), 5);
    }
}
