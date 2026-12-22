//! The music bot's LiveKit signalling transport in pure Rust (plan-v2 §5,
//! §6): the URLs the Go SDK builds, the gorilla-style WebSocket dial and
//! frames, the `/rtc/validate` request, and the signal protobuf messages.
//! No peer connection here; the engine that drives it comes later.

pub mod proto;
mod proto_schema;
pub mod url;
pub mod validate;
pub mod ws;
