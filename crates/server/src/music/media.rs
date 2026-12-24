//! services/music_bot_pipeline.go connectBotToRoom (lines 39-140) and
//! music_bot_connection_setup.go: the bot's LiveKit participant.
//!
//! Go joins with the LiveKit Go SDK (pion); here `lk/` does, in pure Rust on
//! webrtc-rs (plan-v2). Both send ffmpeg's Opus pages through the server's
//! own frame encryptor. The steps, their order, their texts and their log
//! records are Go's:
//! 1. prepareMusicFrameEncryptor (`lk::e2ee`): the bare `music room E2EE key
//!    source is unavailable` without a voice service (connection_setup.go:18,
//!    returned unwrapped by connectBotToRoom, pipeline.go:41-44), then the
//!    four reads of the room key;
//! 2. the LiveKit instance of the server (pipeline.go:45-51);
//! 3. the bot token (musicBotRoomToken, connection_setup.go:32-60);
//! 4. `dialing livekit`, the access re-check, the join with 10 s and the
//!    caller's context (pipeline.go:57-83);
//! 5. re-check, the track, re-check, PublishTrack, re-check
//!    (pipeline.go:84-126). A refused re-check leaves the room; so does a
//!    failed join or publication, before its log record.
//!
//! The bot instance's half (`stopping` on a refused re-check, the race with
//! stopBot, `bot joined room`) is service.rs's `connect_bot`.

use super::lk::e2ee::{MusicRoomKeySource, OsIv, prepare_music_frame_encryptor};
use super::lk::engine::{ConnectParams, Engine, EngineEvents};
use super::lk::pump::CtxErr;
use super::lk::pump::FrameEncryptor;
use super::lk::track::MusicTrack;
use super::pipeline::TrackOut;
use super::{BoxFut, ConnectErr, ConnectRequest, MediaRoom, MusicMedia};
use crate::goresp::{GoError, Sentinel};
use std::sync::Arc;

const LOG: &str = "service.musicbot";

/// The token's validity (SetValidFor(24 * time.Hour)).
const TOKEN_VALID_SECS: i64 = 24 * 60 * 60;

/// The production media: LiveKit through the pure-Rust publisher.
pub struct LiveKitMedia;

impl MusicMedia for LiveKitMedia {
    fn connect(&self, req: ConnectRequest) -> BoxFut<'_, Result<Arc<dyn MediaRoom>, ConnectErr>> {
        Box::pin(connect(req))
    }
}

fn failed(text: String) -> ConnectErr {
    ConnectErr::Failed {
        text,
        deadline: false,
    }
}

/// The room's callbacks (lksdk.RoomCallback, pipeline.go:58-72).
struct RoomEvents {
    on_disconnected: Box<dyn Fn() + Send + Sync>,
}

impl EngineEvents for RoomEvents {
    fn on_disconnected(&self, _reason: i32) {
        (self.on_disconnected)();
    }

    // OnMediaTrack: the bot subscribes to the room, as Go's does
    // (AutoSubscribe stays on), and never reads what it gets. What the
    // server is told about it is lk/unread.rs'.
    //
    // OnMessage: nothing to do. What the server says of the bot's own track
    // (its mutes, TrackUnpublished) the engine answers itself.
}

/// The joined room with its published track.
struct LiveKitRoom {
    engine: Arc<Engine>,
    track: Arc<MusicTrack>,
    sid: String,
}

impl MediaRoom for LiveKitRoom {
    fn output(&self) -> TrackOut {
        let gate = self.engine.gate().clone();
        TrackOut {
            sink: Box::new(self.track.output()),
            ready: Box::new(move || gate.ready()),
        }
    }

    /// Room.Disconnect (room.go:522-532): Leave, the engine's Close, then
    /// closeTracks (room.go:784-786).
    fn disconnect(&self) -> BoxFut<'_, ()> {
        Box::pin(async move {
            self.engine.disconnect().await;
            self.track.close();
        })
    }

    fn pub_sid(&self) -> String {
        self.sid.clone()
    }
}

/// connectBotToRoom.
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
    let encryptor =
        prepare_music_frame_encryptor(source, &req.room_name, Arc::new(OsIv)).map_err(failed)?;
    let Some(voice) = voice else {
        // prepare fails without a voice service; never reached.
        return Err(failed(
            "music room E2EE key source is unavailable".to_string(),
        ));
    };

    // GetByServerID runs under the caller's context; its text wraps every
    // error but ErrNotFound (repository/sqlite_livekit_instances.go:80-98).
    let looked_up = tokio::select! {
        biased;
        e = req.ctx.done() => Err((e.to_string(), e == CtxErr::DeadlineExceeded)),
        r = crate::voice::repo::instance_by_server(&voice.pool, &req.server_id) => {
            r.map_err(|e| (e.to_string(), false))
        }
    };
    let missing = matches!(looked_up, Ok(None));
    let looked_up = match looked_up {
        Ok(Some(i)) => Ok(i),
        Ok(None) => Err(("not found".to_string(), false)),
        Err((e, deadline)) => Err((
            format!("failed to get livekit instance by server: {e}"),
            deadline,
        )),
    };
    let instance = match looked_up {
        Ok(i) => i,
        Err((e, deadline)) => {
            crate::logx::Rec::error(LOG, "connectBotToRoom: livekit instance lookup failed")
                .str("server_id", &req.server_id)
                .err("err", &e)
                .log();
            let text = format!("livekit instance lookup: {e}");
            return Err(if missing {
                ConnectErr::NoInstance(super::MusicErr::Go(GoError::chain(
                    Sentinel::NotFound,
                    text,
                )))
            } else {
                ConnectErr::Failed { text, deadline }
            });
        }
    };
    crate::logx::Rec::info(LOG, "connectBotToRoom: livekit instance resolved")
        .str("url", &instance.url)
        .raw("self_hosted", !instance.is_platform_managed)
        .log();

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
    let token = crate::voice::livekit::access_token(
        &api_key,
        &api_secret,
        &identity,
        "MusicBot",
        &grant,
        TOKEN_VALID_SECS,
    )
    .map_err(|e| failed(format!("jwt: {e}")))?;

    crate::logx::Rec::info(LOG, "connectBotToRoom: dialing livekit")
        .str("url", &instance.url)
        .str("room", &req.room_name)
        .log();
    // RecheckMusicAccess before the join; a refusal leaves a room that was
    // never joined (Go's room.Disconnect() then writes nothing).
    (req.recheck)().await.map_err(ConnectErr::Access)?;

    super::lk::logs::install();
    let engine = Engine::new(
        &instance.url,
        &token,
        ConnectParams::default(),
        Arc::new(RoomEvents {
            on_disconnected: req.on_disconnected,
        }),
    );
    if let Err(e) = engine.join(&req.ctx).await {
        engine.disconnect().await;
        crate::logx::Rec::error(LOG, "connectBotToRoom: livekit dial failed")
            .str("url", &instance.url)
            .err("err", &e.text)
            .log();
        return Err(ConnectErr::Failed {
            text: format!("livekit connect: {}", e.text),
            deadline: e.deadline,
        });
    }
    crate::logx::Rec::info(LOG, "connectBotToRoom: livekit connected")
        .str("room", &req.room_name)
        .log();
    recheck_or_leave(&req.recheck, &engine).await?;

    // NewLocalSampleTrack: it cannot fail for Opus, so Go's `track create`
    // text has no counterpart.
    let track = MusicTrack::new(Box::new(encryptor) as Box<dyn FrameEncryptor + Send>);
    recheck_or_leave(&req.recheck, &engine).await?;

    let info = match engine.publish_track(&track).await {
        Ok(info) => info,
        Err(e) => {
            engine.disconnect().await;
            crate::logx::Rec::error(LOG, "connectBotToRoom: publish track failed")
                .err("err", &e)
                .log();
            return Err(failed(format!("publish track: {e}")));
        }
    };
    recheck_or_leave(&req.recheck, &engine).await?;
    Ok(Arc::new(LiveKitRoom {
        engine,
        track,
        sid: info.sid,
    }))
}

/// RecheckMusicAccess on a joined room; a refusal leaves it. `recheck` has
/// marked the bot as stopping by then, as Go does before its Disconnect: the
/// server may answer our Leave with its own, which is an OnDisconnected.
async fn recheck_or_leave(
    recheck: &super::service::AccessCheck,
    engine: &Arc<Engine>,
) -> Result<(), ConnectErr> {
    if let Err(e) = recheck().await {
        engine.disconnect().await;
        return Err(ConnectErr::Access(e));
    }
    Ok(())
}
