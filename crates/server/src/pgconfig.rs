//! From DATABASE_URL and the three TLS secrets to connection options: the
//! first half of openPostgres (server/database/postgres.go) and, as far as
//! this server uses it, pgx.ParseConfig (pgx v5.12.0, pgconn/config.go and
//! parse_url.go).
//!
//! HICHAT_PG_CA_PEM, HICHAT_PG_CERT_PEM and HICHAT_PG_KEY_PEM replace
//! sslrootcert, sslcert and sslkey of the DSN. Go writes them to a private
//! temporary directory because pgx reads files only, and deletes it once pgx
//! has loaded them; here they stay in memory. Paths in the DSN are read once,
//! at the start, as pgx reads them. Either way the material is checked before
//! the first connection, and every connection gets the same checked copy.
//!
//! No error of this module quotes the DSN or the material. Mind that
//! `PgConnectOptions` derives Debug and has `to_url_lossy`: both would print
//! the password and the key. Never format it.

use crate::auth::handlers::{query_get_bytes, query_unescape};
use crate::msgextras::gourl;
use base64::Engine;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig, general_purpose};
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use sqlx::postgres::{PgConnectOptions, PgSslMode};
use std::collections::BTreeMap;
use std::str::FromStr;

// Only the CA given here is trusted for the database: the patched sqlx-core
// (vendor/README.md) sees to that. With the registry's, which adds the public
// authorities, this line does not compile.
const _: fn() = || _ = sqlx::__rt::root_store;

#[derive(Debug)]
pub struct ConfigError(pub &'static str);

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

const NOT_A_URL: ConfigError = ConfigError("PostgreSQL connection must be a postgres URL");
const PEMS_INCOMPLETE: ConfigError =
    ConfigError("all three PostgreSQL TLS PEM secrets are required");
const TLS_REQUIRED: ConfigError =
    ConfigError("PostgreSQL requires sslmode=verify-full, sslrootcert, sslcert and sslkey");
/// Whatever pgx.ParseConfig refuses. Its own text can quote the DSN.
const INVALID: ConfigError = ConfigError("invalid PostgreSQL connection configuration");
const FALLBACK: ConfigError =
    ConfigError("PostgreSQL TLS verification and no fallback are required");

type Settings = BTreeMap<String, String>;

/// What the server connects with. No Debug, like the options it holds.
pub struct Target {
    pub options: PgConnectOptions,
    /// The same without the client certificate, when no certificate of its
    /// chain names one of the given CAs as its issuer. crypto/tls does not
    /// send such a certificate to a server that does not accept its issuer
    /// (CertificateRequestInfo.SupportsCertificate); rustls always sends it,
    /// and the server ends the handshake. See `db::ping_with_retry`.
    pub without_certificate: Option<PgConnectOptions>,
    /// statement_cache_capacity of zero or less: every query of pgx fails.
    pub no_statements: bool,
    /// target_session_attrs=read-write or primary: a question to the server,
    /// and the answer that ends the start.
    pub unwanted: Option<(&'static str, &'static str)>,
}

/// openPostgres up to the pool: Go's checks in Go's order. An empty variable
/// counts as unset, as with os.Getenv.
pub fn connect_options(
    dsn: &str,
    raw_env: impl Fn(&str) -> Option<String>,
) -> Result<Target, ConfigError> {
    let env = |name: &str| raw_env(name).filter(|v| !v.is_empty());
    let mut url = gourl::parse(dsn.as_bytes()).ok_or(NOT_A_URL)?;
    if url.scheme != b"postgres" && url.scheme != b"postgresql" {
        return Err(NOT_A_URL);
    }
    let pems = match (
        env("HICHAT_PG_CA_PEM"),
        env("HICHAT_PG_CERT_PEM"),
        env("HICHAT_PG_KEY_PEM"),
    ) {
        (None, None, None) => None,
        (Some(ca), Some(cert), Some(key)) => Some([ca, cert, key].map(String::into_bytes)),
        _ => return Err(PEMS_INCOMPLETE),
    };
    let mut dsn = dsn.to_string();
    let mut secrets = None;
    if let Some(pems) = pems {
        // q.Set for the three paths, then the URL written out again.
        let path = pem_path().ok_or(INVALID)?;
        url.raw_query = with_pem_paths(&url.raw_query, &path);
        dsn = String::from_utf8(url.string()).map_err(|_| INVALID)?;
        secrets = Some((path, pems));
    }
    // url.Values.Get: the first value of a repeated key. pgx uses the last.
    let query = String::from_utf8(url.raw_query).map_err(|_| INVALID)?;
    let get = |key: &str| query_get_bytes(Some(&query), key);
    if get("sslmode") != b"verify-full"
        || get("sslrootcert").is_empty()
        || get("sslcert").is_empty()
        || get("sslkey").is_empty()
    {
        return Err(TLS_REQUIRED);
    }

    let from_dsn = url_settings(&dsn).ok_or(INVALID)?;
    let mut settings = env_settings(&raw_env);
    settings.extend(from_dsn.clone());
    let config = parse_config(&settings, secrets).ok_or(INVALID)?;
    let [(host, port)] = config.hosts.as_slice() else {
        return Err(FALLBACK);
    };
    let Some(tls) = config.tls.filter(|_| !is_socket(host)) else {
        return Err(FALLBACK);
    };

    // sqlx takes `options` as it stands only while it parses a URL, so the
    // settings go through one. (It reads PGOPTIONS itself.) A password, even
    // an empty one, keeps sqlx from its own password file lookup, which
    // differs from Go's and logs lines of the file.
    let mut target = format!("postgres:///?port={port}&password=");
    for (key, name) in [
        ("host", "host"),
        ("user", "user"),
        ("database", "dbname"),
        ("options", "options"),
    ] {
        let value = if key == "host" {
            Some(host)
        } else {
            settings.get(key).filter(|v| !v.is_empty())
        };
        if let Some(value) = value {
            let escaped = gourl::query_escape(value.as_bytes());
            target.push_str(&format!("&{name}={}", String::from_utf8_lossy(&escaped)));
        }
    }
    let mut options = PgConnectOptions::from_str(&target)
        .map_err(|_| INVALID)?
        .ssl_mode(PgSslMode::VerifyFull)
        .ssl_root_cert_from_pem(tls.roots)
        .application_name(crate::db::APPLICATION_NAME);
    let password = match settings.get("password").filter(|v| !v.is_empty()) {
        Some(password) => password.clone(),
        None => {
            let path = settings.get("passfile").cloned();
            path.or_else(|| default_passfile(env))
                .and_then(|path| std::fs::read(path).ok())
                .and_then(|file| {
                    let (port, user) = (port.to_string(), options.get_username());
                    let database = options.get_database().unwrap_or("");
                    find_password(
                        &String::from_utf8_lossy(&file),
                        [host, &port, database, user],
                    )
                })
                .unwrap_or_default()
        }
    };
    options = options.password(&password);
    let no_statements = config.statement_cache.is_some_and(|n| n <= 0);
    // pgx's default (pgx v5.12.0 conn.go:172); sqlx's is 100.
    let capacity = config.statement_cache.filter(|n| *n > 0).unwrap_or(512);
    options = options.statement_cache_capacity(capacity as usize);
    // Every parameter pgx does not know is one for the server.
    options = options.options(
        config
            .runtime
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .chain([("timezone", "UTC")]),
    );
    let mut without_certificate = None;
    if let Some(client) = tls.client {
        if !client.issuer_is_a_root {
            without_certificate = Some(options.clone());
        }
        options = options
            .ssl_client_cert_from_pem(client.chain)
            .ssl_client_key_from_pem(client.key);
    }
    Ok(Target {
        options,
        without_certificate,
        no_statements,
        unwanted: match settings.get("target_session_attrs").map(String::as_str) {
            Some("read-write") => Some(("SHOW transaction_read_only", "on")),
            Some("primary") => Some(("SELECT pg_is_in_recovery()::text", "true")),
            _ => None,
        },
    })
}

/// The passfile of defaultSettings.
fn default_passfile(env: impl Fn(&str) -> Option<String>) -> Option<String> {
    let (home, file) = if cfg!(windows) {
        ("APPDATA", "postgresql\\pgpass.conf")
    } else {
        ("HOME", ".pgpass")
    };
    let path = std::path::Path::new(&env(home)?).join(file);
    path.into_os_string().into_string().ok()
}

/// jackc/pgpassfile v1.0.0: the password of the first line whose other four
/// fields are `*` or equal to `wanted` (host, port, database, user). Unlike
/// libpq it does not look at the file's permissions.
fn find_password(file: &str, wanted: [&str; 4]) -> Option<String> {
    file.lines().find_map(|line| {
        let line = line.trim();
        if line.starts_with('#') {
            return None;
        }
        let line = line.replace(r"\\", "\r").replace(r"\:", "\n");
        let fields: Vec<String> = line
            .split(':')
            .map(|f| f.replace('\r', "\\").replace('\n', ":"))
            .collect();
        let [entry @ .., password] = fields.as_slice() else {
            return None;
        };
        (entry.len() == wanted.len() && entry.iter().zip(wanted).all(|(e, w)| e == "*" || e == w))
            .then(|| password.clone())
    })
}

/// Stands for the path of Go's temporary files. Theirs cannot be guessed
/// either (os.MkdirTemp), so no DSN can name one.
fn pem_path() -> Option<String> {
    let mut random = [0; 16];
    getrandom::fill(&mut random).ok()?;
    Some(format!("pem-{:032x}", u128::from_ne_bytes(random)))
}

/// url.Values.Set of the three paths and Encode: sorted by key.
fn with_pem_paths(raw: &[u8], path: &str) -> Vec<u8> {
    let raw = String::from_utf8_lossy(raw);
    let mut values: BTreeMap<Vec<u8>, Vec<Vec<u8>>> = BTreeMap::new();
    for pair in raw.split('&') {
        if pair.is_empty() || pair.contains(';') {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        if let (Some(k), Some(v)) = (query_unescape(k), query_unescape(v)) {
            values.entry(k).or_default().push(v);
        }
    }
    for name in ["sslrootcert", "sslcert", "sslkey"] {
        values.insert(name.into(), vec![path.into()]);
    }
    let mut out = Vec::new();
    for (k, list) in &values {
        for v in list {
            if !out.is_empty() {
                out.push(b'&');
            }
            out.extend(gourl::query_escape(k));
            out.push(b'=');
            out.extend(gourl::query_escape(v));
        }
    }
    out
}

// ------------------------------------------------------------ pgx settings

/// parseEnvSettings, for the settings this module reads. An empty value is
/// no value, except that of PGSSLCERTMODE, which pgx then refuses.
fn env_settings(env: impl Fn(&str) -> Option<String>) -> Settings {
    [
        ("PGHOST", "host"),
        ("PGPORT", "port"),
        ("PGDATABASE", "database"),
        ("PGUSER", "user"),
        ("PGPASSWORD", "password"),
        ("PGPASSFILE", "passfile"),
        ("PGCONNECT_TIMEOUT", "connect_timeout"),
        ("PGSSLCERTMODE", "sslcertmode"),
        ("PGSSLNEGOTIATION", "sslnegotiation"),
        ("PGTARGETSESSIONATTRS", "target_session_attrs"),
        ("PGSERVICE", "service"),
        ("PGMINPROTOCOLVERSION", "min_protocol_version"),
        ("PGMAXPROTOCOLVERSION", "max_protocol_version"),
        ("PGCHANNELBINDING", "channel_binding"),
        ("PGREQUIREAUTH", "require_auth"),
    ]
    .into_iter()
    .filter_map(|(var, key)| Some((key.to_string(), env(var)?)))
    .filter(|(key, value)| !value.is_empty() || key == "sslcertmode")
    .collect()
}

/// parseURLSettings.
fn url_settings(dsn: &str) -> Option<Settings> {
    let mut settings = Settings::new();
    let mut p = dsn
        .strip_prefix("postgresql://")
        .or_else(|| dsn.strip_prefix("postgres://"))?;
    // Only a '/' stops the search for the '@'.
    if let Some(i) = p.find(['@', '/']).filter(|&i| p.as_bytes()[i] == b'@') {
        let (user, password) = p[..i].split_once(':').unwrap_or((&p[..i], ""));
        for (key, raw) in [("user", user), ("password", password)] {
            if !raw.is_empty() {
                settings.insert(key.into(), uri_decode(raw)?);
            }
        }
        p = &p[i + 1..];
    }
    let (mut hosts, mut ports) = (String::new(), String::new());
    loop {
        if let Some(inner) = p.strip_prefix('[') {
            let end = inner.find(']').filter(|&end| end > 0)?;
            hosts.push_str(&inner[..end]);
            p = &inner[end + 1..];
            if !p.is_empty() && !p.starts_with([':', '/', '?', ',']) {
                return None;
            }
        } else {
            let end = p.find([':', '/', '?', ',']).unwrap_or(p.len());
            hosts.push_str(&p[..end]);
            p = &p[end..];
        }
        if let Some(rest) = p.strip_prefix(':') {
            let end = rest.find(['/', '?', ',']).unwrap_or(rest.len());
            ports.push_str(&rest[..end]);
            p = &rest[end..];
        }
        let Some(rest) = p.strip_prefix(',') else {
            break;
        };
        p = rest;
        hosts.push(',');
        ports.push(',');
    }
    for (key, raw) in [("host", hosts), ("port", ports)] {
        if !raw.is_empty() {
            settings.insert(key.into(), uri_decode(&raw)?);
        }
    }
    if let Some(rest) = p.strip_prefix('/') {
        let end = rest.find('?').unwrap_or(rest.len());
        if end > 0 {
            settings.insert("database".into(), uri_decode(&rest[..end])?);
        }
        p = &rest[end..];
    }
    if let Some(query) = p.strip_prefix('?') {
        settings.extend(query_settings(query)?);
    }
    Some(settings)
}

/// parseURLQueryParams: one '=' per pair, the last occurrence wins, and
/// ssl=true after the last sslmode means sslmode=require.
fn query_settings(query: &str) -> Option<Settings> {
    let mut settings = Settings::new();
    let mut ssl_was_last = false;
    // A trailing '&' ends the list; an empty pair before the end is refused.
    let query = query.strip_suffix('&').unwrap_or(query);
    for pair in query.split('&').filter(|_| !query.is_empty()) {
        let (key, value) = pair.split_once('=')?;
        if value.contains('=') {
            return None;
        }
        let mut key = uri_decode(key)?;
        if key == "dbname" {
            key = "database".into();
        }
        match key.as_str() {
            "ssl" => ssl_was_last = true,
            "sslmode" => ssl_was_last = false,
            _ => {}
        }
        settings.insert(key, uri_decode(value)?);
    }
    if settings.get("ssl").is_some_and(|v| v == "true") {
        settings.remove("ssl");
        if ssl_was_last {
            settings.insert("sslmode".into(), "require".into());
        }
    }
    Some(settings)
}

/// uriDecode: libpq's percent-decoding ('+' is a plus). None for a bad
/// escape, %00, a space inside, or bytes that are not UTF-8 (sqlx's options
/// hold text; Go would send them as they are).
fn uri_decode(raw: &str) -> Option<String> {
    let raw = raw.trim_matches(' ');
    if raw.contains(' ') {
        return None;
    }
    let decoded = query_unescape(&raw.replace('+', "%2B"))?;
    String::from_utf8(decoded)
        .ok()
        .filter(|v| !v.contains('\0'))
}

struct Config {
    hosts: Vec<(String, u16)>,
    /// None when the last sslmode is one without full verification.
    tls: Option<Material>,
    statement_cache: Option<i32>,
    runtime: Vec<(String, String)>,
}

/// NetworkAddress's "unix": such a connection has no TLS.
fn is_socket(host: &str) -> bool {
    let b = host.as_bytes();
    host.starts_with('/') || (b.len() > 2 && b[0].is_ascii_uppercase() && b[1..3] == *b":\\")
}

/// defaultHost.
fn default_host() -> String {
    let sockets = ["/var/run/postgresql", "/private/tmp", "/tmp"];
    sockets
        .into_iter()
        .find(|p| !cfg!(windows) && std::path::Path::new(p).exists())
        .unwrap_or("localhost")
        .to_string()
}

/// pgx.ParseConfig: None for everything it refuses, and for the settings
/// that ask for something sqlx cannot do and that must not be ignored
/// silently (parity-notes/w13-pg-pem.md).
fn parse_config(settings: &Settings, secrets: Option<(String, [Vec<u8>; 3])>) -> Option<Config> {
    let get = |key: &str| settings.get(key).map(String::as_str).unwrap_or("");
    // sqlx has no service files, no channel binding, no choice of
    // authentication method, no protocol above 3.0, and always asks for TLS
    // with an SSLRequest. (pgx looks for the one word "direct" only.)
    if settings.contains_key("service")
        || !get("require_auth").is_empty()
        || get("sslnegotiation") == "direct"
    {
        return None;
    }
    let certmode = settings.get("sslcertmode").map_or("allow", String::as_str);
    if !matches!(certmode, "allow" | "disable")
        || !matches!(get("channel_binding"), "" | "prefer" | "disable")
        || !matches!(get("min_protocol_version"), "" | "3.0")
        || !matches!(get("max_protocol_version"), "" | "3.0" | "3.2" | "latest")
    {
        return None;
    }
    // A single host: a standby could not serve anyway, and a preference has
    // nothing to choose from. `Target::unwanted` checks the other two.
    if let Some(attrs) = settings.get("target_session_attrs")
        && !matches!(
            attrs.as_str(),
            "any" | "read-write" | "primary" | "prefer-standby"
        )
    {
        return None;
    }
    // pgx's other modes are there to leave no prepared statement on the
    // server. sqlx names every statement it prepares, even with its cache
    // off, when it would never close them either.
    if let Some(mode) = settings.get("default_query_exec_mode")
        && mode != "cache_statement"
    {
        return None;
    }
    if let Some(timeout) = settings.get("connect_timeout") {
        timeout.parse::<i64>().ok().filter(|t| *t >= 0)?;
    }
    let hosts: Vec<String> = get("host")
        .split(',')
        .map(|h| match h {
            "" => default_host(),
            h => h.to_string(),
        })
        .collect();
    let ports: Vec<&str> = get("port").split(',').collect();
    if ports.len() > 1 && ports.len() != hosts.len() {
        return None;
    }
    let hosts = hosts
        .into_iter()
        .enumerate()
        .map(|(i, host)| {
            let port = match ports[if ports.len() > 1 { i } else { 0 }] {
                "" => "5432",
                p => p,
            };
            let digits = port.bytes().all(|b| b.is_ascii_digit());
            let port = port.parse::<u16>().ok().filter(|p| digits && *p > 0)?;
            Some((host, port))
        })
        .collect::<Option<Vec<_>>>()?;
    // The TLS settings are not looked at for a socket.
    let mut tls = None;
    if hosts.iter().any(|(host, _)| !is_socket(host)) {
        let sslmode = get("sslmode");
        if !matches!(
            sslmode,
            "" | "disable" | "allow" | "prefer" | "require" | "verify-ca" | "verify-full"
        ) {
            return None;
        }
        // A secret where its path still stands. The DSN's fragment is part
        // of the last value to pgx, or sets the paths anew: then it is a
        // file like any other, there or not. "system" is a file name to
        // std::fs, so it is refused unless there is such a file: sqlx cannot
        // use the system's roots.
        let read = |i: usize, name: &str| match &secrets {
            Some((path, pems)) if get(name) == path => Some(pems[i].clone()),
            _ => std::fs::read(get(name)).ok(),
        };
        let ca = read(0, "sslrootcert")?;
        let client = match certmode {
            "disable" => None,
            _ => Some((read(1, "sslcert")?, read(2, "sslkey")?)),
        };
        let client = client.as_ref().map(|(cert, key)| (&cert[..], &key[..]));
        let material = Material::new(&ca, client)?;
        tls = (sslmode == "verify-full").then_some(material);
    }
    let int32 = |key: &str| match settings.get(key) {
        None => Some(None),
        Some(v) => v.parse::<i32>().ok().map(Some),
    };
    int32("description_cache_capacity")?;
    Some(Config {
        hosts,
        tls,
        statement_cache: int32("statement_cache_capacity")?,
        runtime: settings
            .iter()
            .filter(|(k, _)| !NOT_RUNTIME.contains(&k.as_str()))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
    })
}

/// notRuntimeParams, pgx's own three, the two openPostgres overwrites, and
/// `options`, which is a list of parameters itself. What becomes of each is
/// in parity-notes/w13-pg-pem.md, "Every DSN setting".
const NOT_RUNTIME: &[&str] = &[
    "host",
    "port",
    "database",
    "user",
    "password",
    "passfile",
    "connect_timeout",
    "sslmode",
    "sslkey",
    "sslcert",
    "sslcertmode",
    "sslrootcert",
    "sslnegotiation",
    "sslpassword",
    "sslsni",
    "krbspn",
    "krbsrvname",
    "target_session_attrs",
    "service",
    "servicefile",
    "min_protocol_version",
    "max_protocol_version",
    "channel_binding",
    "require_auth",
    "statement_cache_capacity",
    "description_cache_capacity",
    "default_query_exec_mode",
    "application_name",
    "timezone",
    "options",
];

// ------------------------------------------------------------ TLS material

/// The checked material as canonical PEM, the form sqlx takes. No Debug: it
/// holds the private key.
struct Material {
    roots: Vec<u8>,
    client: Option<Client>,
}

struct Client {
    chain: Vec<u8>,
    key: Vec<u8>,
    issuer_is_a_root: bool,
}

impl Material {
    /// configTLS's checks: AppendCertsFromPEM must find one certificate, and
    /// tls.X509KeyPair must accept the pair. sqlx itself would take a CA text
    /// without any certificate, refuse a bundle for one bad entry, and print
    /// the whole text in that error; it never sees such input.
    fn new(ca: &[u8], client: Option<(&[u8], &[u8])>) -> Option<Material> {
        let mut store = rustls::RootCertStore::empty();
        let mut roots = Vec::new();
        for block in pem_blocks(ca) {
            if block.label == b"CERTIFICATE"
                && block.headers.is_empty()
                && store.add(CertificateDer::from(block.der.clone())).is_ok()
            {
                roots.extend(pem_encode("CERTIFICATE", &block.der));
            }
        }
        if roots.is_empty() {
            return None;
        }
        let client = match client {
            None => None,
            Some((cert, key)) => Some(client_pair(cert, key, &store)?),
        };
        Some(Material { roots, client })
    }
}

/// The certificate chain and the key, if they belong together. ring signs
/// with RSA keys of 2048, 3072 and 4096 bits, P-256, P-384 and Ed25519, and
/// webpki takes X.509 v3 only; Go takes more (parity-notes/w13-pg-pem.md).
/// sqlx would refuse the rest at every connection, so it is refused here.
fn client_pair(cert: &[u8], key: &[u8], roots: &rustls::RootCertStore) -> Option<Client> {
    // pgx takes the first block of the key file and nothing after it, so an
    // "EC PARAMETERS" block in front makes the key unusable.
    let block = pem_blocks(key).next()?;
    let is_key = block.label == b"PRIVATE KEY" || block.label.ends_with(b" PRIVATE KEY");
    if !is_key || block.headers.iter().any(|h| h == b"DEK-Info") {
        return None;
    }
    let key = PrivateKeyDer::try_from(block.der).ok()?;
    let label = match &key {
        PrivateKeyDer::Pkcs1(_) => "RSA PRIVATE KEY",
        PrivateKeyDer::Sec1(_) => "EC PRIVATE KEY",
        _ => "PRIVATE KEY",
    };
    let key_pem = pem_encode(label, key.secret_der());
    let chain: Vec<CertificateDer<'static>> = pem_blocks(cert)
        .filter(|b| b.label == b"CERTIFICATE")
        .map(|b| CertificateDer::from(b.der))
        .collect();
    let chain_pem = chain
        .iter()
        .flat_map(|c| pem_encode("CERTIFICATE", c))
        .collect();
    let subjects = roots.subjects();
    let issuer_is_a_root = chain
        .iter()
        .filter_map(|c| issuer(c))
        .any(|issuer| subjects.iter().any(|s| s.as_ref() == issuer));
    // Refuses an empty chain, a leaf that does not parse, and a key that is
    // not the leaf's.
    #[allow(deprecated)] // the provider sqlx itself uses
    let provider = rustls::crypto::ring::default_provider();
    rustls::sign::CertifiedKey::from_der(chain, key, &provider).ok()?;
    Some(Client {
        chain: chain_pem,
        key: key_pem,
        issuer_is_a_root,
    })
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

fn pem_encode(label: &str, der: &[u8]) -> Vec<u8> {
    let mut out = format!("-----BEGIN {label}-----\n").into_bytes();
    let body = general_purpose::STANDARD.encode(der);
    for line in body.as_bytes().chunks(64) {
        out.extend_from_slice(line);
        out.push(b'\n');
    }
    out.extend(format!("-----END {label}-----\n").into_bytes());
    out
}

struct Block {
    label: Vec<u8>,
    /// The header names.
    headers: Vec<Vec<u8>>,
    der: Vec<u8>,
}

/// Every block pem.Decode finds, one call after the other.
fn pem_blocks(data: &[u8]) -> impl Iterator<Item = Block> {
    let mut rest = data;
    std::iter::from_fn(move || {
        let (block, next) = pem_decode(rest)?;
        rest = next;
        Some(block)
    })
}

/// base64.StdEncoding, which does not mind set bits after the last byte.
const GO_BASE64: GeneralPurpose = GeneralPurpose::new(
    &base64::alphabet::STANDARD,
    GeneralPurposeConfig::new()
        .with_decode_allow_trailing_bits(true)
        .with_decode_padding_mode(DecodePaddingMode::RequireCanonical),
);

/// getLine: the line without its end and trailing blanks, and what follows.
fn get_line(data: &[u8]) -> (&[u8], &[u8]) {
    let (line, next) = match data.iter().position(|&b| b == b'\n') {
        Some(i) => (&data[..i], &data[i + 1..]),
        None => (data, &data[data.len()..]),
    };
    let line = match line {
        [line @ .., b'\r'] if line.len() + 1 < data.len() => line,
        line => line,
    };
    let end = line
        .iter()
        .rposition(|b| !matches!(b, b' ' | b'\t'))
        .map_or(0, |i| i + 1);
    (&line[..end], next)
}

/// encoding/pem.Decode (Go 1.27): the next well-formed block; malformed ones
/// are passed over. Offsets are signed where Go's go below zero.
fn pem_decode(data: &[u8]) -> Option<(Block, &[u8])> {
    const START: &[u8] = b"-----BEGIN ";
    const END: &[u8] = b"\n-----END ";
    const DASHES: &[u8] = b"-----";
    let find = |hay: &[u8], needle: &[u8]| hay.windows(needle.len()).position(|w| w == needle);
    let rfind = |hay: &[u8], needle: &[u8]| hay.windows(needle.len()).rposition(|w| w == needle);
    let mut rest = data;
    // Past the END line already looked at.
    let mut skip = 0isize;
    loop {
        rest = rest.get(usize::try_from(skip).ok()?..)?;
        let mut end = find(rest, END)? as isize;
        skip = end + END.len() as isize;
        let Some(begin) =
            rfind(&rest[..end as usize], START).filter(|&b| b == 0 || rest[b - 1] == b'\n')
        else {
            continue;
        };
        let before = rest.len();
        let (label, next) = get_line(&rest[begin + START.len()..]);
        rest = next;
        let used = (before - rest.len()) as isize;
        end -= used;
        skip -= used;
        let Some(label) = label.strip_suffix(DASHES) else {
            continue;
        };
        let mut headers = Vec::new();
        loop {
            if rest.is_empty() {
                return None;
            }
            let (line, next) = get_line(rest);
            let Some(colon) = line.iter().position(|&b| b == b':') else {
                break;
            };
            headers.push(line[..colon].trim_ascii().to_vec());
            let used = (rest.len() - next.len()) as isize;
            rest = next;
            end -= used;
            skip -= used;
        }
        if !headers.is_empty() && end < 0 {
            continue;
        }
        let trailer = rest.get(usize::try_from(skip).ok()?..)?;
        let Some(after) = trailer
            .strip_prefix(label)
            .and_then(|t| t.strip_prefix(DASHES))
        else {
            continue;
        };
        if !get_line(after).0.is_empty() {
            continue;
        }
        let mut der = Vec::new();
        if end > 0 {
            let body: Vec<u8> = rest[..end as usize]
                .iter()
                .copied()
                .filter(|b| !matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
                .collect();
            match GO_BASE64.decode(body) {
                Ok(bytes) => der = bytes,
                Err(_) => continue,
            }
        }
        let (_, next) = get_line(rest.get((end + END.len() as isize - 1) as usize..)?);
        let label = label.to_vec();
        return Some((
            Block {
                label,
                headers,
                der,
            },
            next,
        ));
    }
}

#[cfg(test)]
#[path = "pgconfig_tls_tests.rs"]
mod tls_tests;

#[cfg(test)]
mod tests {
    use super::*;

    const FULL: &str = "sslmode=verify-full&sslrootcert=a&sslcert=b&sslkey=c";

    fn no_env(_: &str) -> Option<String> {
        None
    }

    /// The refusal, or "ok". The real material is only in the parity script
    /// (contract/parity/pg-pem.mjs); no key is kept in the repository.
    fn refusal(dsn: &str, env: impl Fn(&str) -> Option<String>) -> &'static str {
        connect_options(dsn, env).map_or_else(|e| e.0, |_| "ok")
    }

    /// A socket host is refused only after every setting was read, and before
    /// any file is: FALLBACK means that the setting itself is accepted.
    #[test]
    fn settings_sqlx_cannot_follow_are_refused() {
        let with = |query: &str, env: &dyn Fn(&str) -> Option<String>| {
            refusal(
                &format!("postgres://u:p@h/db?{FULL}&host=/tmp&{query}"),
                env,
            )
        };
        for (query, want) in [
            ("sslnegotiation=direct", INVALID.0),
            ("sslnegotiation=postgres", FALLBACK.0),
            ("sslnegotiation=nonsense", FALLBACK.0),
            ("default_query_exec_mode=cache_statement", FALLBACK.0),
            ("default_query_exec_mode=cache_describe", INVALID.0),
            ("default_query_exec_mode=describe_exec", INVALID.0),
            ("default_query_exec_mode=exec", INVALID.0),
            ("default_query_exec_mode=simple_protocol", INVALID.0),
            ("default_query_exec_mode=x", INVALID.0),
            ("target_session_attrs=prefer-standby", FALLBACK.0),
            ("target_session_attrs=standby", INVALID.0),
            ("target_session_attrs=read-only", INVALID.0),
            ("require_auth=password", INVALID.0),
            ("channel_binding=require", INVALID.0),
            ("channel_binding=disable", FALLBACK.0),
            ("sslcertmode=require", INVALID.0),
            ("min_protocol_version=3.2", INVALID.0),
            ("max_protocol_version=3.2", FALLBACK.0),
            ("service=x", INVALID.0),
            ("statement_cache_capacity=0", FALLBACK.0),
            ("statement_cache_capacity=x", INVALID.0),
            (
                "sslsni=0&krbspn=a&krbsrvname=b&servicefile=c&sslpassword=d",
                FALLBACK.0,
            ),
        ] {
            assert_eq!(with(query, &no_env), want, "{query}");
        }
        for (var, value, want) in [
            ("PGSSLNEGOTIATION", "direct", INVALID.0),
            ("PGSSLNEGOTIATION", "", FALLBACK.0),
            ("PGSSLCERTMODE", "", INVALID.0),
            ("PGSSLCERTMODE", "disable", FALLBACK.0),
        ] {
            let env = |name: &str| (name == var).then(|| value.to_string());
            assert_eq!(with("a=b", &env), want, "{var}={value}");
        }
    }

    /// Each line's outcome was compared with jackc/pgpassfile v1.0.0.
    #[test]
    fn the_password_file_is_read_as_pgpassfile_reads_it() {
        let find = |file: &str| find_password(file, ["h", "5432", "d", "u"]);
        let some = |s: &str| Some(s.to_string());
        assert_eq!(find("h:5432:d:u:secret\n"), some("secret"));
        assert_eq!(find("*:*:*:*:a\nh:5432:d:u:b"), some("a"));
        assert_eq!(find("# c\n\nbad\n x:*:*:*:a\r\n h:*:d:u:b \r\n"), some("b"));
        assert_eq!(find(r"h:5432:d:u:a\:b\\c\d"), some(r"a:b\c\d"));
        assert_eq!(find("h:5432:d:u:"), some(""));
        for none in [
            "",
            "h:5432:d:u",
            "h:5432:d:u:a:b",
            "#h:5432:d:u:a",
            "h:5433:d:u:a",
        ] {
            assert_eq!(find(none), None, "{none:?}");
        }
        assert_eq!(
            find_password(r"a\:b:1:*:*:p", ["a:b", "1", "", "u"]),
            some("p")
        );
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

    fn pems(set: &[&str]) -> impl Fn(&str) -> Option<String> {
        move |name| {
            let value = if set.contains(&name) { "x" } else { "" };
            name.starts_with("HICHAT_PG_").then(|| value.to_string())
        }
    }

    #[test]
    fn refuses_a_dsn_without_verified_tls() {
        for (dsn, want) in [
            ("postgres://u:p@h/db", TLS_REQUIRED.0),
            (
                "postgres://u:p@h/db?sslmode=require&sslrootcert=a&sslcert=b&sslkey=c",
                TLS_REQUIRED.0,
            ),
            (
                "postgres://u:p@h/db?sslmode=verify-full&sslrootcert=a&sslcert=b",
                TLS_REQUIRED.0,
            ),
            (
                "postgres://u:p@h/db?sslmode=verify-full&sslrootcert=&sslcert=b&sslkey=c",
                TLS_REQUIRED.0,
            ),
            ("postgres://u:p@h:x/db", NOT_A_URL.0),
            ("postgres://u:p@h/db\n", NOT_A_URL.0),
            ("mysql://u:p@h/db", NOT_A_URL.0),
        ] {
            assert_eq!(refusal(dsn, no_env), want, "{dsn:?}");
        }
        // The files do not exist.
        assert_eq!(
            refusal(&format!("postgres://u:p@h/db?{FULL}"), no_env),
            INVALID.0
        );
        // A socket has no TLS; its files are not even opened.
        assert_eq!(
            refusal(&format!("postgres://u:p@h/db?{FULL}&host=/tmp"), no_env),
            FALLBACK.0
        );
    }

    #[test]
    fn the_three_secrets_come_together_and_first() {
        let (ca, cert, key) = (
            "HICHAT_PG_CA_PEM",
            "HICHAT_PG_CERT_PEM",
            "HICHAT_PG_KEY_PEM",
        );
        let dsn = "postgres://u:p@h/db";
        assert_eq!(refusal(dsn, pems(&[ca])), PEMS_INCOMPLETE.0);
        assert_eq!(refusal(dsn, pems(&[cert, key])), PEMS_INCOMPLETE.0);
        assert_eq!(refusal(dsn, pems(&[ca, cert, key])), TLS_REQUIRED.0);
        assert_eq!(refusal(dsn, pems(&[])), TLS_REQUIRED.0);
        let dsn = "postgres://u:p@h/db?sslmode=verify-full";
        assert_eq!(refusal(dsn, pems(&[ca, cert, key])), INVALID.0);
        assert_eq!(refusal(dsn, pems(&[])), TLS_REQUIRED.0);
    }

    #[test]
    fn a_url_gives_the_settings_pgx_reads() {
        let get = |dsn: &str| {
            url_settings(dsn).map(|s| {
                s.iter()
                    .map(|(k, v)| format!("{k}={v}"))
                    .collect::<Vec<_>>()
                    .join(" ")
            })
        };
        let some = |s: &str| Some(s.to_string());
        assert_eq!(
            get("postgres://u%40x:p%3Aw@h:1/d?a=b+c"),
            some("a=b+c database=d host=h password=p:w port=1 user=u@x")
        );
        assert_eq!(
            get("postgresql://[::1]:5/d"),
            some("database=d host=::1 port=5")
        );
        assert_eq!(
            get("postgres://a,b:2/d"),
            some("database=d host=a,b port=,2")
        );
        assert_eq!(
            get("postgres://h/d?dbname=e&dbname=f&sslmode=x&ssl=true"),
            some("database=f host=h sslmode=require")
        );
        assert_eq!(
            get("postgres://h?ssl=true&sslmode=x"),
            some("host=h sslmode=x")
        );
        for bad in [
            "postgres://h/?a",
            "postgres://h/?a=b=c",
            "postgres://h/?a=%0",
            "postgres://h/?a=%00",
            "postgres://[]/",
            "postgres://[::1]x/",
            "postgres://h/?a=b c",
        ] {
            assert_eq!(get(bad), None, "{bad}");
        }
    }

    #[test]
    fn secrets_rewrite_the_query_as_go_encodes_it() {
        assert_eq!(
            with_pem_paths(
                b"sslmode=verify-full&sslkey=/x&ssl=true&o=a%20b&bad=%zz&x;y=1",
                "pem"
            ),
            b"o=a+b&ssl=true&sslcert=pem&sslkey=pem&sslmode=verify-full&sslrootcert=pem"
        );
    }

    /// Vectors run through Go 1.27.5's encoding/pem: the labels and bytes of
    /// every block it finds.
    #[test]
    fn pem_blocks_are_those_go_finds() {
        let found = |text: &str| {
            pem_blocks(text.as_bytes())
                .map(|b| {
                    format!(
                        "{}:{}:{:?}",
                        String::from_utf8_lossy(&b.label),
                        b.headers.len(),
                        b.der
                    )
                })
                .collect::<Vec<_>>()
        };
        let a = "-----BEGIN A-----\nAQID\n-----END A-----";
        assert_eq!(found(a), ["A:0:[1, 2, 3]"]);
        assert_eq!(
            found(&format!("text\n{a}  \r\n{a}\n")),
            ["A:0:[1, 2, 3]", "A:0:[1, 2, 3]"]
        );
        assert_eq!(found(&a.replace('\n', "\r\n")), ["A:0:[1, 2, 3]"]);
        assert_eq!(
            found("-----BEGIN A-----\n A Q\tI D \n-----END A-----\n"),
            ["A:0:[1, 2, 3]"]
        );
        assert_eq!(
            found("-----BEGIN A-----\nk: v\n\nAQID\n-----END A-----\n"),
            ["A:1:[1, 2, 3]"]
        );
        assert_eq!(found("-----BEGIN A-----\n-----END A-----\n"), ["A:0:[]"]);
        // A begin line without its end, a wrong end, bad base64: passed over.
        assert_eq!(
            found(&format!("-----BEGIN B-----\nAQID\n{a}")),
            ["A:0:[1, 2, 3]"]
        );
        assert_eq!(
            found(&format!("-----BEGIN B-----\nAQID\n-----END C-----\n{a}")),
            ["A:0:[1, 2, 3]"]
        );
        assert_eq!(
            found(&format!("-----BEGIN B-----\n!\n-----END B-----\n{a}")),
            ["A:0:[1, 2, 3]"]
        );
        for none in [
            "",
            "x",
            "-----BEGIN A-----",
            "-----BEGIN A-----\nAQID",
            &a.replace('\n', " "),
            &a.replace('\n', "\\n"),
            &format!("  {a}"),
            &format!("{a} x"),
        ] {
            assert!(found(none).is_empty(), "{none:?}");
        }
        assert_eq!(pem_encode("A", &[1, 2, 3]), format!("{a}\n").as_bytes());
    }
}
