//! handlers/clip_recording.go: the checks before the voice state.
//!
//! clipRecordingService reads the in-memory voice state (Snapshot) and its
//! in-memory recording sessions. Until voice is ported nobody can be in a
//! voice channel and no session can start, so every route answers what Go
//! answers for a caller outside voice. The spots are marked `// VOICE:`.

use crate::auth::handlers::{body_limit, read_body};
use crate::gojson::{self, Kind};
use crate::goresp::{self, GoError, Sentinel};
use crate::web::{App, Ctx, HandlerFuture};
use axum::body::Body;
use axum::http::{Response, StatusCode};
use std::sync::Arc;

/// clipActor: a non-bot user inside a server context.
fn actor(ctx: &Ctx) -> Result<(), Response<Body>> {
    match &ctx.user {
        Some(u) if !u.is_bot && !ctx.server_id.is_empty() => Ok(()),
        _ => Err(goresp::error(
            &GoError::bare(Sentinel::Unauthorized),
            &ctx.request_id,
        )),
    }
}

/// Snapshot with no voice state for the caller.
fn not_in_voice(ctx: &Ctx) -> Response<Body> {
    goresp::error(
        &GoError::new(Sentinel::Forbidden, "recorder is not in this voice channel"),
        &ctx.request_id,
    )
}

/// GET /api/servers/{serverId}/voice/clips/consent.
pub fn consent(_app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        if let Err(res) = actor(&ctx) {
            return res;
        }
        // VOICE: clipRecordingService.Snapshot reads the caller's voice state.
        not_in_voice(&ctx)
    })
}

/// POST /api/servers/{serverId}/voice/clips/start.
pub fn start(_app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        if let Err(res) = actor(&ctx) {
            return res;
        }
        let limit = body_limit(&ctx);
        let body = read_body(&mut ctx, limit).await;
        let (fields, result) = gojson::decode(&body, &[("channel_id", Kind::Str)]);
        if result.is_err() || fields[0].string().is_empty() {
            return goresp::error_message(StatusCode::BAD_REQUEST, "channel_id is required");
        }
        // VOICE: clipRecordingService.Start snapshots the voice channel and
        // keeps the session in memory.
        not_in_voice(&ctx)
    })
}

/// POST /api/servers/{serverId}/voice/clips/{recordingId}/stop.
pub fn stop(_app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        if let Err(res) = actor(&ctx) {
            return res;
        }
        let limit = body_limit(&ctx);
        let body = read_body(&mut ctx, limit).await;
        let (fields, result) = gojson::decode(
            &body,
            &[("channel_id", Kind::Str), ("duration_ms", Kind::Int)],
        );
        if result.is_err() || fields[0].string().is_empty() {
            return goresp::error_message(StatusCode::BAD_REQUEST, "invalid request body");
        }
        let duration = fields[1].int().unwrap_or(0);
        if !(0..=3_600_000).contains(&duration) {
            return goresp::error(
                &GoError::new(Sentinel::BadRequest, "invalid clip duration"),
                &ctx.request_id,
            );
        }
        // VOICE: the recording sessions live in clipRecordingService's memory.
        goresp::error(
            &GoError::new(Sentinel::NotFound, "recording session not found"),
            &ctx.request_id,
        )
    })
}
