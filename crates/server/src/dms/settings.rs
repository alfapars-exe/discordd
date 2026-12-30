//! handlers/dm_settings.go, services/dm_settings_service.go and
//! repository sqlite_dm_settings.go: per-user hide, pin and mute.

use super::repo::{self, Flag};
use super::{Dms, DmsResult, internal, strings_json};
use crate::gojson::{self, Kind};
use crate::goresp::{self, Obj, error_code, error_message};
use crate::gotime::{now_nanos, rfc3339_nanos};
use crate::web::{App, Ctx, HandlerFuture};
use axum::body::Body;
use axum::http::{Response, StatusCode};
use std::sync::Arc;

/// models.MuteForeverSentinel.
const MUTE_FOREVER: &str = "9999-12-31 23:59:59";

/// MuteDMRequest.ParseMutedUntil: None for an invalid duration.
fn muted_until(duration: &str) -> Option<String> {
    let secs: i128 = match duration {
        "1h" => 3600,
        "8h" => 8 * 3600,
        "7d" => 7 * 24 * 3600,
        "forever" => return Some(MUTE_FOREVER.to_string()),
        _ => return None,
    };
    let text = rfc3339_nanos(now_nanos() + secs * 1_000_000_000);
    // "2006-01-02 15:04:05" in UTC.
    Some(text[..19].replace('T', " "))
}

/// broadcastSettingsUpdate: a map[string]string, keys sorted.
pub(super) fn broadcast_update(user: &str, channel: &str, action: &str) {
    crate::messages::hubcast::to_user(
        user,
        "dm_settings_update",
        &Obj::new()
            .str("action", action)
            .str("dm_channel_id", channel)
            .finish(),
    );
}

enum Change {
    Flag(Flag, bool, &'static str),
    Mute(String),
    Unmute,
}

impl Dms {
    async fn change_setting(&self, user: &str, channel: &str, change: Change) -> DmsResult<()> {
        let mut c = self.conn().await?;
        Self::membership(&mut c, user, channel).await?;
        let (result, context) = match &change {
            Change::Flag(flag, value, context) => (
                repo::set_flag(&mut c, user, channel, *flag, *value).await,
                *context,
            ),
            Change::Mute(until) => (
                repo::set_muted_until(&mut c, user, channel, until).await,
                "failed to mute DM",
            ),
            Change::Unmute => (
                repo::delete_mute(&mut c, user, channel).await,
                "failed to unmute DM",
            ),
        };
        result.map_err(|e| internal(context, e))?;
        let action = match change {
            Change::Flag(Flag::Hidden, true, _) => "hidden",
            Change::Flag(Flag::Hidden, false, _) => "unhidden",
            Change::Flag(Flag::Pinned, true, _) => "pinned",
            Change::Flag(Flag::Pinned, false, _) => "unpinned",
            Change::Mute(_) => "muted",
            Change::Unmute => "unmuted",
        };
        broadcast_update(user, channel, action);
        Ok(())
    }

    /// GetDMSettings.
    async fn settings(&self, user: &str) -> DmsResult<String> {
        let mut c = self.conn().await?;
        let pinned = repo::pinned_channel_ids(&mut c, user)
            .await
            .map_err(|e| internal("failed to get pinned DM IDs", e))?;
        let muted = repo::muted_channel_ids(&mut c, user)
            .await
            .map_err(|e| internal("failed to get muted DM IDs", e))?;
        Ok(Obj::new()
            .raw("pinned_channel_ids", &strings_json(&pinned))
            .raw("muted_channel_ids", &strings_json(&muted))
            .finish())
    }
}

fn user_of(ctx: &Ctx) -> Result<String, Response<Body>> {
    ctx.user
        .as_ref()
        .map(|u| u.id.clone())
        .ok_or_else(|| error_message(StatusCode::UNAUTHORIZED, "user not found in context"))
}

fn no_content() -> Response<Body> {
    let mut res = Response::new(Body::empty());
    *res.status_mut() = StatusCode::NO_CONTENT;
    res
}

/// GET /api/dms/settings.
pub fn get_settings(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = match user_of(&ctx) {
            Ok(u) => u,
            Err(res) => return res,
        };
        match app.dms.settings(&user).await {
            Ok(json) => goresp::success(StatusCode::OK, &json),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

fn setting(app: Arc<App>, ctx: Ctx, change: Change) -> HandlerFuture {
    Box::pin(async move {
        let user = match user_of(&ctx) {
            Ok(u) => u,
            Err(res) => return res,
        };
        let channel = ctx.path_value("channelId");
        match app.dms.change_setting(&user, &channel, change).await {
            Ok(()) => no_content(),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// POST /api/dms/{channelId}/hide.
pub fn hide(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    setting(
        app,
        ctx,
        Change::Flag(Flag::Hidden, true, "failed to hide DM"),
    )
}

/// DELETE /api/dms/{channelId}/hide.
pub fn unhide(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    setting(
        app,
        ctx,
        Change::Flag(Flag::Hidden, false, "failed to unhide DM"),
    )
}

/// POST /api/dms/{channelId}/pin.
pub fn pin(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    setting(
        app,
        ctx,
        Change::Flag(Flag::Pinned, true, "failed to pin DM"),
    )
}

/// DELETE /api/dms/{channelId}/pin.
pub fn unpin(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    setting(
        app,
        ctx,
        Change::Flag(Flag::Pinned, false, "failed to unpin DM"),
    )
}

/// DELETE /api/dms/{channelId}/mute.
pub fn unmute(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    setting(app, ctx, Change::Unmute)
}

/// POST /api/dms/{channelId}/mute.
pub fn mute(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = match user_of(&ctx) {
            Ok(u) => u,
            Err(res) => return res,
        };
        let limit = crate::auth::handlers::body_limit(&ctx);
        let body = crate::auth::handlers::read_body(&mut ctx, limit).await;
        let (f, decoded) = gojson::decode(&body, &[("duration", Kind::Str)]);
        if decoded.is_err() {
            return error_message(StatusCode::BAD_REQUEST, "invalid request body");
        }
        let Some(until) = muted_until(&f[0].string()) else {
            return error_code(
                StatusCode::BAD_REQUEST,
                "invalid duration",
                "VALIDATION_FAILED",
            );
        };
        let channel = ctx.path_value("channelId");
        match app
            .dms
            .change_setting(&user, &channel, Change::Mute(until))
            .await
        {
            Ok(()) => no_content(),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mute_durations() {
        assert_eq!(muted_until("forever").as_deref(), Some(MUTE_FOREVER));
        assert!(muted_until("2h").is_none());
        let t = muted_until("1h").unwrap();
        assert_eq!(t.len(), 19);
        assert_eq!(&t[10..11], " ");
    }
}
