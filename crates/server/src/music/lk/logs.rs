//! Where the WebRTC stack's own log lines go.
//!
//! The Go bot never calls lksdk.SetLogger, so pion's lines go through the
//! SDK's default logger, stdr on the standard logger (server-sdk-go v2.19.0
//! logger.go:25, transport.go:232-235), and pkg/logx prints those as INFO
//! records with `via_stdlog=true`, stored nowhere. Its verbosity is 0:
//! Info, Warn and Error are written, Debug and Trace are not
//! (protocol logger/pionlogger/logadapter.go).
//!
//! webrtc-rs and its rtc crates write with the `log` facade, which discards
//! everything until a logger is installed. This one takes theirs and
//! nobody else's.

use log::{Level, LevelFilter, Log, Metadata, Record};
use std::sync::Once;

struct Stderr;

/// The record as pkg/logx prints a line of the standard logger; Warnw and
/// Errorw of stdr have no level of their own in the text.
fn line(level: Level, target: &str, text: &str) -> String {
    let scope = target.split("::").next().unwrap_or(target);
    let severity = if level == Level::Info {
        "\"level\"=0 "
    } else {
        ""
    };
    let text = format!(
        "\"logger\"={} {severity}\"msg\"={}",
        crate::social::go_quote(scope),
        crate::social::go_quote(text)
    );
    format!(
        "INFO {} via_stdlog=true",
        crate::admin::applog::safe_log_string(&text, 1024)
    )
}

fn ours(target: &str) -> bool {
    let krate = target.split("::").next().unwrap_or(target);
    krate == "webrtc" || krate == "rtc" || krate.starts_with("rtc_")
}

impl Log for Stderr {
    fn enabled(&self, m: &Metadata) -> bool {
        m.level() <= Level::Info && ours(m.target())
    }
    fn log(&self, r: &Record) {
        if self.enabled(r.metadata()) {
            eprintln!("{}", line(r.level(), r.target(), &r.args().to_string()));
        }
    }
    fn flush(&self) {}
}

/// Once per process, before the first connection.
pub fn install() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        if log::set_logger(&Stderr).is_ok() {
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
            assert_eq!(Stderr.enabled(&m), want, "{target} {level}");
        }
    }

    #[test]
    fn a_line_looks_like_gos() {
        assert_eq!(
            line(Level::Warn, "rtc_ice::agent", "a \"b\""),
            r#"INFO "logger"="rtc_ice" "msg"="a \"b\"" via_stdlog=true"#
        );
        assert!(line(Level::Info, "webrtc", "x").contains(r#""level"=0 "msg"="x""#));
    }
}
