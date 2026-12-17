//! PostgreSQL connection rules, mirrored from server/database/postgres.go.
//!
//! Go refuses anything but verified TLS with a client certificate, and names its
//! sessions `hichat` in UTC. The stale-owner reclaim in `owner.rs` matches on that
//! application name, so a Rust instance must use exactly the same one.

use sqlx::postgres::{PgConnectOptions, PgPoolOptions, PgSslMode};
use sqlx::PgPool;
use std::str::FromStr;
use std::time::Duration;

pub const APPLICATION_NAME: &str = "hichat";

#[derive(Debug)]
pub struct ConfigError(pub &'static str);

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

/// Parses the DSN with the same requirements as Go: sslmode=verify-full plus
/// sslrootcert, sslcert and sslkey. Errors never echo the DSN (it holds credentials).
pub fn connect_options(dsn: &str) -> Result<PgConnectOptions, ConfigError> {
    let query = dsn.split_once('?').map(|(_, q)| q).unwrap_or("");
    let param = |name: &str| {
        query.split('&').find_map(|pair| {
            let (key, value) = pair.split_once('=')?;
            (key == name && !value.is_empty()).then_some(value)
        })
    };
    if param("sslmode") != Some("verify-full")
        || param("sslrootcert").is_none()
        || param("sslcert").is_none()
        || param("sslkey").is_none()
    {
        return Err(ConfigError("PostgreSQL requires sslmode=verify-full, sslrootcert, sslcert and sslkey"));
    }
    let options = PgConnectOptions::from_str(dsn).map_err(|_| ConfigError("invalid PostgreSQL connection configuration"))?;
    Ok(options
        .ssl_mode(PgSslMode::VerifyFull)
        .application_name(APPLICATION_NAME)
        .options([("timezone", "UTC")]))
}

pub async fn pool(options: PgConnectOptions) -> Result<PgPool, sqlx::Error> {
    PgPoolOptions::new()
        .max_connections(16)
        .acquire_timeout(Duration::from_secs(10))
        .connect_with(options)
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_dsn_without_verified_tls() {
        for dsn in [
            "postgres://u:p@127.0.0.1/db",
            "postgres://u:p@127.0.0.1/db?sslmode=require&sslrootcert=a&sslcert=b&sslkey=c",
            "postgres://u:p@127.0.0.1/db?sslmode=verify-full&sslrootcert=a&sslcert=b",
            "postgres://u:p@127.0.0.1/db?sslmode=verify-full&sslrootcert=&sslcert=b&sslkey=c",
        ] {
            let err = connect_options(dsn).unwrap_err();
            assert!(!err.0.contains("u:p"), "error must not leak credentials");
        }
    }

    #[test]
    fn accepts_verified_tls_and_sets_session_identity() {
        let options = connect_options("postgres://u:p@127.0.0.1:5432/db?sslmode=verify-full&sslrootcert=a&sslcert=b&sslkey=c").unwrap();
        assert_eq!(options.get_application_name(), Some(APPLICATION_NAME));
        assert_eq!(options.get_options(), Some("-c timezone=UTC"));
    }
}
