//! E2EE key backup and Sender Key envelope distribution: handlers/e2ee.go,
//! services/e2ee_service.go, repository/sqlite_e2ee_backup.go,
//! repository/sqlite_group_session.go and models/e2ee.go.
//!
//! The server stores opaque blobs only. A key backup carries a server-side
//! HMAC (HKDF subkey of ENCRYPTION_KEY) that is checked on every read; a
//! Sender Key distribution is one sealed envelope per recipient device, and a
//! device only ever reads the envelopes sealed for itself.
use crate::logx::err_text;

pub mod handlers;

use crate::devices::decode::{self, Slice};
use crate::epoch_micros;
use crate::gojson::Value;
use crate::goresp::{GoError, Obj, Sentinel, json_string};
use crate::gotime;
use crate::ratelimit::MessageRateLimiter;
use crate::servers::{perm, repo::channel_by_id};
use sqlx::{PgConnection, PgPool, Row};
use std::collections::{HashMap, HashSet};
use std::time::Duration;

pub type E2eeResult<T> = Result<T, GoError>;

/// maxSenderKeyEnvelopes / maxSenderKeyCiphertextLen.
const MAX_ENVELOPES: usize = 512;
const MAX_CIPHERTEXT: usize = 16384;

pub struct E2ee {
    pool: PgPool,
    /// crypto.DeriveBackupHMACKey(ENCRYPTION_KEY).
    backup_key: [u8; 32],
    /// limiters.GroupSession: 20 per minute per user, 30 s cooldown.
    pub group_session_limiter: MessageRateLimiter,
}

fn internal(text: String) -> GoError {
    GoError::chain(Sentinel::Internal, text)
}

/// strings.TrimSpace.
fn trim_space(s: &str) -> &str {
    s.trim_matches(char::is_whitespace)
}

/// models.PermCanReadChannel.
fn can_read(p: i64) -> bool {
    perm::has(p, perm::VIEW_CHANNEL) && perm::has(p, perm::bit("PermReadMessages").unwrap_or(0))
}

/// The members who may read, in member-list order, each once; a member the
/// resolver did not return has no permission (Go's zero map value).
fn readers_in_order(members: Vec<String>, perms: &HashMap<String, i64>) -> Vec<String> {
    let mut seen = HashSet::new();
    members
        .into_iter()
        .filter(|m| can_read(perms.get(m).copied().unwrap_or(0)) && seen.insert(m.clone()))
        .collect()
}

/// models.CreateKeyBackupRequest.
#[derive(Debug, Default)]
pub struct KeyBackupRequest {
    pub version: i64,
    pub algorithm: String,
    pub encrypted_data: String,
    pub nonce: String,
    pub salt: String,
}

impl KeyBackupRequest {
    /// Validate: the three blobs are required; an empty algorithm becomes
    /// aes-256-gcm.
    fn validate(&mut self) -> Result<(), &'static str> {
        if trim_space(&self.encrypted_data).is_empty() {
            return Err("encrypted_data is required");
        }
        if trim_space(&self.nonce).is_empty() {
            return Err("nonce is required");
        }
        if trim_space(&self.salt).is_empty() {
            return Err("salt is required");
        }
        if self.algorithm.is_empty() {
            self.algorithm = "aes-256-gcm".into();
        }
        Ok(())
    }
}

/// models.SenderKeyEnvelopeInput.
#[derive(Debug, Default, Clone)]
pub struct EnvelopeInput {
    pub recipient_user_id: String,
    pub recipient_device_id: String,
    pub message_type: i64,
    pub ciphertext: String,
}

/// models.CreateSenderKeyDistributionRequest.
#[derive(Debug, Default)]
pub struct Distribution {
    pub session_id: String,
    pub version: i64,
    pub envelopes: Vec<EnvelopeInput>,
}

impl Distribution {
    fn validate(&self) -> Result<(), String> {
        if trim_space(&self.session_id).is_empty() {
            return Err("session_id is required".into());
        }
        if self.version != 2 {
            return Err("version must be 2".into());
        }
        if self.envelopes.is_empty() {
            return Err("envelopes is required".into());
        }
        if self.envelopes.len() > MAX_ENVELOPES {
            return Err(format!("envelopes exceeds the maximum of {MAX_ENVELOPES}"));
        }
        for (i, e) in self.envelopes.iter().enumerate() {
            if trim_space(&e.recipient_user_id).is_empty() {
                return Err(format!("envelopes[{i}].recipient_user_id is required"));
            }
            if trim_space(&e.recipient_device_id).is_empty() {
                return Err(format!("envelopes[{i}].recipient_device_id is required"));
            }
            if trim_space(&e.ciphertext).is_empty() {
                return Err(format!("envelopes[{i}].ciphertext is required"));
            }
            if e.ciphertext.len() > MAX_CIPHERTEXT {
                return Err(format!(
                    "envelopes[{i}].ciphertext exceeds the maximum of {MAX_CIPHERTEXT} bytes"
                ));
            }
        }
        Ok(())
    }
}

/// json.Unmarshal(body, &models.CreateSenderKeyDistributionRequest): any
/// syntax or type error is a failure.
pub fn decode_distribution(value: Value) -> Option<Distribution> {
    let mut d = Distribution::default();
    let mut envelopes: Slice<EnvelopeInput> = Slice::new();
    let w = decode::walk(
        value,
        &["session_id", "version", "envelopes"],
        |i, v| match i {
            0 => decode::str(&mut d.session_id, v),
            1 => decode::int(&mut d.version, v),
            _ => envelopes.set(v, |e, v| {
                decode::walk(
                    v,
                    &[
                        "recipient_user_id",
                        "recipient_device_id",
                        "message_type",
                        "ciphertext",
                    ],
                    |j, v| match j {
                        0 => decode::str(&mut e.recipient_user_id, v),
                        1 => decode::str(&mut e.recipient_device_id, v),
                        2 => decode::int(&mut e.message_type, v),
                        _ => decode::str(&mut e.ciphertext, v),
                    },
                )
                .ok
            }),
        },
    );
    d.envelopes = envelopes.finish();
    w.ok.then_some(d)
}

impl E2ee {
    pub fn new(pool: PgPool, encryption_key: [u8; 32]) -> E2ee {
        E2ee {
            pool,
            backup_key: crate::gocrypto::derive_backup_hmac_key(&encryption_key),
            group_session_limiter: MessageRateLimiter::new(
                20,
                Duration::from_secs(60),
                Duration::from_secs(30),
            ),
        }
    }

    pub fn sweep(&self) {
        self.group_session_limiter.cleanup();
    }

    async fn conn(&self) -> E2eeResult<sqlx::pool::PoolConnection<sqlx::Postgres>> {
        self.pool
            .acquire()
            .await
            .map_err(|e| internal(format!("acquire: {e}", e = err_text(&e))))
    }

    // ------------------------------------------------------------ key backup

    /// UpsertKeyBackup.
    pub async fn upsert_backup(&self, user: &str, mut req: KeyBackupRequest) -> E2eeResult<()> {
        if let Err(text) = req.validate() {
            return Err(GoError::new(Sentinel::BadRequest, text));
        }
        let mac = crate::gocrypto::backup_hmac(
            &self.backup_key,
            user,
            req.version,
            &req.algorithm,
            &req.encrypted_data,
            &req.nonce,
            &req.salt,
        );
        let mut conn = self.conn().await?;
        sqlx::query(
            "INSERT INTO e2ee_key_backups (user_id, version, algorithm, encrypted_data, nonce, salt, backup_hmac) \
             VALUES ($1, $2, $3, $4, $5, $6, $7) ON CONFLICT(user_id) DO UPDATE SET \
             version = excluded.version, algorithm = excluded.algorithm, encrypted_data = excluded.encrypted_data, \
             nonce = excluded.nonce, salt = excluded.salt, backup_hmac = excluded.backup_hmac, \
             updated_at = CURRENT_TIMESTAMP",
        )
        .bind(user)
        .bind(req.version)
        .bind(&req.algorithm)
        .bind(&req.encrypted_data)
        .bind(&req.nonce)
        .bind(&req.salt)
        .bind(&mac)
        .execute(&mut *conn)
        .await
        .map_err(|e| {
            internal(format!(
                "failed to upsert key backup: failed to upsert key backup: {e}", e = err_text(&e)))
        })?;
        Ok(())
    }

    /// GetKeyBackup: the backup JSON, or "null" when there is none.
    pub async fn get_backup(&self, user: &str) -> E2eeResult<String> {
        let mut conn = self.conn().await?;
        let row = sqlx::query(concat!(
            "SELECT id, user_id, version, algorithm, encrypted_data, nonce, salt, backup_hmac, ",
            epoch_micros!("created_at"),
            ", ",
            epoch_micros!("updated_at"),
            " FROM e2ee_key_backups WHERE user_id = $1"
        ))
        .bind(user)
        .fetch_optional(&mut *conn)
        .await
        .map_err(|e| {
            internal(format!(
                "failed to get key backup: failed to get key backup: {e}",
                e = err_text(&e)
            ))
        })?;
        let Some(row) = row else {
            return Ok("null".into());
        };
        let scan = |e: sqlx::Error| {
            internal(format!(
                "failed to get key backup: failed to get key backup: {e}",
                e = err_text(&e)
            ))
        };
        let id: String = row.try_get(0).map_err(scan)?;
        let user_id: String = row.try_get(1).map_err(scan)?;
        let version: i64 = row.try_get(2).map_err(scan)?;
        let algorithm: String = row.try_get(3).map_err(scan)?;
        let data: String = row.try_get(4).map_err(scan)?;
        let nonce: String = row.try_get(5).map_err(scan)?;
        let salt: String = row.try_get(6).map_err(scan)?;
        let mac: Option<String> = row.try_get(7).map_err(scan)?;
        let created: Option<i64> = row.try_get(8).map_err(scan)?;
        let updated: Option<i64> = row.try_get(9).map_err(scan)?;
        let (Some(created), Some(updated)) = (created, updated) else {
            return Err(scan(sqlx::Error::Decode("NULL timestamp".into())));
        };
        let mac = mac.unwrap_or_default();
        if !mac.is_empty()
            && !crate::gocrypto::verify_backup_hmac(
                &self.backup_key,
                &mac,
                &user_id,
                version,
                &algorithm,
                &data,
                &nonce,
                &salt,
            )
        {
            eprintln!(
                "ERROR service.e2ee SECURITY: key backup HMAC mismatch, refusing tampered blob user_id={user}"
            );
            crate::logx::Rec::error(
                "service.e2ee",
                "SECURITY: key backup HMAC mismatch, refusing tampered blob",
            )
            .str("user_id", user)
            .forward();
            return Err(GoError::new(
                Sentinel::Internal,
                "key backup failed integrity check",
            ));
        }
        Ok(Obj::new()
            .str("id", &id)
            .str("user_id", &user_id)
            .raw("version", &version.to_string())
            .str("algorithm", &algorithm)
            .str("encrypted_data", &data)
            .str("nonce", &nonce)
            .str("salt", &salt)
            .raw("created_at", &json_string(&gotime::rfc3339_nano(created)))
            .raw("updated_at", &json_string(&gotime::rfc3339_nano(updated)))
            .finish())
    }

    /// DeleteKeyBackup.
    pub async fn delete_backup(&self, user: &str) -> E2eeResult<()> {
        let mut conn = self.conn().await?;
        sqlx::query("DELETE FROM e2ee_key_backups WHERE user_id = $1")
            .bind(user)
            .execute(&mut *conn)
            .await
            .map_err(|e| {
                internal(format!(
                    "failed to delete key backup: failed to delete key backup: {e}",
                    e = err_text(&e)
                ))
            })?;
        Ok(())
    }

    // ------------------------------------------------------------ group sessions

    /// authorizeGroupSession: the channel belongs to the server and the
    /// caller may read it (and send, when asked).
    async fn authorize(
        conn: &mut PgConnection,
        server: &str,
        channel: &str,
        user: &str,
        require_send: bool,
    ) -> E2eeResult<()> {
        let ch = channel_by_id(conn, channel)
            .await
            .map_err(|e| {
                internal(format!(
                    "failed to get channel: failed to get channel by id: {e}",
                    e = err_text(&e)
                ))
            })?
            .ok_or_else(|| {
                GoError::chain(Sentinel::NotFound, "failed to get channel: not found")
            })?;
        if ch.server_id != server {
            return Err(GoError::new(Sentinel::NotFound, "channel not found"));
        }
        let p = crate::permcache::channel(conn, user, channel)
            .await
            .map_err(|e| {
                internal(format!(
                    "failed to resolve channel permissions: {e}",
                    e = err_text(&e)
                ))
            })?;
        if !can_read(p) {
            return Err(GoError::new(
                Sentinel::Forbidden,
                "read messages permission required",
            ));
        }
        if require_send && !perm::has(p, perm::bit("PermSendMessages").unwrap_or(0)) {
            return Err(GoError::new(
                Sentinel::Forbidden,
                "send messages permission required",
            ));
        }
        Ok(())
    }

    /// deviceRepo.GetByUserAndDevice as an ownership check.
    async fn owns_device(conn: &mut PgConnection, user: &str, device: &str) -> E2eeResult<()> {
        let found = sqlx::query_scalar::<_, i32>(
            "SELECT 1 FROM user_devices WHERE user_id = $1 AND device_id = $2",
        )
        .bind(user)
        .bind(device)
        .fetch_optional(conn)
        .await
        .map_err(|e| {
            internal(format!(
                "failed to verify device ownership: failed to get device: {e}",
                e = err_text(&e)
            ))
        })?;
        if found.is_none() {
            return Err(GoError::new(
                Sentinel::Forbidden,
                "device does not belong to caller",
            ));
        }
        Ok(())
    }

    /// authorizedChannelRecipients: every server member who may read the
    /// channel, in member-list order.
    async fn authorized_recipients(
        conn: &mut PgConnection,
        server: &str,
        channel: &str,
    ) -> E2eeResult<Vec<String>> {
        let members: Vec<String> =
            sqlx::query_scalar("SELECT user_id FROM server_members WHERE server_id = $1")
                .bind(server)
                .fetch_all(&mut *conn)
                .await
                .map_err(|e| {
                    internal(format!(
                        "failed to list server members: failed to list member ids: {e}",
                        e = err_text(&e)
                    ))
                })?;
        // ResolveChannelPermissionsBulk: one probe and one batched read for
        // the whole roster, so an invalidation that lands mid-way discards
        // every verdict (cached hits included) instead of mixing old and new
        // ones, and a cold cache costs three statements, not three a member.
        let perms = crate::permcache::channel_bulk(conn, channel, &members)
            .await
            .map_err(|e| {
                internal(format!(
                    "failed to resolve channel permissions: {e}",
                    e = err_text(&e)
                ))
            })?;
        Ok(readers_in_order(members, &perms))
    }

    /// UpsertGroupSession: the recipients the event goes to.
    pub async fn upsert_group_session(
        &self,
        server: &str,
        channel: &str,
        user: &str,
        device: &str,
        req: &Distribution,
    ) -> E2eeResult<Vec<String>> {
        if let Err(text) = req.validate() {
            return Err(GoError::new(Sentinel::BadRequest, text));
        }
        let mut conn = self.conn().await?;
        Self::authorize(&mut conn, server, channel, user, true).await?;
        Self::owns_device(&mut conn, user, device).await?;
        let authorized: HashSet<String> = Self::authorized_recipients(&mut conn, server, channel)
            .await?
            .into_iter()
            .collect();
        for env in &req.envelopes {
            if !authorized.contains(&env.recipient_user_id) {
                return Err(GoError::new(
                    Sentinel::BadRequest,
                    format!(
                        "recipient {} is not a member with read access to this channel",
                        env.recipient_user_id
                    ),
                ));
            }
        }
        self.store_envelopes(&mut conn, channel, user, device, req)
            .await
            .map_err(|t| internal(format!("failed to upsert group session: {t}")))?;
        let mut seen = HashSet::new();
        Ok(req
            .envelopes
            .iter()
            .filter(|e| seen.insert(e.recipient_user_id.clone()))
            .map(|e| e.recipient_user_id.clone())
            .collect())
    }

    /// sqliteGroupSessionRepo.Upsert on PostgreSQL: every envelope and the
    /// prune to three generations per recipient device, in one transaction.
    async fn store_envelopes(
        &self,
        conn: &mut PgConnection,
        channel: &str,
        user: &str,
        device: &str,
        req: &Distribution,
    ) -> Result<(), String> {
        use sqlx::Connection;
        let mut tx = conn
            .begin()
            .await
            .map_err(|e| format!("failed to begin transaction: {e}", e = err_text(&e)))?;
        for env in &req.envelopes {
            sqlx::query(
                "INSERT INTO channel_sender_key_envelopes \
                 (channel_id, sender_user_id, sender_device_id, recipient_user_id, \
                  recipient_device_id, session_id, envelope_version, message_type, ciphertext) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) \
                 ON CONFLICT(channel_id, sender_user_id, sender_device_id, recipient_user_id, recipient_device_id, session_id) \
                 DO UPDATE SET envelope_version = excluded.envelope_version, message_type = excluded.message_type, \
                 ciphertext = excluded.ciphertext, created_at = CURRENT_TIMESTAMP",
            )
            .bind(channel)
            .bind(user)
            .bind(device)
            .bind(&env.recipient_user_id)
            .bind(&env.recipient_device_id)
            .bind(&req.session_id)
            .bind(req.version)
            .bind(env.message_type)
            .bind(&env.ciphertext)
            .execute(&mut *tx)
            .await
            .map_err(|e| {
                format!(
                    "failed to upsert envelope for recipient {}/{}: {e}",
                    env.recipient_user_id, env.recipient_device_id, e = err_text(&e))
            })?;
        }
        sqlx::query(
            "DELETE FROM channel_sender_key_envelopes \
             WHERE channel_id = $1 AND sender_user_id = $2 AND sender_device_id = $3 \
             AND insertion_order NOT IN ( \
               SELECT insertion_order FROM ( \
                 SELECT insertion_order, ROW_NUMBER() OVER ( \
                   PARTITION BY recipient_user_id, recipient_device_id \
                   ORDER BY created_at DESC, insertion_order DESC) AS rn \
                 FROM channel_sender_key_envelopes \
                 WHERE channel_id = $4 AND sender_user_id = $5 AND sender_device_id = $6 \
               ) ranked WHERE ranked.rn <= 3)",
        )
        .bind(channel)
        .bind(user)
        .bind(device)
        .bind(channel)
        .bind(user)
        .bind(device)
        .execute(&mut *tx)
        .await
        .map_err(|e| {
            format!(
                "failed to prune old envelope generations: {e}",
                e = err_text(&e)
            )
        })?;
        tx.commit()
            .await
            .map_err(|e| format!("failed to commit envelope upsert: {e}", e = err_text(&e)))
    }

    /// GetGroupSessions: the envelopes sealed for the caller's device.
    pub async fn group_sessions(
        &self,
        server: &str,
        channel: &str,
        user: &str,
        device: &str,
    ) -> E2eeResult<String> {
        let mut conn = self.conn().await?;
        Self::authorize(&mut conn, server, channel, user, false).await?;
        Self::owns_device(&mut conn, user, device).await?;
        let rows = sqlx::query(concat!(
            "SELECT sender_user_id, sender_device_id, session_id, envelope_version, message_type, ciphertext, ",
            epoch_micros!("created_at"),
            " FROM channel_sender_key_envelopes \
             WHERE channel_id = $1 AND recipient_user_id = $2 AND recipient_device_id = $3 \
             ORDER BY created_at DESC"
        ))
        .bind(channel)
        .bind(user)
        .bind(device)
        .fetch_all(&mut *conn)
        .await
        .map_err(|e| {
            internal(format!(
                "failed to get group sessions: failed to get sender key envelopes: {e}", e = err_text(&e)))
        })?;
        let mut items = Vec::with_capacity(rows.len());
        for r in &rows {
            let scan = |e: sqlx::Error| {
                internal(format!(
                    "failed to get group sessions: failed to scan sender key envelope: {e}",
                    e = err_text(&e)
                ))
            };
            let created: Option<i64> = r.try_get(6).map_err(scan)?;
            let created =
                created.ok_or_else(|| scan(sqlx::Error::Decode("NULL created_at".into())))?;
            items.push(
                Obj::new()
                    .str("sender_user_id", &r.try_get::<String, _>(0).map_err(scan)?)
                    .str(
                        "sender_device_id",
                        &r.try_get::<String, _>(1).map_err(scan)?,
                    )
                    .str("session_id", &r.try_get::<String, _>(2).map_err(scan)?)
                    .raw(
                        "version",
                        &r.try_get::<i64, _>(3).map_err(scan)?.to_string(),
                    )
                    .raw(
                        "message_type",
                        &r.try_get::<i64, _>(4).map_err(scan)?.to_string(),
                    )
                    .str("ciphertext", &r.try_get::<String, _>(5).map_err(scan)?)
                    .raw("created_at", &json_string(&gotime::rfc3339_nano(created)))
                    .finish(),
            );
        }
        Ok(format!("[{}]", items.join(",")))
    }

    /// GetSenderKeyRecipients: every device of every member who may read the
    /// channel, the caller's calling device excepted, without consuming a
    /// one-time prekey (ListDeviceBundlesNoOTP).
    pub async fn sender_key_recipients(
        &self,
        server: &str,
        channel: &str,
        user: &str,
        device: &str,
    ) -> E2eeResult<String> {
        let mut conn = self.conn().await?;
        Self::authorize(&mut conn, server, channel, user, true).await?;
        Self::owns_device(&mut conn, user, device).await?;
        let members = Self::authorized_recipients(&mut conn, server, channel).await?;
        let mut items = Vec::new();
        for member in &members {
            let rows = sqlx::query(
                "SELECT device_id, registration_id, identity_key, signing_key, signed_prekey_id, \
                 signed_prekey, signed_prekey_signature FROM user_devices WHERE user_id = $1 \
                 ORDER BY created_at ASC",
            )
            .bind(member)
            .fetch_all(&mut *conn)
            .await
            .map_err(|e| {
                internal(format!(
                    "failed to get prekey bundles for user {member}: {e}",
                    e = err_text(&e)
                ))
            })?;
            for r in &rows {
                let scan = |e: sqlx::Error| {
                    internal(format!(
                        "failed to get prekey bundles for user {member}: {e}",
                        e = err_text(&e)
                    ))
                };
                let device_id: String = r.try_get(0).map_err(scan)?;
                if member == user && device_id == device {
                    continue;
                }
                let mut o = Obj::new()
                    .str("user_id", member)
                    .str("device_id", &device_id)
                    .raw(
                        "registration_id",
                        &r.try_get::<i64, _>(1).map_err(scan)?.to_string(),
                    )
                    .str("identity_key", &r.try_get::<String, _>(2).map_err(scan)?);
                if let Some(k) = r.try_get::<Option<String>, _>(3).map_err(scan)? {
                    o = o.str("signing_key", &k);
                }
                items.push(
                    o.raw(
                        "signed_prekey_id",
                        &r.try_get::<i64, _>(4).map_err(scan)?.to_string(),
                    )
                    .str("signed_prekey", &r.try_get::<String, _>(5).map_err(scan)?)
                    .str(
                        "signed_prekey_signature",
                        &r.try_get::<String, _>(6).map_err(scan)?,
                    )
                    .finish(),
                );
            }
        }
        Ok(format!("[{}]", items.join(",")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roster_keeps_member_order_and_treats_a_missing_verdict_as_none() {
        let read = perm::VIEW_CHANNEL | perm::bit("PermReadMessages").unwrap();
        let members: Vec<String> = ["c", "a", "x", "b", "a"].map(String::from).into();
        let perms: HashMap<String, i64> = [
            ("a".to_string(), read),
            ("b".to_string(), perm::VIEW_CHANNEL),
            ("c".to_string(), perm::ALL),
        ]
        .into();
        assert_eq!(readers_in_order(members, &perms), ["c", "a"]);
    }

    fn parse(s: &str) -> Option<Distribution> {
        decode_distribution(crate::gojson::parse_document(s.as_bytes())?)
    }

    #[test]
    fn distribution_decodes_like_unmarshal() {
        let d = parse(r#"{"SESSION_ID":"s","version":2,"envelopes":[{"recipient_user_id":"u","recipient_device_id":"d","message_type":3,"ciphertext":"c"}]}"#).unwrap();
        assert_eq!(d.session_id, "s");
        assert_eq!(d.envelopes.len(), 1);
        assert_eq!(d.envelopes[0].message_type, 3);
        assert!(d.validate().is_ok());
        assert!(parse(r#"{"version":"2"}"#).is_none());
        assert!(parse(r#"{"envelopes":[{"message_type":1.5}]}"#).is_none());
        assert!(parse("[]").is_none());
        let d = parse("null").unwrap();
        assert_eq!(d.validate().unwrap_err(), "session_id is required");
    }

    #[test]
    fn distribution_validation_order() {
        let mut d = Distribution {
            session_id: "s".into(),
            version: 2,
            envelopes: vec![EnvelopeInput {
                recipient_user_id: "u".into(),
                recipient_device_id: " ".into(),
                ..Default::default()
            }],
        };
        assert_eq!(
            d.validate().unwrap_err(),
            "envelopes[0].recipient_device_id is required"
        );
        d.envelopes[0].recipient_device_id = "d".into();
        d.envelopes[0].ciphertext = "x".repeat(MAX_CIPHERTEXT + 1);
        assert_eq!(
            d.validate().unwrap_err(),
            "envelopes[0].ciphertext exceeds the maximum of 16384 bytes"
        );
        d.version = 1;
        assert_eq!(d.validate().unwrap_err(), "version must be 2");
    }
}
