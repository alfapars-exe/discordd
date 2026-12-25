//! The LiveKit SDK's log lines, and the WebRTC stack's.
//!
//! The Go bot never calls lksdk.SetLogger, so the SDK and pion write with
//! the SDK's default logger: stdr on the standard logger (server-sdk-go
//! v2.19.0 logger.go:25, transport.go:232-235), which pkg/logx bridges into
//! Info records with `via_stdlog=true`, whatever the line's own severity.
//! stdr's verbosity is 0: Infow, Warnw and Errorw are written, Debugw (and
//! pion's Debug and Trace) are not, so neither are they here.
//!
//! [`info`] and [`error`] are the SDK's Infow/Warnw and Errorw for the
//! engine. webrtc-rs and its rtc crates write with the `log` facade, which
//! discards everything until a logger is installed; [`install`]'s takes
//! theirs and nobody else's, in the form pion's lines have.

use crate::social::go_quote;
use log::{Level, LevelFilter, Log, Metadata, Record};
use std::sync::Once;

/// A string value as funcr writes it.
pub fn q(s: &str) -> String {
    go_quote(s)
}

/// What funcr makes of the SDK's `attempt`: a struct without an exported
/// field.
pub const EMPTY: &str = "{}";

fn values(line: &mut String, kv: &[(&str, &str)]) {
    for (k, v) in kv {
        line.push_str(&format!(" \"{k}\"={v}"));
    }
}

fn info_line(msg: &str, kv: &[(&str, &str)]) -> String {
    let mut line = format!("\"level\"=0 \"msg\"={}", q(msg));
    values(&mut line, kv);
    line
}

fn error_line(msg: &str, err: &str, kv: &[(&str, &str)]) -> String {
    let mut line = format!("\"msg\"={} \"error\"={}", q(msg), q(err));
    values(&mut line, kv);
    line
}

/// Infow and Warnw (which puts its error last, as "error"): the values are
/// written as given, see [`q`].
pub fn info(msg: &str, kv: &[(&str, &str)]) {
    crate::logx::stdlog(&info_line(msg, kv));
}

/// Errorw.
pub fn error(msg: &str, err: &str, kv: &[(&str, &str)]) {
    crate::logx::stdlog(&error_line(msg, err, kv));
}

struct Bridge;

/// pionlogger's scope for a crate: `rtc_ice` is pion's `ice`, and the peer
/// connection's own lines are `pc`.
fn scope(target: &str) -> &str {
    let krate = target.split("::").next().unwrap_or(target);
    match krate.strip_prefix("rtc_") {
        Some(s) => s,
        None => "pc",
    }
}

/// pionIgnoredPrefixes (protocol logger/pionlogger/logger.go).
fn ignored(scope: &str, text: &str) -> bool {
    let prefixes: &[&str] = match scope {
        "ice" => &[
            "pingAllCandidates called with no candidate pairs",
            "failed to send packet: io: read/write on closed pipe",
            "Ignoring remote candidate with tcpType active",
            "discard message from",
            "Failed to discover mDNS candidate",
            "Failed to read from candidate tcp",
            "remote mDNS candidate added, but mDNS is disabled",
        ],
        "pc" => &[
            "Failed to accept RTCP stream is already closed",
            "Failed to accept RTP stream is already closed",
            "Incoming unhandled RTCP ssrc",
        ],
        "turn" => &[
            "error when handling datagram",
            "Failed to send ChannelData from allocation",
            "Failed to handle datagram",
        ],
        _ => &[],
    };
    prefixes.iter().any(|p| text.starts_with(p))
}

/// logAdapter: Warnf is Warnw without an error, Errorf Errorw with nil.
/// None for a line pionlogger drops.
fn line(level: Level, target: &str, text: &str) -> Option<String> {
    let scope = scope(target);
    if ignored(scope, text) {
        return None;
    }
    Some(if level == Level::Error {
        format!("pion.{scope}: \"msg\"={} \"error\"=null", q(text))
    } else {
        format!("pion.{scope}: {}", info_line(text, &[]))
    })
}

fn ours(target: &str) -> bool {
    let krate = target.split("::").next().unwrap_or(target);
    krate == "webrtc" || krate == "rtc" || krate.starts_with("rtc_")
}

impl Log for Bridge {
    fn enabled(&self, m: &Metadata) -> bool {
        m.level() <= Level::Info && ours(m.target())
    }
    fn log(&self, r: &Record) {
        if self.enabled(r.metadata())
            && let Some(l) = line(r.level(), r.target(), &r.args().to_string())
        {
            crate::logx::stdlog(&l);
        }
    }
    fn flush(&self) {}
}

/// Once per process, before the first connection.
pub fn install() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        if log::set_logger(&Bridge).is_ok() {
            log::set_max_level(LevelFilter::Info);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_webrtc_stack_is_written() {
        for (target, level, want) in [
            ("webrtc::peer_connection::driver", Level::Error, true),
            ("rtc_ice::agent", Level::Warn, true),
            ("rtc::peer_connection", Level::Info, true),
            ("rtc_ice::agent", Level::Debug, false),
            ("sqlx::query", Level::Error, false),
            ("rtcp_thing", Level::Error, false),
        ] {
            let m = Metadata::builder().target(target).level(level).build();
            assert_eq!(Bridge.enabled(&m), want, "{target} {level}");
        }
    }

    /// The wanted lines are the SDK's own, written by a program that joined
    /// a scripted server with server-sdk-go v2.19.0.
    #[test]
    fn a_line_looks_like_gos() {
        assert_eq!(
            line(
                Level::Info,
                "rtc_ice::agent",
                "Setting new connection state: Checking"
            )
            .unwrap(),
            r#"pion.ice: "level"=0 "msg"="Setting new connection state: Checking""#
        );
        assert_eq!(
            line(Level::Warn, "webrtc::peer_connection", "a \"b\"").unwrap(),
            r#"pion.pc: "level"=0 "msg"="a \"b\"""#
        );
        assert_eq!(
            line(Level::Error, "rtc::x", "x").unwrap(),
            r#"pion.pc: "msg"="x" "error"=null"#
        );
        assert_eq!(line(Level::Warn, "rtc_ice", "discard message from x"), None);
        assert_eq!(
            info_line(
                "published track",
                &[("name", &q("music")), ("source", &q("MICROPHONE"))]
            ),
            r#""level"=0 "msg"="published track" "name"="music" "source"="MICROPHONE""#
        );
        assert_eq!(
            error_line(
                "could not unpublish track",
                "could not find the track",
                &[("trackID", &q("TR_x"))]
            ),
            r#""msg"="could not unpublish track" "error"="could not find the track" "trackID"="TR_x""#
        );
    }
}
