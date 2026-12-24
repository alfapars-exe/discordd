//! The private socket of the bridge: `POST /run` for `hichat-media-exec`
//! (Broker.ExecutorHandler behind musicWorkerBridge's http.Server).
//!
//! Its only client is that helper, which sends one request per connection
//! (DisableKeepAlives) with a Content-Length. So the HTTP here is written
//! out: every answer closes its connection, and a chunked request body is
//! refused, where net/http would read on. What it gains is what the
//! handler needs and a framework hides: a write that a cancelled job ends
//! at once, a stream cut without its last chunk, and a trailer.

use super::super::ctx::CancelToken;
use super::broker::{ATTACH_TIMEOUT, Broker, CONTROL_BYTES, Event};
use super::{Operation, Request, safe_code};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// http.Server's ReadHeaderTimeout and ReadTimeout.
const READ_TIMEOUT: Duration = Duration::from_secs(5);
/// MaxHeaderBytes and the 4096 bytes of slop net/http adds.
const HEAD_BYTES: usize = 8192 + 4096;
/// A handler's answer up to this size gets a Content-Length from net/http.
const SMALL_ANSWER: usize = 2048;

// ---------------------------------------------------------------- the socket

pub(super) enum ListenError {
    Listen,
    #[cfg(unix)]
    Restrict,
}

/// os.MkdirTemp("", "hichat-music-"): for this user alone.
pub(super) fn make_dir() -> io::Result<PathBuf> {
    let root = std::env::temp_dir();
    let mut tries = 0;
    loop {
        let mut n = [0u8; 4];
        getrandom::fill(&mut n).map_err(io::Error::other)?;
        let dir = root.join(format!("hichat-music-{}", u32::from_le_bytes(n)));
        let builder = {
            #[cfg_attr(not(unix), allow(unused_mut))]
            let mut b = std::fs::DirBuilder::new();
            #[cfg(unix)]
            std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
            b
        };
        tries += 1;
        match builder.create(&dir) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && tries < 10000 => {}
            r => return r.map(|()| dir),
        }
    }
}

/// Accept's temporary errors, after which http.Server.Serve goes on:
/// interrupted, aborted by the peer, out of descriptors.
#[cfg(unix)]
fn temporary(e: &io::Error) -> bool {
    use io::ErrorKind::{ConnectionAborted, Interrupted, TimedOut, WouldBlock};
    const ENFILE: i32 = 23;
    const EMFILE: i32 = 24;
    matches!(
        e.kind(),
        Interrupted | ConnectionAborted | TimedOut | WouldBlock
    ) || matches!(e.raw_os_error(), Some(ENFILE | EMFILE))
}

fn stopped() {
    // No request data and no secret enters this record.
    crate::logx::Rec::error("boot", "private music executor stopped").log();
}

#[cfg(unix)]
pub(super) struct Listener(tokio::net::UnixListener);

#[cfg(unix)]
pub(super) fn listen(path: &Path) -> Result<Listener, ListenError> {
    use std::os::unix::fs::PermissionsExt;
    let l = tokio::net::UnixListener::bind(path).map_err(|_| ListenError::Listen)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
        .map_err(|_| ListenError::Restrict)?;
    Ok(Listener(l))
}

/// The accept loop is not waiting in a system call here.
#[cfg(unix)]
pub(super) fn wake(_path: &Path) {}

#[cfg(unix)]
impl Listener {
    pub(super) async fn serve(self, broker: Arc<Broker>, stop: CancelToken) {
        let mut pause = Duration::from_millis(5);
        loop {
            let accepted = tokio::select! {
                biased;
                _ = stop.cancelled() => return,
                r = self.0.accept() => r,
            };
            match accepted {
                Ok((io, _)) => {
                    pause = Duration::from_millis(5);
                    spawn(broker.clone(), stop.clone(), io);
                }
                Err(e) if temporary(&e) => {
                    tokio::time::sleep(pause).await;
                    pause = (pause * 2).min(Duration::from_secs(1));
                }
                Err(_) => return stopped(),
            }
        }
    }
}

/// Windows has Unix sockets, and neither std nor tokio a listener for them:
/// a thread accepts, and [`wake`] ends its last wait.
#[cfg(windows)]
pub(super) struct Listener(socket2::Socket);

#[cfg(windows)]
fn unix_socket() -> io::Result<socket2::Socket> {
    socket2::Socket::new(socket2::Domain::UNIX, socket2::Type::STREAM, None)
}

#[cfg(windows)]
pub(super) fn listen(path: &Path) -> Result<Listener, ListenError> {
    let bound = || {
        let s = unix_socket()?;
        s.bind(&socket2::SockAddr::unix(path)?)?;
        s.listen(128)?;
        Ok(Listener(s))
    };
    bound().map_err(|_: io::Error| ListenError::Listen)
}

/// A connection to the private socket.
#[cfg(windows)]
pub(super) fn connect(path: &Path) -> io::Result<socket2::Socket> {
    let s = unix_socket()?;
    s.connect(&socket2::SockAddr::unix(path)?)?;
    Ok(s)
}

#[cfg(windows)]
pub(super) fn wake(path: &Path) {
    let _ = connect(path);
}

/// The socket as tokio's stream: to the system both are stream sockets.
#[cfg(windows)]
pub(super) fn stream(s: socket2::Socket) -> io::Result<tokio::net::TcpStream> {
    s.set_nonblocking(true)?;
    tokio::net::TcpStream::from_std(s.into())
}

#[cfg(windows)]
impl Listener {
    pub(super) async fn serve(self, broker: Arc<Broker>, stop: CancelToken) {
        let over = stop.clone();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let thread = std::thread::Builder::new()
            .name("music-executor".into())
            .spawn(move || {
                loop {
                    let r = self.0.accept();
                    let failed = r.is_err();
                    if over.is_cancelled() || tx.send(r).is_err() || failed {
                        return;
                    }
                }
            });
        if thread.is_err() {
            return stopped();
        }
        loop {
            let accepted = tokio::select! {
                biased;
                _ = stop.cancelled() => return,
                r = rx.recv() => r,
            };
            match accepted {
                Some(Ok((s, _))) => {
                    if let Ok(io) = stream(s) {
                        spawn(broker.clone(), stop.clone(), io);
                    }
                }
                _ => return stopped(),
            }
        }
    }
}

fn spawn<S>(broker: Arc<Broker>, stop: CancelToken, io: S)
where
    S: AsyncRead + AsyncWrite + Send + 'static,
{
    tokio::spawn(async move {
        tokio::select! {
            biased;
            // server.Close.
            _ = stop.cancelled() => {}
            _ = serve(broker, io) => {}
        }
    });
}

// ---------------------------------------------------------------- one request

/// An answer that is written whole.
struct Answer {
    status: &'static str,
    content_type: &'static str,
    extra: &'static str,
    body: Vec<u8>,
}

fn plain(status: &'static str, text: &str) -> Answer {
    Answer {
        status,
        content_type: "text/plain; charset=utf-8",
        extra: "X-Content-Type-Options: nosniff\r\n",
        body: format!("{text}\n").into_bytes(),
    }
}

/// writeError.
fn failure(code: &str) -> Answer {
    Answer {
        status: match code {
            "invalid_request" => "400 Bad Request",
            "offline" | "busy" => "503 Service Unavailable",
            _ => "502 Bad Gateway",
        },
        content_type: "application/json",
        extra: "",
        body: format!("{{\"code\":\"{}\"}}\n", safe_code(code)).into_bytes(),
    }
}

impl Answer {
    fn bytes(&self) -> Vec<u8> {
        let mut out = format!("HTTP/1.1 {}\r\n", self.status);
        if !self.content_type.is_empty() {
            out += &format!("Content-Type: {}\r\n", self.content_type);
        }
        out += self.extra;
        out += &format!(
            "Content-Length: {}\r\nConnection: close\r\n\r\n",
            self.body.len()
        );
        let mut out = out.into_bytes();
        out.extend(&self.body);
        out
    }
}

/// The request's body, or the answer to a request that has none for us;
/// None for a connection that ended or was too slow.
async fn read_request<S: AsyncRead + Unpin>(io: &mut S) -> Option<Result<Vec<u8>, Answer>> {
    let mut buf = Vec::new();
    let end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
        if buf.len() > HEAD_BYTES {
            let status = "431 Request Header Fields Too Large";
            return Some(Err(plain(status, status)));
        }
        if io.read_buf(&mut buf).await.ok()? == 0 {
            return None;
        }
    };
    let mut body = buf.split_off(end);
    let head = String::from_utf8_lossy(&buf).into_owned();
    let mut lines = head.split("\r\n");
    let bad = || Some(Err(plain("400 Bad Request", "400 Bad Request")));
    let mut first = lines.next()?.split(' ');
    let (method, target, version) = (first.next()?, first.next(), first.next());
    let (Some(target), Some("HTTP/1.1" | "HTTP/1.0")) = (target, version) else {
        return bad();
    };
    let header = |name: &str| {
        head.split("\r\n")
            .skip(1)
            .filter_map(|l| l.split_once(':'))
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.trim())
    };
    let length = match header("content-length").map(str::parse::<usize>) {
        None => 0,
        Some(Ok(n)) => n,
        Some(Err(_)) => return bad(),
    };
    if target.split('?').next() != Some("/run") {
        return Some(Err(plain("404 Not Found", "404 page not found")));
    }
    if method != "POST" {
        let mut res = plain("405 Method Not Allowed", "Method Not Allowed");
        res.extra = "Allow: POST\r\nX-Content-Type-Options: nosniff\r\n";
        return Some(Err(res));
    }
    // http.MaxBytesReader, and a body this server does not read.
    if length > CONTROL_BYTES || header("transfer-encoding").is_some() {
        return Some(Err(failure("invalid_request")));
    }
    while body.len() < length {
        if io.read_buf(&mut body).await.ok()? == 0 {
            return None;
        }
    }
    body.truncate(length);
    Some(Ok(body))
}

/// One connection. Dropped at any point it releases its job.
pub(super) async fn serve<S: AsyncRead + AsyncWrite>(broker: Arc<Broker>, io: S) {
    let (mut r, mut w) = tokio::io::split(io);
    let request = match tokio::time::timeout(READ_TIMEOUT, read_request(&mut r)).await {
        Ok(Some(request)) => request,
        Ok(None) | Err(_) => return,
    };
    let last = match request
        .and_then(|body| Request::parse(&body).ok_or_else(|| failure("invalid_request")))
    {
        Ok(request) => match run(&broker, request, &mut r, &mut w).await {
            Some(last) => last,
            // Cut off: closing without the last chunk says so.
            None => return,
        },
        Err(answer) => answer.bytes(),
    };
    // The slot is free again before the client can see the end.
    if w.write_all(&last).await.is_ok() {
        let _ = w.shutdown().await;
    }
}

/// ExecutorHandler from its reservation on: what is left to write once the
/// job is released, or None when the stream must break off.
async fn run<R, W>(broker: &Arc<Broker>, request: Request, r: &mut R, w: &mut W) -> Option<Vec<u8>>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let audio = request.operation == Operation::Audio;
    let (reserved, mut events) = match broker.reserve(request) {
        Ok(reserved) => reserved,
        Err(code) => return Some(failure(code).bytes()),
    };
    let job = reserved.job.clone();
    // r.Context(): over when the client goes away.
    let gone = async {
        let mut b = [0u8; 512];
        while r.read(&mut b).await.is_ok_and(|n| n > 0) {}
        job.cancel.cancel();
        std::future::pending::<()>().await
    };
    let work = async {
        let network = || Some(failure("network").bytes());
        if job.send().await.is_err() {
            return network();
        }
        tokio::select! {
            biased;
            _ = job.attached.notified() => {}
            _ = job.cancel.cancelled() => return network(),
            _ = tokio::time::sleep(ATTACH_TIMEOUT) => return network(),
        }
        let mut metadata = Vec::new();
        let mut started = false;
        loop {
            let event = tokio::select! {
                biased;
                _ = job.cancel.cancelled() => None,
                event = events.recv() => event,
            };
            let out = match event {
                None if started => return None,
                None => return network(),
                Some(Event::Data(data)) if audio => {
                    let mut out = Vec::with_capacity(data.len() + 256);
                    if !started {
                        out.extend(STREAM_HEAD);
                        out.extend(b"Trailer: X-Music-Worker-Error\r\n\r\n");
                        started = true;
                    }
                    chunk(&mut out, &data);
                    out
                }
                Some(Event::Data(data)) => {
                    metadata.extend(data);
                    continue;
                }
                Some(Event::End("")) if started => return Some(b"0\r\n\r\n".to_vec()),
                Some(Event::End(code)) if started => {
                    let end = format!("0\r\nX-Music-Worker-Error: {code}\r\n\r\n");
                    return Some(end.into_bytes());
                }
                Some(Event::End("")) if metadata.len() <= SMALL_ANSWER => {
                    let answer = Answer {
                        status: "200 OK",
                        content_type: if audio {
                            ""
                        } else {
                            "application/octet-stream"
                        },
                        extra: "",
                        body: metadata,
                    };
                    return Some(answer.bytes());
                }
                Some(Event::End("")) => {
                    let mut out = [STREAM_HEAD, b"\r\n"].concat();
                    chunk(&mut out, &metadata);
                    started = true;
                    metadata.clear();
                    out
                }
                Some(Event::End(code)) => return Some(failure(code).bytes()),
            };
            // Paused playback fills the socket and holds this up; a lost
            // worker must not have to wait for the listener to resume.
            tokio::select! {
                biased;
                _ = job.cancel.cancelled() => return None,
                r = async { w.write_all(&out).await?; w.flush().await } => r.ok()?,
            }
            if !audio {
                return Some(b"0\r\n\r\n".to_vec());
            }
        }
    };
    let last = tokio::select! {
        last = work => last,
        _ = gone => None,
    };
    drop(reserved);
    last
}

const STREAM_HEAD: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nConnection: close\r\nTransfer-Encoding: chunked\r\n";

fn chunk(out: &mut Vec<u8>, data: &[u8]) {
    out.extend(format!("{:x}\r\n", data.len()).into_bytes());
    out.extend(data);
    out.extend(b"\r\n");
}
