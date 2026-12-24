//! handlers/dm_device_roster.go and services/dm_device_roster.go: the
//! device references of an encrypted DM's participants, read through the
//! devices domain's readDeviceRoster.

use super::{Dms, DmsResult, internal};
use crate::auth::repo::user_by_id;
use crate::goresp::{self, GoError, Sentinel, error_message};
use crate::social;
use crate::web::{App, Ctx, HandlerFuture};
use axum::http::{HeaderValue, StatusCode, header};
use sqlx::PgConnection;
use std::sync::Arc;

fn forbidden(detail: &str) -> GoError {
    GoError::new(Sentinel::Forbidden, detail)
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
        // readDeviceRoster, shared with the group roster.
        let roster = crate::devices::read_roster(&mut c, &members).await?;
        Ok(format!("{}}}", roster.fields_json()))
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
