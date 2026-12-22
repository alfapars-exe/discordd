//! server/database/postgres_migrations.go, statement for statement: one
//! transaction under `pg_advisory_xact_lock(7341982001)`, the
//! `postgres_schema_migrations` ledger keyed by filename, each pending script
//! run whole (simple protocol, so dollar-quoted bodies and several statements
//! work) and recorded. Go and Rust read and write the same ledger, so either
//! server can start on a database the other migrated.

use sqlx::PgPool;

include!(concat!(env!("OUT_DIR"), "/postgres_migrations.rs"));

#[derive(Debug)]
pub enum MigrateError {
    Db(sqlx::Error),
    Script(&'static str, sqlx::Error),
}

impl std::fmt::Display for MigrateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            // pgconn.PgError.Error(): "SEVERITY: message (SQLSTATE code)".
            MigrateError::Db(e) => f.write_str(&crate::logx::db_err_text(e)),
            MigrateError::Script(name, e) => write!(
                f,
                "PostgreSQL migration {name}: {}",
                crate::logx::db_err_text(e)
            ),
        }
    }
}

impl From<sqlx::Error> for MigrateError {
    fn from(e: sqlx::Error) -> Self {
        MigrateError::Db(e)
    }
}

/// Applies pending migrations; returns how many ran.
pub async fn migrate_postgres(pool: &PgPool) -> Result<usize, MigrateError> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(7341982001)")
        .execute(&mut *tx)
        .await?;
    sqlx::query("CREATE TABLE IF NOT EXISTS postgres_schema_migrations (filename TEXT PRIMARY KEY, applied_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP)")
        .execute(&mut *tx)
        .await?;
    let mut ran = 0;
    for (name, script) in POSTGRES_MIGRATIONS {
        let applied: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM postgres_schema_migrations WHERE filename=$1)",
        )
        .bind(*name)
        .fetch_one(&mut *tx)
        .await?;
        if applied {
            continue;
        }
        sqlx::raw_sql(*script)
            .execute(&mut *tx)
            .await
            .map_err(|e| MigrateError::Script(name, e))?;
        sqlx::query("INSERT INTO postgres_schema_migrations(filename) VALUES($1)")
            .bind(*name)
            .execute(&mut *tx)
            .await?;
        ran += 1;
    }
    tx.commit().await?;
    Ok(ran)
}

#[cfg(test)]
mod tests {
    use super::POSTGRES_MIGRATIONS;

    #[test]
    fn embeds_every_go_migration_in_order() {
        assert!(POSTGRES_MIGRATIONS.len() >= 56);
        assert_eq!(POSTGRES_MIGRATIONS[0].0, "001_baseline.sql");
        assert!(POSTGRES_MIGRATIONS.windows(2).all(|w| w[0].0 < w[1].0));
    }
}
