//! services/music_bot_pipeline.go connectBotToRoom (lines 39-140) and
//! music_bot_connection_setup.go: the bot's LiveKit participant.
//!
//! Go joins with the LiveKit Go SDK (pion) and sends ffmpeg's Opus pages
//! through its own frame encryptor. Here the same is being built in pure
//! Rust on webrtc-rs (`lk/`, plan-v2). The steps before the join are Go's,
//! in Go's order and with Go's texts and log records:
//! 1. prepareMusicFrameEncryptor (`lk::e2ee`): the bare `music room E2EE key
//!    source is unavailable` without a voice service (connection_setup.go:18,
//!    returned unwrapped by connectBotToRoom, pipeline.go:41-44), then the
//!    four reads of the room key;
//! 2. the LiveKit instance of the server (pipeline.go:45-51);
//! 3. the bot token (musicBotRoomToken, connection_setup.go:32-60);
//! 4. `dialing livekit`, the access re-check (pipeline.go:57-74).
//!
//! The join itself (`room.JoinWithContextAndToken`, pipeline.go:75-80) needs
//! the engine and the peer connections, which are not built yet. Until they
//! are, the join fails the way Go's failed join is reported: the Error
//! record `connectBotToRoom: livekit dial failed` and `livekit connect: <e>`,
//! with <e> = [`NOT_AVAILABLE`], or the caller context's error when that
//! context has already ended (lksdk's join returns `ctx.Err()` then).

use super::lk::e2ee::{MusicRoomKeySource, OsIv, prepare_music_frame_encryptor};
use super::{BoxFut, ConnectErr, ConnectRequest, MediaRoom, MusicMedia};
use std::sync::Arc;

const LOG: &str = "service.musicbot";

/// The token's validity (SetValidFor(24 * time.Hour)).
const TOKEN_VALID_SECS: i64 = 24 * 60 * 60;

/// The stub's join error: what this build cannot do yet.
pub const NOT_AVAILABLE: &str = "music audio publisher is not available in this build";

/// The production media: LiveKit through the pure-Rust publisher.
pub struct LiveKitMedia;

impl MusicMedia for LiveKitMedia {
    fn connect(&self, req: ConnectRequest) -> BoxFut<'_, Result<Arc<dyn MediaRoom>, ConnectErr>> {
        Box::pin(connect(req))
    }
}

fn failed(text: String) -> ConnectErr {
    ConnectErr::Failed(text)
}

/// connectBotToRoom up to the join.
async fn connect(req: ConnectRequest) -> Result<Arc<dyn MediaRoom>, ConnectErr> {
    connect_with(crate::voice::get(), req).await
}

/// [`connect`] with the voice service (the room key source) given.
pub(super) async fn connect_with(
    voice: Option<Arc<crate::voice::Voice>>,
    req: ConnectRequest,
) -> Result<Arc<dyn MediaRoom>, ConnectErr> {
    // prepareMusicFrameEncryptor, before any instance lookup. Its error is
    // returned as it is, with no log record (pipeline.go:41-44).
    let source = voice.clone().map(|v| v as Arc<dyn MusicRoomKeySource>);
    let _encryptor =
        prepare_music_frame_encryptor(source, &req.room_name, Arc::new(OsIv)).map_err(failed)?;
    let Some(voice) = voice else {
        // prepare fails without a voice service; never reached.
        return Err(failed(
            "music room E2EE key source is unavailable".to_string(),
        ));
    };

    let instance = match crate::voice::repo::instance_by_server(&voice.pool, &req.server_id).await {
        Ok(Some(i)) => i,
        Ok(None) => {
            crate::logx::Rec::error(LOG, "connectBotToRoom: livekit instance lookup failed")
                .str("server_id", &req.server_id)
                .err("err", "not found")
                .log();
            return Err(failed("livekit instance lookup: not found".to_string()));
        }
        Err(e) => {
            crate::logx::Rec::error(LOG, "connectBotToRoom: livekit instance lookup failed")
                .str("server_id", &req.server_id)
                .err("err", &e.to_string())
                .log();
            return Err(failed(format!("livekit instance lookup: {e}")));
        }
    };
    eprintln!(
        "INFO {LOG} connectBotToRoom: livekit instance resolved url={} self_hosted={}",
        instance.url, !instance.is_platform_managed
    );

    // musicBotRoomToken.
    let api_key = match crate::voice::token::decrypt(&voice, &instance.api_key) {
        Ok(k) => k,
        Err(e) => {
            crate::logx::Rec::error(LOG, "connectBotToRoom: api key decrypt failed")
                .str("instance_id", &instance.id)
                .err("err", &e)
                .log();
            return Err(failed(format!("api key decrypt: {e}")));
        }
    };
    let api_secret = match crate::voice::token::decrypt(&voice, &instance.api_secret) {
        Ok(k) => k,
        Err(e) => {
            crate::logx::Rec::error(LOG, "connectBotToRoom: api secret decrypt failed")
                .str("instance_id", &instance.id)
                .err("err", &e)
                .log();
            return Err(failed(format!("api secret decrypt: {e}")));
        }
    };
    let identity = format!("{}:{}", crate::voice::MUSIC_BOT_USER_ID, req.channel_id);
    let grant = crate::voice::livekit::VideoGrant {
        room_join: true,
        room: req.room_name.clone(),
        can_publish: Some(true),
        can_subscribe: Some(true),
        can_publish_data: Some(false),
        ..Default::default()
    };
    let _token = crate::voice::livekit::access_token(
        &api_key,
        &api_secret,
        &identity,
        "MusicBot",
        &grant,
        TOKEN_VALID_SECS,
    )
    .map_err(|e| failed(format!("jwt: {e}")))?;

    eprintln!(
        "INFO {LOG} connectBotToRoom: dialing livekit url={} room={}",
        instance.url, req.room_name
    );
    // RecheckMusicAccess before the join; a refusal leaves a room that was
    // never joined (Go's room.Disconnect() then writes nothing).
    (req.recheck)().await.map_err(ConnectErr::Access)?;

    // room.JoinWithContextAndToken: not built yet.
    let text = match req.ctx.err() {
        Some(e) => e.to_string(),
        None => NOT_AVAILABLE.to_string(),
    };
    crate::logx::Rec::error(LOG, "connectBotToRoom: livekit dial failed")
        .str("url", &instance.url)
        .err("err", &text)
        .log();
    Err(failed(format!("livekit connect: {text}")))
}
