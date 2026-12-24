//! The music bot's LiveKit publisher in pure Rust (plan-v2 §2): the only
//! code that names webrtc-rs or rtc types.
//!
//! - `pump`, `ogg`: ffmpeg's Ogg pages to RTP packets on the pump thread;
//! - `e2ee`: the frame encryption;
//! - `track`: the published track (binding, writer task);
//! - `url`, `ws`, `validate`, `proto`, `proto_schema`: signalling;
//! - `engine`, `pc`, `xr`, `unread`: the RTC engine and its peer connections;
//! - `logs`: where webrtc-rs' log lines go;
//! - `remotes`: the other participants, for a resume's SyncState.
//!
//! media.rs's connectBotToRoom drives them. What the server itself does not
//! use yet carries an `allow(dead_code)` of its own that names its user.

pub(crate) mod e2ee;
pub mod engine;
pub mod logs;
pub mod ogg;
pub mod pc;
pub mod proto;
mod proto_schema;
pub mod pump;
mod remotes;
pub mod track;
pub mod unread;
pub mod url;
pub mod validate;
pub mod ws;
pub mod xr;
