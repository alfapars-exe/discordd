//! net/http's closeWriteAndWait for every connection the server closes: send
//! FIN, then give the client up to rstAvoidanceDelay (500 ms) before the
//! socket goes away. Closing a socket that still has unread request bytes
//! makes the kernel answer with RST, and a client that is still uploading
//! (an unauthenticated upload past the 256 KiB discard limit, gate-body.mjs)
//! can then lose the response it has not read yet. Bytes that arrive during
//! the wait are discarded; the client closing its side ends the wait early.

use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::task::{Context, Poll, ready};
use std::time::Duration;

use axum::serve::Listener;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::Sleep;

/// net/http rstAvoidanceDelay.
const RST_AVOIDANCE_DELAY: Duration = Duration::from_millis(500);

pub struct LingerListener(pub TcpListener);

impl Listener for LingerListener {
    type Io = LingerStream;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        let (stream, addr) = Listener::accept(&mut self.0).await;
        // net's newTCPConn turns TCP_NODELAY on for every accepted socket.
        let _ = stream.set_nodelay(true);
        (
            LingerStream {
                inner: stream,
                state: State::Open,
            },
            addr,
        )
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        Listener::local_addr(&self.0)
    }
}

enum State {
    Open,
    Waiting(Pin<Box<Sleep>>),
    Closed,
}

pub struct LingerStream {
    inner: TcpStream,
    state: State,
}

impl AsyncRead for LingerStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for LingerStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        loop {
            match &mut this.state {
                State::Open => {
                    // A peer that is already gone has nothing left to protect.
                    if ready!(Pin::new(&mut this.inner).poll_shutdown(cx)).is_err() {
                        this.state = State::Closed;
                        continue;
                    }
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
                    ready!(sleep.as_mut().poll(cx));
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

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    async fn pair() -> (LingerStream, TcpStream) {
        let mut listener = LingerListener(TcpListener::bind("127.0.0.1:0").await.unwrap());
        let addr = listener.local_addr().unwrap();
        let client = tokio::spawn(TcpStream::connect(addr));
        let (server, _) = listener.accept().await;
        (server, client.await.unwrap().unwrap())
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
}
