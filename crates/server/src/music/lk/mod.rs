//! The music bot's LiveKit publisher in pure Rust (plan-v2 §2): the only
//! code that names webrtc-rs or rtc types.
//!
//! Wired into the service: `pump` (pumpOggToTrack, the sample clock and the
//! ffmpeg argv, driven by pipeline.rs and service.rs's PlaybackCtl) and
//! `e2ee`'s prepareMusicFrameEncryptor (media.rs's first connect step).
//!
//! Not wired yet, so `dead_code` is allowed on them until the engine and
//! the peer connections use them (plan-v2 steps 7 and 8):
//! - `e2ee`: the per-frame encryptor and the decryptor (the test listener's);
//! - `ogg`: `bytes_read`;
//! - `pump`: the packetizer, `TrackWriter`, `PacketSink` and `ReadyGate`;
//! - `url`, `ws`, `validate`, `proto`: the signalling transport (§5, §6).

#[allow(dead_code)]
pub(crate) mod e2ee;
#[allow(dead_code)]
pub mod ogg;
#[allow(dead_code)]
pub mod proto;
#[allow(dead_code)]
mod proto_schema;
#[allow(dead_code)]
pub mod pump;
#[allow(dead_code)]
pub mod url;
#[allow(dead_code)]
pub mod validate;
#[allow(dead_code)]
pub mod ws;
