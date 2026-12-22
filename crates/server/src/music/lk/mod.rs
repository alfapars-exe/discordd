//! The music bot's LiveKit publisher in pure Rust (plan-v2 §2): the only
//! code that names webrtc-rs or rtc types.
//!
//! Wired into the service: `pump` (pumpOggToTrack, the sample clock and the
//! ffmpeg argv, driven by pipeline.rs and service.rs's PlaybackCtl) and
//! `e2ee`'s prepareMusicFrameEncryptor (media.rs's first connect step).
//!
//! Not wired yet, so `dead_code` is allowed on exactly these until the
//! engine and the peer connections use them (plan-v2 steps 7 and 8):
//! - in `e2ee`, `ogg` and `pump`, item by item: the per-frame encryptor
//!   and the decryptor (the test listener's), `bytes_read`, the
//!   packetizer, `TrackWriter`, `PacketSink` and `ReadyGate`;
//! - the whole of `url`, `ws`, `validate`, `proto` and `proto_schema`: the
//!   signalling transport (§5, §6).

pub(crate) mod e2ee;
pub mod ogg;
#[allow(dead_code)]
pub mod proto;
#[allow(dead_code)]
mod proto_schema;
pub mod pump;
#[allow(dead_code)]
pub mod url;
#[allow(dead_code)]
pub mod validate;
#[allow(dead_code)]
pub mod ws;
