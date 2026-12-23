//! The connection as it is really opened, against a server in this process
//! that speaks as much PostgreSQL as a connect needs. Every certificate and
//! key is made when the test runs.

use super::*;
use rustls::pki_types::PrivatePkcs8KeyDer;
use sqlx::Connection;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn der(tag: u8, parts: &[&[u8]]) -> Vec<u8> {
    let content = parts.concat();
    let mut out = vec![tag];
    match content.len() {
        n @ 0..=0x7f => out.push(n as u8),
        n @ 0x80..=0xff => out.extend([0x81, n as u8]),
        n => out.extend([0x82, (n >> 8) as u8, n as u8]),
    }
    out.extend(content);
    out
}

/// Whether each connection brought a client certificate.
type Seen = tokio::sync::mpsc::UnboundedReceiver<bool>;

const ED25519: &[u8] = &[0x06, 0x03, 0x2b, 0x65, 0x70];

/// A certificate and its Ed25519 key.
struct Identity {
    subject: Vec<u8>,
    cert: Vec<u8>,
    pkcs8: Vec<u8>,
}

impl Identity {
    /// Signed by `issuer`, or by itself. The name is `name`, and it is good
    /// for 127.0.0.1.
    fn new(name: &str, issuer: Option<&Identity>) -> Identity {
        let mut seed = [0u8; 32];
        getrandom::fill(&mut seed).expect("random");
        let algorithm = der(0x30, &[ED25519]);
        let pkcs8 = der(
            0x30,
            &[&[2, 1, 0], &algorithm, &der(0x04, &[&der(0x04, &[&seed])])],
        );
        let sign = |pkcs8: &[u8]| {
            let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(pkcs8.to_vec()));
            rustls::crypto::ring::sign::any_supported_type(&key).expect("key")
        };
        let common_name = der(
            0x30,
            &[&[0x06, 3, 0x55, 4, 3], &der(0x0c, &[name.as_bytes()])],
        );
        let subject = der(0x30, &[&der(0x31, &[&common_name])]);
        let address = der(0x30, &[&[0x87, 4, 127, 0, 0, 1]]);
        let mut extensions = der(
            0x30,
            &[&[0x06, 3, 0x55, 0x1d, 0x11], &der(0x04, &[&address])],
        );
        if issuer.is_none() {
            let ca = der(0x30, &[&[0x01, 1, 0xff]]);
            extensions = der(
                0x30,
                &[&[0x06, 3, 0x55, 0x1d, 0x13], &[1, 1, 0xff], &der(4, &[&ca])],
            );
        }
        let key = sign(&pkcs8);
        let spki = key.public_key().expect("public key");
        let tbs = der(
            0x30,
            &[
                &[0xa0, 3, 2, 1, 2],
                &[2, 1, 1],
                &algorithm,
                issuer.map_or(&subject, |i| &i.subject),
                &der(
                    0x30,
                    &[
                        &der(0x17, &[b"200101000000Z"]),
                        &der(0x17, &[b"491231235959Z"]),
                    ],
                ),
                &subject,
                spki.as_ref(),
                &der(0xa3, &[&der(0x30, &[&extensions])]),
            ],
        );
        let signature = sign(issuer.map_or(&pkcs8, |i| &i.pkcs8))
            .choose_scheme(&[rustls::SignatureScheme::ED25519])
            .expect("scheme")
            .sign(&tbs)
            .expect("sign");
        let cert = der(0x30, &[&tbs, &algorithm, &der(3, &[&[0], &signature])]);
        Identity {
            subject,
            cert,
            pkcs8,
        }
    }

    fn cert_pem(&self) -> String {
        String::from_utf8(pem_encode("CERTIFICATE", &self.cert)).unwrap()
    }

    fn key_pem(&self) -> String {
        String::from_utf8(pem_encode("PRIVATE KEY", &self.pkcs8)).unwrap()
    }
}

#[allow(deprecated)]
fn ring() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// A server on a free port with `identity`'s certificate that names
/// `client_ca` as the authority of its clients. It lets everybody in, with a
/// certificate of that authority or without any, and then waits for the end
/// of the session.
async fn server(identity: &Identity, client_ca: &Identity) -> (u16, Seen) {
    let mut roots = rustls::RootCertStore::empty();
    roots
        .add(CertificateDer::from(client_ca.cert.clone()))
        .unwrap();
    let clients =
        rustls::server::WebPkiClientVerifier::builder_with_provider(Arc::new(roots), ring())
            .allow_unauthenticated()
            .build()
            .unwrap();
    let config = rustls::ServerConfig::builder_with_provider(ring())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_client_cert_verifier(clients)
        .with_single_cert(
            vec![CertificateDer::from(identity.cert.clone())],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(identity.pkcs8.clone())),
        )
        .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (saw, seen) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok((mut tcp, _)) = listener.accept().await {
            let (acceptor, saw) = (acceptor.clone(), saw.clone());
            tokio::spawn(async move {
                let mut request = [0; 8];
                tcp.read_exact(&mut request).await.ok()?;
                tcp.write_all(b"S").await.ok()?;
                let mut tls = acceptor.accept(tcp).await.ok()?;
                let _ = saw.send(tls.get_ref().1.peer_certificates().is_some());
                let _ = tls.read(&mut [0; 1024]).await.ok()?;
                // AuthenticationOk, ReadyForQuery (idle).
                tls.write_all(b"R\0\0\0\x08\0\0\0\0Z\0\0\0\x05I")
                    .await
                    .ok()?;
                // And ready again after whatever comes: a ping.
                // Terminate ends it.
                let mut message = [0; 1024];
                while tls.read(&mut message).await.ok()? > 0 && message[0] != b'X' {
                    tls.write_all(b"Z\0\0\0\x05I").await.ok()?;
                }
                Some(())
            });
        }
    });
    (port, seen)
}

/// The server with this DSN and the three secrets.
fn target_of(dsn: &str, ca: &str, client: &Identity) -> Result<Target, ConfigError> {
    let env = [
        ("HICHAT_PG_CA_PEM", ca.to_string()),
        ("HICHAT_PG_CERT_PEM", client.cert_pem()),
        ("HICHAT_PG_KEY_PEM", client.key_pem()),
    ];
    connect_options(dsn, |name| {
        Some(env.iter().find(|(n, _)| *n == name)?.1.clone())
    })
}

fn target(port: u16, ca: &str, client: &Identity) -> Target {
    let dsn = format!("postgres://u:p@127.0.0.1:{port}/d?sslmode=verify-full");
    target_of(&dsn, ca, client).unwrap_or_else(|e| panic!("{e}"))
}

async fn connect(target: Target) -> Result<(), sqlx::Error> {
    crate::db::connect(&target.options).await?.close().await
}

/// Go's tls.Config.RootCAs holds what sslrootcert holds. `root_store` is the
/// function sqlx's handshake itself calls (vendor/README.md).
#[tokio::test]
async fn only_the_given_authorities_are_trusted() {
    let (first, second) = (Identity::new("first", None), Identity::new("second", None));
    let roots = |pem: String| Material::new(pem.as_bytes(), None).unwrap().roots;
    for (pem, want) in [
        (first.cert_pem(), vec![&first.subject]),
        (
            first.cert_pem() + &second.cert_pem(),
            vec![&first.subject, &second.subject],
        ),
    ] {
        let given = String::from_utf8(roots(pem)).unwrap().into();
        let store = sqlx::__rt::root_store(Some(&given)).await.unwrap();
        let subjects = store.subjects();
        let subjects: Vec<&[u8]> = subjects.iter().map(|s| s.as_ref()).collect();
        assert_eq!(subjects, want);
    }
    // Without a CA upstream's rule stays. This server always gives one.
    let store = sqlx::__rt::root_store(None).await.unwrap();
    assert_eq!(store.len(), webpki_roots::TLS_SERVER_ROOTS.len());
}

#[tokio::test]
async fn a_server_of_another_authority_is_refused() {
    let (ca, other) = (Identity::new("ca", None), Identity::new("other", None));
    let client = Identity::new("u", Some(&ca));
    let (port, _) = server(&Identity::new("pg", Some(&ca)), &ca).await;
    connect(target(port, &ca.cert_pem(), &client))
        .await
        .unwrap();
    let refused = connect(target(port, &other.cert_pem(), &client)).await;
    match refused {
        Err(sqlx::Error::Io(e)) => assert!(matches!(
            e.get_ref().and_then(|e| e.downcast_ref()),
            Some(rustls::Error::InvalidCertificate(
                rustls::CertificateError::UnknownIssuer
            ))
        )),
        other => panic!("{other:?}"),
    }
}

/// CertificateRequestInfo.SupportsCertificate: what counts is the list the
/// server sends, not the CA the configuration gives.
#[tokio::test]
async fn the_client_certificate_goes_to_a_server_that_accepts_its_issuer() {
    let (ca, client_ca) = (Identity::new("ca", None), Identity::new("clients", None));
    let pg = Identity::new("pg", Some(&ca));
    for (accepts, issuer, sent) in [
        (&ca, &ca, true),
        (&client_ca, &client_ca, true),
        (&client_ca, &ca, false),
        (&ca, &client_ca, false),
    ] {
        let (port, mut seen) = server(&pg, accepts).await;
        let client = Identity::new("u", Some(issuer));
        connect(target(port, &ca.cert_pem(), &client))
            .await
            .unwrap();
        assert_eq!(seen.recv().await, Some(sent));
    }
}

/// Go's stand-in is the path of a temporary file nobody can guess.
#[test]
fn a_fragment_cannot_name_the_secrets() {
    let ca = Identity::new("ca", None);
    let with = |fragment: &str| {
        let dsn = format!("postgres://u:p@h/d?sslmode=verify-full{fragment}");
        target_of(&dsn, &ca.cert_pem(), &ca).map_or_else(|e| e.0, |_| "ok")
    };
    assert_eq!(with(""), "ok");
    assert_eq!(with("#a&sslrootcert=pem"), INVALID.0);
    assert_eq!(with("#a&sslrootcert=pem&sslcert=pem&sslkey=pem"), INVALID.0);
    // A file the fragment names is read, as pgx reads it.
    let name = format!("hichat-pgconfig-{}.crt", std::process::id());
    let file = std::env::temp_dir().join(name);
    std::fs::write(&file, ca.cert_pem()).unwrap();
    let path = String::from_utf8(gourl::query_escape(file.to_str().unwrap().as_bytes())).unwrap();
    let result = with(&format!("#a&sslrootcert={path}"));
    std::fs::remove_file(&file).unwrap();
    assert_eq!(result, "ok");
}

/// There is no getter, and the options must never be formatted: these hold a
/// key made for this test.
#[test]
fn the_statement_cache_has_pgxs_size() {
    let ca = Identity::new("ca", None);
    for (query, want) in [("", 512), ("&statement_cache_capacity=7", 7)] {
        let dsn = format!("postgres://u:p@h/d?sslmode=verify-full{query}");
        let target = target_of(&dsn, &ca.cert_pem(), &ca).unwrap_or_else(|e| panic!("{e}"));
        let text = format!("{:?}", target.options);
        assert!(text.contains(&format!("statement_cache_capacity: {want},")));
    }
}

/// database/sql: a request waits for a free connection as long as its
/// context allows, and the error of a new connection is the caller's at once.
#[tokio::test]
async fn the_pool_waits_for_a_connection_and_not_for_the_server() {
    let ca = Identity::new("ca", None);
    let (port, _) = server(&Identity::new("pg", Some(&ca)), &ca).await;
    let client = Identity::new("u", Some(&ca));
    let limit = std::time::Duration::from_secs(2);
    let pool = |port| {
        sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .acquire_timeout(limit)
            .connect_lazy_with(target(port, &ca.cert_pem(), &client).options)
    };
    let busy = pool(port);
    let held = busy.acquire().await.unwrap();
    let next = tokio::spawn({
        let busy = busy.clone();
        async move { busy.acquire().await.map(drop) }
    });
    tokio::time::sleep(limit + limit / 2).await;
    assert!(!next.is_finished());
    drop(held);
    next.await.unwrap().unwrap();

    let free = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = free.local_addr().unwrap().port();
    drop(free);
    let start = std::time::Instant::now();
    match pool(port).acquire().await {
        Err(sqlx::Error::Io(e)) => assert_eq!(e.kind(), std::io::ErrorKind::ConnectionRefused),
        other => panic!("{:?}", other.map(drop)),
    }
    assert!(start.elapsed() < limit);
}

/// A connection that never comes back does not hold its waiter for good.
#[tokio::test]
async fn the_wait_for_a_connection_ends() {
    let ca = Identity::new("ca", None);
    let (port, _) = server(&Identity::new("pg", Some(&ca)), &ca).await;
    let client = Identity::new("u", Some(&ca));
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_lazy_with(target(port, &ca.cert_pem(), &client).options);
    let _held = pool.acquire().await.unwrap();
    // The clock then moves by itself to whatever limit there is.
    tokio::time::pause();
    let hour = std::time::Duration::from_secs(3600);
    let late = tokio::time::timeout(hour, pool.acquire()).await;
    assert!(matches!(late, Ok(Err(sqlx::Error::PoolTimedOut))));
}

/// The refusal of `after_connect` (target_session_attrs) reaches the caller
/// at once, and the server gets its connection back.
#[tokio::test]
async fn a_refused_connection_is_not_waited_for() {
    let ca = Identity::new("ca", None);
    let (port, _) = server(&Identity::new("pg", Some(&ca)), &ca).await;
    let client = Identity::new("u", Some(&ca));
    let limit = std::time::Duration::from_secs(5);
    let pool = sqlx::postgres::PgPoolOptions::new()
        .acquire_timeout(limit)
        .after_connect(|_, _| Box::pin(async { Err(sqlx::Error::RowNotFound) }))
        .connect_lazy_with(target(port, &ca.cert_pem(), &client).options);
    let start = std::time::Instant::now();
    let refused = pool.acquire().await.map(drop);
    assert!(matches!(refused, Err(sqlx::Error::RowNotFound)));
    assert!(start.elapsed() < limit / 2);
}

/// Go's own limits stay where it gives a context one, whatever the pool does.
#[tokio::test]
async fn work_with_a_limit_of_its_own_does_not_wait_for_the_pool() {
    let ca = Identity::new("ca", None);
    let (port, _) = server(&Identity::new("pg", Some(&ca)), &ca).await;
    let client = Identity::new("u", Some(&ca));
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_lazy_with(target(port, &ca.cert_pem(), &client).options);
    let _held = pool.acquire().await.unwrap();
    let audit = crate::audit::Audit::start(pool.clone());
    let messages = crate::messages::Messages::new(pool.clone(), audit, String::new());
    let work = async {
        tokio::join!(
            messages.attachment_outcome("m", 0, None, "x"),
            crate::voice::state::bounded_perms(&pool, "u", "c"),
            crate::voice::state::bulk_perms(&pool, None, ["u"].into_iter(), "c"),
        )
        .2
    };
    let limit = std::time::Duration::from_secs(8);
    assert!(tokio::time::timeout(limit, work).await.unwrap().is_err());
}
