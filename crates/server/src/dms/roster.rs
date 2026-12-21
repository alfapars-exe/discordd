//! handlers/dm_device_roster.go and services/dm_device_roster.go: the
//! device references of an encrypted DM's participants. The device list is
//! read here directly (the Device.* domain is ported elsewhere).

use super::{Dms, DmsResult, internal};
use crate::auth::repo::user_by_id;
use crate::goresp::{self, GoError, Obj, Sentinel, error_message, json_string};
use crate::social;
use crate::web::{App, Ctx, HandlerFuture};
use axum::http::{HeaderValue, StatusCode, header};
use sha2::{Digest, Sha256};
use sqlx::PgConnection;
use std::sync::Arc;

fn forbidden(detail: &str) -> GoError {
    GoError::new(Sentinel::Forbidden, detail)
}

/// The key revision of one device: sha256 over a domain tag and
/// json.Marshal([identity_key, signing_key, registration_id]).
fn key_revision(identity: &str, signing: Option<&str>, registration: i64) -> String {
    let encoded = format!(
        "[{},{},{registration}]",
        json_string(identity),
        signing.map_or("null".to_string(), json_string)
    );
    let mut h = Sha256::new();
    h.update(b"hichat-device-roster-v1\x00");
    h.update(encoded.as_bytes());
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// ListDevices reduced to what the roster needs; a NULL time fails the
/// scan as in Go.
async fn device_refs(
    db: &mut PgConnection,
    user: &str,
) -> Result<Vec<(String, String)>, sqlx::Error> {
    let rows: Vec<(String, String, Option<String>, i64, bool)> = sqlx::query_as(
        "SELECT device_id, identity_key, signing_key, registration_id, \
         (last_seen_at IS NULL OR created_at IS NULL) \
         FROM user_devices WHERE user_id = $1 ORDER BY created_at DESC",
    )
    .bind(user)
    .fetch_all(db)
    .await?;
    let mut out = Vec::with_capacity(rows.len());
    for (device, identity, signing, registration, null_time) in rows {
        if null_time {
            return Err(sqlx::Error::Decode(
                "converting NULL to time.Time is unsupported".into(),
            ));
        }
        out.push((
            device,
            key_revision(&identity, signing.as_deref(), registration),
        ));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

impl Dms {
    /// GetDeviceRosterMembers.
    async fn roster_members(
        &self,
        db: &mut PgConnection,
        user: &str,
        channel: &str,
    ) -> DmsResult<Vec<String>> {
        let ch = Self::membership(db, user, channel).await?;
        if ch.status != "accepted" || !ch.e2ee {
            return Err(forbidden("encrypted DM is not active"));
        }
        let other = ch.other(user);
        if other == user {
            return Ok(vec![user.to_string()]);
        }
        let actor = user_by_id(db, user)
            .await
            .map_err(|e| internal("get user", e))?
            .ok_or_else(|| GoError::bare(Sentinel::NotFound))?;
        if actor.is_platform_admin {
            return Ok(vec![ch.user1, ch.user2]);
        }
        if social::repo::is_blocked(db, user, &other)
            .await
            .map_err(|e| internal("failed to check DM roster block status", e))?
        {
            return Err(forbidden("DM participant is blocked"));
        }
        let friends = Self::are_friends(db, user, &other)
            .await
            .map_err(|e| internal("failed to check DM roster friendship", e))?;
        let recipient = user_by_id(db, &other)
            .await
            .map_err(|e| internal("get user", e))?
            .ok_or_else(|| GoError::bare(Sentinel::NotFound))?;
        if recipient.dm_privacy == "friends_only" && !friends {
            return Err(forbidden("recipient only accepts friends"));
        }
        if !friends {
            let history = super::repo::has_messages(db, channel)
                .await
                .map_err(|e| internal("failed to check DM roster history", e))?;
            if !history
                && !Self::can_create(db, user, &other)
                    .await
                    .map_err(|e| internal("server DM policy", e))?
            {
                return Err(forbidden("shared-server DM permission denied"));
            }
        }
        Ok(vec![ch.user1, ch.user2])
    }

    async fn roster(&self, user: &str, channel: &str) -> DmsResult<String> {
        let mut c = self.conn().await?;
        let members = self.roster_members(&mut c, user, channel).await?;
        let mut list = Vec::with_capacity(members.len());
        for member in members {
            let refs = device_refs(&mut c, &member)
                .await
                .map_err(|e| internal("failed to read conversation device roster", e))?;
            let devices: Vec<String> = refs
                .iter()
                .map(|(device, revision)| {
                    Obj::new()
                        .str("device_id", device)
                        .str("key_revision", revision)
                        .finish()
                })
                .collect();
            list.push(
                Obj::new()
                    .str("user_id", &member)
                    .raw("devices", &format!("[{}]", devices.join(",")))
                    .finish(),
            );
        }
        Ok(Obj::new()
            .raw("version", "1")
            .raw("members", &format!("[{}]", list.join(",")))
            .finish())
    }
}

/// GET /api/dms/{channelId}/device-roster.
pub fn get(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let mut res = match ctx.user.as_ref() {
            None => error_message(StatusCode::UNAUTHORIZED, "unauthorized"),
            Some(u) => match app.dms.roster(&u.id, &ctx.path_value("channelId")).await {
                Ok(json) => goresp::success(StatusCode::OK, &json),
                Err(e) => goresp::error(&e, &ctx.request_id),
            },
        };
        res.headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        res
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_revision_hashes_the_marshalled_triple() {
        let mut h = Sha256::new();
        h.update(b"hichat-device-roster-v1\x00[\"k\\u003c\",null,7]");
        let want: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(key_revision("k<", None, 7), want);
    }
}
