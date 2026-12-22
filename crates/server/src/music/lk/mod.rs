//! The music bot's LiveKit publisher in pure Rust (plan-v2 §2): the only
//! code that names webrtc-rs or rtc types.
//! - `e2ee`: per-frame GCM encryption and the music room key provider (§11);
//! - `ogg`, `pump`: pion's oggreader, the pump thread and its pacing (§9, §10);
//! - `url`, `ws`, `validate`, `proto`: the signalling transport (§5, §6).
//!
//! The engine and the peer connections come later.

pub(crate) mod e2ee;
pub mod ogg;
pub mod proto;
mod proto_schema;
pub mod pump;
pub mod url;
pub mod validate;
pub mod ws;
