//! The connection as it is really opened, against a server in this process
//! that speaks as much PostgreSQL as a connect needs. Every certificate and
//! key is made when the test runs.

use super::*;
use rustls::pki_types::PrivatePkcs8KeyDer;
use sqlx::Connection;
use std::sync::Arc;
use std::time::Duration;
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

/// What a certificate says besides its names and its key.
#[derive(Clone)]
struct Terms {
    v3: bool,
    /// From and to, as UTCTime.
    validity: [&'static str; 2],
    extensions: Vec<Vec<u8>>,
}

const ALWAYS: [&str; 2] = ["200101000000Z", "491231235959Z"];

/// The extension 2.5.29.`id`.
fn extension(id: u8, critical: bool, value: &[u8]) -> Vec<u8> {
    let critical: &[u8] = if critical { &[1, 1, 0xff] } else { &[] };
    let oid = [0x06, 3, 0x55, 0x1d, id];
    der(0x30, &[&oid, critical, &der(0x04, &[value])])
}

/// Good for 127.0.0.1.
fn address() -> Vec<u8> {
    extension(17, false, &der(0x30, &[&[0x87, 4, 127, 0, 0, 1]]))
}

fn authority() -> Vec<u8> {
    extension(19, true, &der(0x30, &[&[0x01, 1, 0xff]]))
}

impl Terms {
    fn v3(extensions: Vec<Vec<u8>>) -> Terms {
        Terms {
            v3: true,
            validity: ALWAYS,
            extensions,
        }
    }
}

impl Identity {
    /// Signed by `issuer`, or by itself. The name is `name`, and it is good
    /// for 127.0.0.1.
    fn new(name: &str, issuer: Option<&Identity>) -> Identity {
        let extension = issuer.map_or_else(authority, |_| address());
        Identity::with(name, issuer, &Terms::v3(vec![extension]))
    }

    fn with(name: &str, issuer: Option<&Identity>, terms: &Terms) -> Identity {
        let mut seed = [0u8; 32];
        getrandom::fill(&mut seed).expect("random");
        let algorithm = der(0x30, &[ED25519]);
        let pkcs8 = der(
            0x30,
            &[&[2, 1, 0], &algorithm, &der(0x04, &[&der(0x04, &[&seed])])],
        );
        Identity::with_key(name, issuer, terms, pkcs8)
    }

    fn with_key(name: &str, issuer: Option<&Identity>, terms: &Terms, pkcs8: Vec<u8>) -> Identity {
        let algorithm = der(0x30, &[ED25519]);
        let sign = |pkcs8: &[u8]| {
            let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(pkcs8.to_vec()));
            rustls::crypto::ring::sign::any_supported_type(&key).expect("key")
        };
        let common_name = der(
            0x30,
            &[&[0x06, 3, 0x55, 4, 3], &der(0x0c, &[name.as_bytes()])],
        );
        let subject = der(0x30, &[&der(0x31, &[&common_name])]);
        let (version, extensions) = if terms.v3 {
            let all = der(0x30, &[&terms.extensions.concat()]);
            (vec![0xa0, 3, 2, 1, 2], der(0xa3, &[&all]))
        } else {
            (Vec::new(), Vec::new())
        };
        let [from, to] = terms.validity.map(|t| der(0x17, &[t.as_bytes()]));
        let key = sign(&pkcs8);
        let spki = key.public_key().expect("public key");
        let tbs = der(
            0x30,
            &[
                &version,
                &[2, 1, 1],
                &algorithm,
                issuer.map_or(&subject, |i| &i.subject),
                &der(0x30, &[&from, &to]),
                &subject,
                spki.as_ref(),
                &extensions,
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
                // Terminate ends it. The statement "deadlock" fails only
                // once the client asks again, and then the server has said
                // everything in one go.
                let mut message = [0; 1024];
                let mut deadlock = false;
                loop {
                    let n = tls.read(&mut message).await.ok()?;
                    let message = &message[..n];
                    if n == 0 || message[0] == b'X' {
                        break;
                    }
                    deadlock |= message.windows(8).any(|w| w == b"deadlock");
                    if !deadlock {
                        tls.write_all(b"Z\0\0\0\x05I").await.ok()?;
                    } else if message.ends_with(b"S\0\0\0\x04") {
                        let error = b"E\0\0\0\x18SERROR\0C40P01\0Mcut\0\0";
                        let ready = b"Z\0\0\0\x05IZ\0\0\0\x05I";
                        tls.write_all(&[&error[..], ready].concat()).await.ok()?;
                    }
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

/// sslnegotiation=direct: the first bytes are the TLS handshake, which offers
/// PostgreSQL's protocol name and checks the server as ever. A server that
/// waits for it sees no SSLRequest.
#[tokio::test]
async fn a_direct_negotiation_starts_with_tls() {
    let (ca, other) = (Identity::new("ca", None), Identity::new("other", None));
    let client = Identity::new("u", Some(&ca));
    let pg = Identity::new("pg", Some(&ca));
    let mut config = rustls::ServerConfig::builder_with_provider(ring())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![pg.cert.clone().into()],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(pg.pkcs8.clone())),
        )
        .unwrap();
    config.alpn_protocols = vec![b"postgresql".to_vec()];
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (saw, mut seen) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            let mut first = [0; 1];
            tcp.peek(&mut first).await.unwrap();
            let Ok(mut tls) = acceptor.accept(tcp).await else {
                let _ = saw.send((first[0], None));
                continue;
            };
            let _ = saw.send((
                first[0],
                tls.get_ref().1.alpn_protocol().map(<[u8]>::to_vec),
            ));
            let _ = tls.read(&mut [0; 1024]).await;
            let _ = tls.write_all(b"R\0\0\0\x08\0\0\0\0Z\0\0\0\x05I").await;
            let _ = tls.read(&mut [0; 1024]).await;
        }
    });
    let dsn = |extra: &str| format!("postgres://u:p@127.0.0.1:{port}/d?sslmode=verify-full{extra}");
    let direct = dsn("&sslnegotiation=direct");
    const HANDSHAKE: u8 = 0x16;
    let name = Some(b"postgresql".to_vec());

    connect(target_of(&direct, &ca.cert_pem(), &client).unwrap())
        .await
        .unwrap();
    assert_eq!(seen.recv().await, Some((HANDSHAKE, name.clone())));
    // The variable, as the live Space sets it.
    let env = [
        ("PGSSLNEGOTIATION", "direct".to_string()),
        ("HICHAT_PG_CA_PEM", ca.cert_pem()),
        ("HICHAT_PG_CERT_PEM", client.cert_pem()),
        ("HICHAT_PG_KEY_PEM", client.key_pem()),
    ];
    let by_variable = connect_options(&dsn(""), |wanted| {
        Some(env.iter().find(|(n, _)| *n == wanted)?.1.clone())
    });
    connect(by_variable.unwrap_or_else(|e| panic!("{e}")))
        .await
        .unwrap();
    assert_eq!(seen.recv().await, Some((HANDSHAKE, name)));
    // Another authority is refused here as well.
    let refused = connect(target_of(&direct, &other.cert_pem(), &client).unwrap()).await;
    assert!(matches!(refused, Err(sqlx::Error::Io(_))), "{refused:?}");
    assert_eq!(seen.recv().await.unwrap().0, HANDSHAKE);
    // Without the setting: the length of an SSLRequest.
    let asked = connect(target_of(&dsn(""), &ca.cert_pem(), &client).unwrap()).await;
    assert!(asked.is_err());
    assert_eq!(seen.recv().await, Some((0, None)));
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

/// A statement that was cut off and then ends with an error by itself: its
/// connection is closed, and its place in the pool is free again. Over TLS
/// that close waits for the server, which has nothing more to say.
#[tokio::test]
async fn a_cut_statement_that_fails_gives_its_place_back() {
    let ca = Identity::new("ca", None);
    let client = Identity::new("u", Some(&ca));
    let (port, _) = server(&Identity::new("pg", Some(&ca)), &ca).await;
    let options = target(port, &ca.cert_pem(), &client).options;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_lazy_with(options);
    let mut conn = pool.acquire().await.unwrap();
    let statement = sqlx::raw_sql("deadlock").execute(&mut *conn);
    let cut = tokio::time::timeout(Duration::from_millis(200), statement).await;
    assert!(cut.is_err());
    drop(conn);
    let again = tokio::time::timeout(Duration::from_secs(20), pool.acquire()).await;
    again.expect("the place").unwrap();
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

/// The server's certificate `pg` checked against `roots` as the handshake
/// checks it, at `now` (seconds since 1970).
fn vouched(roots: &[&Identity], pg: &Identity, now: u64) -> bool {
    use rustls::pki_types::{ServerName, UnixTime};
    let roots = roots.iter().map(|r| r.cert.clone().into()).collect();
    let now = UnixTime::since_unix_epoch(std::time::Duration::from_secs(now));
    let checked = crate::pgroots::server_auth(roots).verify_server_cert(
        &pg.cert.clone().into(),
        &[],
        &ServerName::try_from("127.0.0.1").unwrap(),
        &[],
        now,
    );
    match checked {
        Ok(_) => true,
        // Every other error has another category in the log.
        Err(rustls::Error::InvalidCertificate(_)) => false,
        Err(e) => panic!("{e}"),
    }
}

/// 2026-01-01.
const NOW: u64 = 1_767_225_600;

/// CheckSignatureFrom, isValid and checkChainForKeyUsage for a root.
#[test]
fn an_authority_is_held_to_gos_rules() {
    const SERVER: &[u8] = &[6, 8, 0x2b, 6, 1, 5, 5, 7, 3, 1];
    const CLIENT: &[u8] = &[6, 8, 0x2b, 6, 1, 5, 5, 7, 3, 2];
    const ANY: &[u8] = &[6, 4, 0x55, 0x1d, 0x25, 0];
    const OTHER: &[u8] = &[6, 3, 0x2a, 3, 4];
    let ca = |more: &[Vec<u8>]| Terms::v3([&[authority()], more].concat());
    let usage = |bits: &[u8]| extension(15, true, &der(3, &[bits]));
    let extended = |usages: &[&[u8]]| extension(37, false, &der(0x30, usages));
    let plain = |id| extension(id, false, &[0x30, 0]);
    let key = |critical| extension(14, critical, &[4, 1, 1]);
    let named = |critical, name: &[u8]| extension(17, critical, &der(0x30, &[name]));
    // 127.0.0.0/8, and a directory name without parts.
    const LOCAL: &[u8] = &[0x87, 8, 127, 0, 0, 0, 255, 0, 0, 0];
    const NOBODY: &[u8] = &[0xa4, 2, 0x30, 0];
    let limited = |critical, base: &[u8]| {
        let subtrees = der(0xa0, &[&der(0x30, &[base])]);
        extension(30, critical, &der(0x30, &[&subtrees]))
    };
    let v1 = Terms {
        v3: false,
        ..ca(&[])
    };
    for (what, terms, want) in [
        ("CA:TRUE", ca(&[]), true),
        ("version 1", v1, true),
        ("no basicConstraints", Terms::v3(vec![address()]), false),
        ("no extension", Terms::v3(vec![]), false),
        (
            "CA:FALSE",
            Terms::v3(vec![extension(19, true, &der(0x30, &[]))]),
            false,
        ),
        ("keyCertSign", ca(&[usage(&[2, 0x04])]), true),
        ("cRLSign, keyCertSign", ca(&[usage(&[1, 0x06])]), true),
        ("digitalSignature", ca(&[usage(&[7, 0x80])]), false),
        ("cRLSign", ca(&[usage(&[1, 0x02])]), false),
        ("a keyUsage without a bit", ca(&[usage(&[0])]), true),
        ("serverAuth", ca(&[extended(&[SERVER])]), true),
        ("both", ca(&[extended(&[CLIENT, SERVER])]), true),
        ("clientAuth", ca(&[extended(&[CLIENT])]), false),
        ("any", ca(&[extended(&[CLIENT, ANY])]), true),
        ("an unknown usage", ca(&[extended(&[OTHER])]), false),
        ("no usage at all", ca(&[extended(&[])]), true),
        ("unknown", ca(&[extension(99, false, &[5, 0])]), true),
        (
            "unknown, critical",
            ca(&[extension(99, true, &[5, 0])]),
            false,
        ),
        ("CA:TRUE twice", ca(&[authority()]), false),
        ("an unknown one twice", ca(&[plain(99), plain(99)]), false),
        ("an authorityKeyIdentifier", ca(&[plain(35)]), true),
        ("critical", ca(&[extension(35, true, &[0x30, 0])]), false),
        ("a subjectKeyIdentifier", ca(&[key(false)]), true),
        ("critical", ca(&[key(true)]), false),
        ("a name", ca(&[named(true, &[0x82, 1, b'a'])]), true),
        (
            "another kind of name",
            ca(&[named(false, &[0x88, 1, 42])]),
            true,
        ),
        ("critical", ca(&[named(true, &[0x88, 1, 42])]), false),
        ("limited to addresses", ca(&[limited(true, LOCAL)]), true),
        (
            "limited to directories",
            ca(&[limited(true, NOBODY)]),
            false,
        ),
    ] {
        let root = Identity::with("ca", None, &terms);
        let pg = Identity::new("pg", Some(&root));
        assert_eq!(vouched(&[&root], &pg, NOW), want, "{what}");
        // A good one beside it neither helps nor suffers.
        let good = Identity::new("other", None);
        assert_eq!(vouched(&[&good, &root], &pg, NOW), want, "{what}");
        let pg = Identity::new("pg", Some(&good));
        assert!(vouched(&[&root, &good], &pg, NOW), "{what}");
    }
}

/// A file without a certificate Go can read is not a configuration; one
/// beside a good one is passed over.
#[test]
fn a_file_needs_a_certificate_go_reads() {
    let twice = Terms::v3(vec![authority(), authority()]);
    let bad = Identity::with("ca", None, &twice).cert_pem();
    let good = Identity::new("ca", None);
    let dsn = "postgres://u:p@h/db?sslmode=verify-full";
    assert!(target_of(dsn, &bad, &good).is_err());
    assert!(target_of(dsn, &(bad + &good.cert_pem()), &good).is_ok());
}

#[test]
fn an_authority_signs_within_its_validity_only() {
    // 2025-12-31 23:59:50 to 2026-01-01 00:00:10.
    let brief = Terms {
        validity: ["251231235950Z", "260101000010Z"],
        ..Terms::v3(vec![authority()])
    };
    let old = Identity::with("ca", None, &brief);
    let pg = Identity::new("pg", Some(&old));
    for (now, want) in [
        (NOW - 11, false),
        (NOW - 10, true),
        (NOW + 10, true),
        (NOW + 11, false),
    ] {
        assert_eq!(vouched(&[&old], &pg, now), want, "{now}");
    }
    // Renewed with the same name and key: the new one is enough.
    let terms = Terms::v3(vec![authority()]);
    let new = Identity::with_key("ca", None, &terms, old.pkcs8.clone());
    for roots in [[&old, &new], [&new, &old]] {
        assert!(vouched(&roots, &pg, NOW + 11));
    }
}

/// Verify: `opts.Roots.contains(c)`. The server's own certificate in the
/// file is trusted for itself, whatever it lacks as an authority.
#[test]
fn a_servers_own_certificate_vouches_for_itself_only() {
    for terms in [
        Terms::v3(vec![address()]),
        Terms::v3(vec![address(), extension(15, true, &der(3, &[&[7, 0x80]]))]),
    ] {
        let own = Identity::with("pg", None, &terms);
        assert!(vouched(&[&own], &own, NOW));
        let other = Identity::new("pg2", Some(&own));
        assert!(!vouched(&[&own], &other, NOW));
    }
}

/// The same through the handshake, by this machine's clock.
#[tokio::test]
async fn the_handshake_asks_for_gos_rules() {
    let expired = Terms {
        validity: ["200101000000Z", "210101000000Z"],
        ..Terms::v3(vec![authority()])
    };
    let (old, ca) = (
        Identity::with("ca", None, &expired),
        Identity::new("ca", None),
    );
    let own = Identity::with("pg", None, &Terms::v3(vec![address()]));
    let client = Identity::new("u", Some(&ca));
    for (root, pg, want) in [
        (&old, &Identity::new("pg", Some(&old)), false),
        (&ca, &Identity::new("pg", Some(&ca)), true),
        (&own, &own, true),
    ] {
        let (port, _) = server(pg, &ca).await;
        match connect(target(port, &root.cert_pem(), &client)).await {
            Ok(()) => assert!(want),
            Err(sqlx::Error::Io(e)) => {
                let tls = e.get_ref().and_then(|e| e.downcast_ref());
                assert!(!want && matches!(tls, Some(rustls::Error::InvalidCertificate(_))));
            }
            Err(e) => panic!("{e}"),
        }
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
    let users = ["u".to_string()];
    let work = async {
        tokio::join!(
            messages.attachment_outcome("m", 0, None, "x"),
            crate::voice::state::bounded_perms(&pool, crate::db::broadcast_deadline(), "u", "c"),
            crate::voice::state::bulk_perms(&pool, &users, "c"),
        )
        .2
    };
    let limit = std::time::Duration::from_secs(8);
    assert!(tokio::time::timeout(limit, work).await.unwrap().is_err());
}
