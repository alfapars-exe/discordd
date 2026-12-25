//! What the listener (subscriber.rs) is made of: the server's own LiveKit
//! modules, compiled in by path (they are the same files, so the listener
//! speaks the signalling and the frame format of parity-notes/music.md),
//! and the listener's parts in `listener/`.
//!
//! The server is a binary, not a library, and its `lk` modules name a few
//! of their siblings. Those that matter here are real files too; the rest
//! (logging, error quoting, the voice service) are the small stand-ins
//! below. `cargo test` does not compile this library with `cfg(test)`: the
//! server's unit tests run in the server. The listener's are in tests/.
// The server's modules: a listener needs part of each.
#![allow(dead_code, unused_imports, clippy::result_unit_err)]

#[path = "../../src/music/ctx.rs"]
pub mod ctx;
#[path = "../../src/gohttp/mod.rs"]
pub mod gohttp;
#[path = "../../src/gojson.rs"]
pub mod gojson;
#[path = "../../src/gotime.rs"]
pub mod gotime;
#[path = "../../src/msgextras/gourl.rs"]
pub mod gourl;
#[path = "../../src/music/lk/mod.rs"]
pub mod lk;
#[path = "../../src/localtime.rs"]
pub mod localtime;
#[path = "../../src/voice/wire.rs"]
pub mod wire;

pub mod listener;
pub mod signal;

/// `super::super::service` of the lk modules.
pub mod service {
    pub use crate::ctx::{CallerCtx, CancelToken};
}

pub mod msgextras {
    pub use crate::gourl;
}

pub mod voice {
    pub mod livekit {
        pub use crate::wire::{Field, Fields};
    }

    /// The voice service's room key: a listener is told its key.
    pub struct Voice;

    impl Voice {
        pub fn music_room_key(&self, _room: &str) -> Result<(String, u32), String> {
            Err("no voice service in the listener".to_string())
        }
    }
}

pub mod admin {
    pub mod applog {
        pub fn safe_log_string(s: &str, max: usize) -> String {
            s.chars().take(max).collect()
        }
    }
}

pub mod goresp {
    pub fn json_string(s: &str) -> String {
        serde_json::Value::from(s).to_string()
    }
}

pub mod social {
    pub fn go_quote(s: &str) -> String {
        format!("{s:?}")
    }
}

pub mod logx {
    pub struct Rec(String);

    impl Rec {
        pub fn error(component: &str, message: &str) -> Rec {
            Rec(format!("ERROR {component} {message}"))
        }
        pub fn err(self, key: &str, v: impl std::fmt::Display) -> Rec {
            Rec(format!("{} {key}={v}", self.0))
        }
        pub fn raw(self, key: &str, v: impl std::fmt::Display) -> Rec {
            self.err(key, v)
        }
        pub fn log(self) {
            eprintln!("{}", self.0);
        }
    }
}

pub mod ops {
    pub mod backup {
        pub fn exit_text(status: std::process::ExitStatus) -> String {
            status.to_string()
        }
    }
}
