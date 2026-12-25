//! What pgx does for a connection and sqlx has no option for. The patched
//! sqlx-core (vendor/README.md) calls the functions `install` gives it.

use rustls::client::ResolvesClientCert;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::sign::CertifiedKey;
use sqlx::Row;
use sqlx::postgres::{PgConnectOptions, PgConnection, PgPoolOptions};
use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;
use tokio::net::{TcpSocket, TcpStream};

/// What the DSN says and `PgConnectOptions` has no field for.
#[derive(Clone, Copy, Default)]
pub struct Settings {
    /// connect_timeout: the limit of a dial to one address. None is none:
    /// only `db::CONNECT_TIMEOUT` ends it then.
    pub dial_timeout: Option<Duration>,
    /// target_session_attrs=read-write or primary: a question to the server,
    /// and the answer that refuses the connection.
    pub unwanted: Option<(&'static str, &'static str)>,
}

/// By the server's host and port, all that sqlx tells `dial`.
static SETTINGS: LazyLock<Mutex<HashMap<(String, u16), Settings>>> = LazyLock::new(Mutex::default);

/// Before the first connection with these options. (`pgconfig` makes them
/// all.)
pub fn install(options: &PgConnectOptions, settings: Settings) {
    let _ = sqlx::__rt::CLIENT_AUTH.set(client_auth);
    let _ = sqlx::__rt::SERVER_AUTH.set(crate::pgroots::server_auth);
    let _ = sqlx::__rt::DIAL.set(dial);
    let server = (options.get_host().to_string(), options.get_port());
    let mut all = SETTINGS.lock().unwrap_or_else(|e| e.into_inner());
    all.insert(server, settings);
}

fn settings(host: &str, port: u16) -> Settings {
    let all = SETTINGS.lock().unwrap_or_else(|e| e.into_inner());
    all.get(&(host.to_string(), port))
        .copied()
        .unwrap_or_default()
}

// ----------------------------------------------------------- ValidateConnect

/// pgconn's ValidateConnect, for a connection just opened with `options`.
pub async fn validate(
    options: &PgConnectOptions,
    conn: &mut PgConnection,
) -> Result<(), sqlx::Error> {
    ask(settings(options.get_host(), options.get_port()), conn).await
}

/// A backend: its process id, and when it started in microseconds. The id
/// alone may be another's after a restart of the server.
pub type Backend = (i32, i64);

/// The connection's own `Backend`.
pub const BACKEND: &str = "SELECT pid, (extract(epoch FROM backend_start) * 1000000)::bigint \
     FROM pg_stat_activity WHERE pid = pg_backend_pid()";

/// The same for every connection of a pool with `options`. Each also learns
/// its backend (its tag), and one that comes back to the pool with a
/// statement still running is closed as pgx closes it (`export/pgcancel.rs`).
///
/// The backend is kept, so the backend must be the connection's own: a pooler
/// that lends one per transaction could cancel somebody else's statement. No
/// server runs behind one, its ownership is a lock of the session
/// (`owner.rs`).
pub fn validated(pool: PgPoolOptions, options: &PgConnectOptions) -> PgPoolOptions {
    let settings = settings(options.get_host(), options.get_port());
    let options = Arc::new(options.clone());
    pool.after_connect(move |conn, meta| {
        Box::pin(async move {
            ask(settings, conn).await?;
            let row = sqlx::raw_sql(BACKEND).fetch_one(conn).await;
            match row.and_then(|row| Ok((row.try_get(0)?, row.try_get(1)?))) {
                Ok(backend) => {
                    let _ = meta.tag.set(backend);
                    Ok(())
                }
                // A server that will not say: a statement cut off is then
                // abandoned without a cancel.
                Err(sqlx::Error::Database(_)) => Ok(()),
                // The connection is of no use.
                Err(e) => Err(e),
            }
        })
    })
    .on_abandoned(move |conn, meta| {
        let backend = meta.tag.get().copied();
        crate::export::pgcancel::close_in_background(options.clone(), conn, backend);
    })
}

async fn ask(settings: Settings, conn: &mut PgConnection) -> Result<(), sqlx::Error> {
    if let Some((question, unwanted)) = settings.unwanted {
        let answer: String = sqlx::query_scalar(question).fetch_one(conn).await?;
        if answer == unwanted {
            return Err(sqlx::Error::Configuration(
                "target_session_attrs: not such a server".into(),
            ));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------- dial

/// parseConnectTimeoutSetting's Duration: seconds as int64 nanoseconds, which
/// wrap; a negative one is a deadline already past (net/dial.go:254), zero is
/// none.
pub fn dial_timeout(seconds: i64) -> Option<Duration> {
    match seconds.wrapping_mul(1_000_000_000) {
        0 => None,
        nanos => Some(Duration::from_nanos(nanos.max(0) as u64)),
    }
}

/// pgconn's DialFunc for each address of the host in turn, a net.Dialer with
/// the DSN's connect_timeout and nothing else.
fn dial<'a>(
    host: &'a str,
    port: u16,
) -> Pin<Box<dyn Future<Output = io::Result<TcpStream>> + Send + 'a>> {
    let limit = settings(host, port).dial_timeout;
    Box::pin(async move {
        let mut failure = None;
        for addr in tokio::net::lookup_host((host, port)).await? {
            let result = match limit {
                None => dial_one(addr).await,
                // `timeout` would still look at the dial once.
                Some(Duration::ZERO) => Err(io::ErrorKind::TimedOut.into()),
                Some(limit) => tokio::time::timeout(limit, dial_one(addr))
                    .await
                    .unwrap_or_else(|_| Err(io::ErrorKind::TimedOut.into())),
            };
            match result {
                Ok(stream) => return Ok(stream),
                // Go keeps them all, and looks for a timeout first.
                Err(e) if failure.is_none() || e.kind() == io::ErrorKind::TimedOut => {
                    failure = Some(e);
                }
                Err(_) => {}
            }
        }
        Err(failure.unwrap_or_else(|| io::ErrorKind::AddrNotAvailable.into()))
    })
}

async fn dial_one(addr: SocketAddr) -> io::Result<TcpStream> {
    let socket = match addr {
        SocketAddr::V4(_) => TcpSocket::new_v4()?,
        SocketAddr::V6(_) => TcpSocket::new_v6()?,
    };
    #[cfg(windows)]
    crate::gohttp::fail_fast_on_loopback(&socket, &addr);
    let stream = socket.connect(addr).await?;
    // newTCPConn (Go 1.27.5, net/tcpsock.go:289): TCP_NODELAY, and the
    // keep-alive of a zero net.Dialer: 15 s idle, then 9 probes 15 s apart
    // (net/dial.go:18-27; 1.26 has the same).
    let _ = stream.set_nodelay(true);
    let probes = socket2::TcpKeepalive::new()
        .with_time(Duration::from_secs(15))
        .with_interval(Duration::from_secs(15))
        .with_retries(9);
    let _ = socket2::SockRef::from(&stream).set_tcp_keepalive(&probes);
    Ok(stream)
}

// -------------------------------------------------------- client certificate

/// The client certificate as crypto/tls sends it.
#[derive(Debug)]
struct ClientCertificate {
    key: Arc<CertifiedKey>,
    issuers: Vec<Vec<u8>>,
}

fn client_auth(
    chain: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
) -> Result<Arc<dyn ResolvesClientCert>, rustls::Error> {
    let issuers = chain
        .iter()
        .filter_map(|c| issuer(c).map(<[u8]>::to_vec))
        .collect();
    #[allow(deprecated)] // the provider sqlx itself uses
    let provider = rustls::crypto::ring::default_provider();
    let key = Arc::new(CertifiedKey::from_der(chain, key, &provider)?);
    Ok(Arc::new(ClientCertificate { key, issuers }))
}

impl ResolvesClientCert for ClientCertificate {
    /// CertificateRequestInfo.SupportsCertificate (Go 1.27.5,
    /// crypto/tls/common.go:1571): not to a server that names the
    /// authorities it accepts when no certificate of the chain has one of
    /// them as its issuer. rustls looks at the signature schemes itself.
    fn resolve(
        &self,
        accepted: &[&[u8]],
        _: &[rustls::SignatureScheme],
    ) -> Option<Arc<CertifiedKey>> {
        let supported =
            accepted.is_empty() || self.issuers.iter().any(|i| accepted.contains(&&i[..]));
        supported.then(|| self.key.clone())
    }

    fn has_certs(&self) -> bool {
        true
    }
}

/// The issuer name of a certificate, as DER.
fn issuer(cert: &[u8]) -> Option<&[u8]> {
    const VERSION: u8 = 0xa0;
    let (_, certificate, _) = der_element(cert)?;
    let (_, mut fields, _) = der_element(certificate)?;
    if fields.first() == Some(&VERSION) {
        fields = der_element(fields)?.2;
    }
    let after_serial = der_element(fields)?.2;
    let after_algorithm = der_element(after_serial)?.2;
    Some(der_element(after_algorithm)?.0)
}

/// The first element of `der` whole, its contents, and what follows it.
fn der_element(der: &[u8]) -> Option<(&[u8], &[u8], &[u8])> {
    let first = usize::from(*der.get(1)?);
    let (length, header) = if first < 0x80 {
        (first, 2)
    } else {
        let header = 2 + (first & 0x7f);
        let bytes = der.get(2..header).filter(|b| b.len() <= 4)?;
        (
            bytes.iter().fold(0, |n, &b| n << 8 | usize::from(b)),
            header,
        )
    };
    let end = header.checked_add(length)?;
    Some((der.get(..end)?, &der[header..end], &der[end..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_connect_timeout_is_gos_duration() {
        assert_eq!(dial_timeout(0), None);
        assert_eq!(dial_timeout(2), Some(Duration::from_secs(2)));
        // 2^63 nanoseconds are a little over 9223372036 seconds.
        assert_eq!(dial_timeout(9_223_372_037), Some(Duration::ZERO));
    }

    /// The hook sqlx calls: the DSN's limit and Go's socket options.
    #[tokio::test]
    async fn the_socket_is_dialled_as_gos() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let options = PgConnectOptions::new_without_pgpass()
            .host("127.0.0.1")
            .port(port);
        let limit = |dial_timeout| Settings {
            dial_timeout,
            unwanted: None,
        };
        install(&options, limit(Some(Duration::ZERO)));
        let dial = sqlx::__rt::DIAL.get().unwrap();
        let late = dial("127.0.0.1", port).await.unwrap_err();
        assert_eq!(late.kind(), io::ErrorKind::TimedOut);
        install(&options, limit(None));
        let stream = dial("127.0.0.1", port).await.unwrap();
        assert!(stream.nodelay().unwrap());
        let socket = socket2::SockRef::from(&stream);
        assert!(socket.keepalive().unwrap());
        assert_eq!(socket.tcp_keepalive_retries().unwrap(), 9);
        // socket2 reads these two back on unix only.
        #[cfg(unix)]
        {
            let want = Duration::from_secs(15);
            assert_eq!(socket.tcp_keepalive_time().unwrap(), want);
            assert_eq!(socket.tcp_keepalive_interval().unwrap(), want);
        }
    }

    #[test]
    fn the_issuer_of_a_certificate() {
        // SEQUENCE { SEQUENCE { [0] version, serial, algorithm, issuer, .. } }
        let v3 = [
            0x30, 17, 0x30, 15, 0xa0, 3, 2, 1, 2, 2, 1, 9, 0x30, 0, 0x30, 1, 7, 0x30, 0,
        ];
        assert_eq!(issuer(&v3), Some(&[0x30, 1, 7][..]));
        let v1 = [0x30, 10, 0x30, 8, 2, 1, 9, 0x30, 0, 0x30, 1, 7];
        assert_eq!(issuer(&v1), Some(&[0x30, 1, 7][..]));
        assert_eq!(issuer(&v1[..11]), None);
        assert_eq!(issuer(&[]), None);
        // The long forms of a length.
        let long = [&[4, 0x82, 1, 0][..], &[5; 256], &[6]].concat();
        let (whole, contents, rest) = der_element(&long).unwrap();
        assert_eq!((whole.len(), contents.len(), rest), (260, 256, &[6][..]));
        assert_eq!(der_element(&[4, 0x89, 1, 1, 1, 1, 1, 1, 1, 1, 1]), None);
    }
}
