//! ws/event.go's P2P payloads and ws/p2p_signal_validation.go: what the
//! P2P ops read from a client frame, `P2PSignalData.Validate`, and the
//! relayed signal as json.Marshal writes it.
//!
//! Go never decodes a frame's `d` directly: ws.Event.Data is an `any`, so
//! the handlers decode `json.Marshal(event.Data)`. Every decoder here takes
//! that re-marshalled text (`normalize`): keys sorted, exact duplicates
//! collapsed to the last, numbers printed as float64, strings HTML-escaped.

use crate::gojson::{self, Kind, Value};
use crate::goresp::{Obj, json_string};

/// json.Marshal(event.Data); None when the frame's `d` holds a number
/// outside float64 (Go refuses the whole message before dispatch).
pub fn normalize(data: Option<&str>) -> Option<String> {
    crate::game::wire::remarshal(data)
}

/// P2PCallInitiateData: (receiver_id, call_type). None is a decode error
/// (the frame is dropped without a record).
pub fn decode_initiate(normalized: &str) -> Option<(String, String)> {
    let (f, result) = gojson::decode(
        normalized.as_bytes(),
        &[("receiver_id", Kind::Str), ("call_type", Kind::Str)],
    );
    result.ok()?;
    Some((f[0].string(), f[1].string()))
}

/// P2PCallAcceptData / P2PCallDeclineData: the call id.
pub fn decode_call_id(normalized: &str) -> Option<String> {
    let (f, result) = gojson::decode(normalized.as_bytes(), &[("call_id", Kind::Str)]);
    result.ok()?;
    Some(f[0].string())
}

/// handleP2PCallEnd: no payload, `null` and `{}` end the user's call
/// whatever its id (older clients); any other object must carry a non-empty
/// string under the exact key `call_id`. None drops the frame.
pub fn decode_end(normalized: &str) -> Option<String> {
    match gojson::parse_document(normalized.as_bytes())? {
        Value::Null => Some(String::new()),
        Value::Object(members) if members.is_empty() => Some(String::new()),
        Value::Object(members) => {
            match members.into_iter().filter(|(k, _)| k == "call_id").last() {
                Some((_, Value::Str(id))) if !id.is_empty() => Some(id),
                _ => None,
            }
        }
        _ => None,
    }
}

/// ws.P2PMediaSource.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Source {
    pub mid: String,
    pub source: String,
}

/// ws.P2PSignalData.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Signal {
    pub call_id: String,
    /// `type`: "offer", "answer" or "ice-candidate".
    pub kind: String,
    pub sdp: String,
    /// json.Marshal of the `any` the candidate decoded into; None is nil.
    pub candidate: Option<String>,
    pub media_protocol: i64,
    pub description_id: String,
    pub description_revision: u64,
    pub reply_to_description_id: String,
    pub capabilities: Vec<String>,
    pub sources: Vec<Source>,
}

const FIELDS: [&str; 10] = [
    "call_id",
    "type",
    "sdp",
    "candidate",
    "media_protocol",
    "description_id",
    "description_revision",
    "reply_to_description_id",
    "capabilities",
    "sources",
];

/// A slice field while it is decoded. encoding/json decodes an array into
/// the slice it finds: element i of a second array (a key that differs only
/// in case) starts from what the backing array holds at i, also past the
/// current length; `[]` and `null` drop the backing array.
struct Slice<T> {
    backing: Vec<T>,
    len: usize,
}

impl<T: Default> Slice<T> {
    fn new() -> Self {
        Slice {
            backing: Vec::new(),
            len: 0,
        }
    }
    fn clear(&mut self) {
        self.backing.clear();
        self.len = 0;
    }
    /// The array's elements, each decoded into its slot by `element`.
    fn fill(
        &mut self,
        items: &[Value],
        element: impl Fn(&mut T, &Value) -> Option<()>,
    ) -> Option<()> {
        for (i, item) in items.iter().enumerate() {
            if i >= self.backing.len() {
                self.backing.push(T::default());
            }
            element(&mut self.backing[i], item)?;
        }
        self.len = items.len();
        if items.is_empty() {
            self.backing.clear();
        }
        Some(())
    }
    fn finish(mut self) -> Vec<T> {
        self.backing.truncate(self.len);
        self.backing
    }
}

/// A string field: `null` leaves it, anything but a string is a type error.
fn set_string(dst: &mut String, v: &Value) -> Option<()> {
    match v {
        Value::Null => {}
        Value::Str(s) => dst.clone_from(s),
        _ => return None,
    }
    Some(())
}

/// json.Unmarshal(normalized, &P2PSignalData). None is any decode error:
/// handleP2PSignal returns without a record.
pub fn decode(normalized: &str) -> Option<Signal> {
    let raw = normalized.as_bytes();
    let members = match gojson::parse_document(raw)? {
        Value::Null => return Some(Signal::default()),
        Value::Object(members) => members,
        _ => return None,
    };
    let spans = gojson::object_spans(raw)?;
    let mut s = Signal::default();
    let mut capabilities: Slice<String> = Slice::new();
    let mut sources: Slice<Source> = Slice::new();
    for ((key, value), (_, span)) in members.iter().zip(spans.iter()) {
        let Some(i) = gojson::field_index(&FIELDS, key) else {
            continue;
        };
        match FIELDS[i] {
            "call_id" => set_string(&mut s.call_id, value)?,
            "type" => set_string(&mut s.kind, value)?,
            "sdp" => set_string(&mut s.sdp, value)?,
            "description_id" => set_string(&mut s.description_id, value)?,
            "reply_to_description_id" => set_string(&mut s.reply_to_description_id, value)?,
            // An `any`: every value replaces the last, null clears it.
            "candidate" => {
                s.candidate = match value {
                    Value::Null => None,
                    _ => Some(normalized[span.clone()].to_string()),
                }
            }
            "media_protocol" => match value {
                Value::Null => {}
                Value::Num(n) => s.media_protocol = n.parse::<i64>().ok()?,
                _ => return None,
            },
            "description_revision" => match value {
                Value::Null => {}
                Value::Num(n) => s.description_revision = n.parse::<u64>().ok()?,
                _ => return None,
            },
            "capabilities" => match value {
                Value::Null => capabilities.clear(),
                Value::Array(items) => capabilities.fill(items, set_string)?,
                _ => return None,
            },
            _ => match value {
                Value::Null => sources.clear(),
                Value::Array(items) => sources.fill(items, |dst, item| match item {
                    Value::Null => Some(()),
                    Value::Object(fields) => {
                        for (k, v) in fields {
                            match gojson::field_index(&["mid", "source"], k) {
                                Some(0) => set_string(&mut dst.mid, v)?,
                                Some(_) => set_string(&mut dst.source, v)?,
                                None => {}
                            }
                        }
                        Some(())
                    }
                    _ => None,
                })?,
                _ => return None,
            },
        }
    }
    s.capabilities = capabilities.finish();
    s.sources = sources.finish();
    Some(s)
}

/// The description ids a v1 signal may carry: uuid.Parse accepts it, it is
/// not the nil UUID and it is written in the canonical 36-character form
/// (either case).
fn valid_id(value: &str) -> bool {
    let b = value.as_bytes();
    b.len() == 36
        && b.iter().enumerate().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => *c == b'-',
            _ => c.is_ascii_hexdigit(),
        })
        && b.iter().any(|c| !matches!(c, b'0' | b'-'))
}

/// p2pMID: `^[A-Za-z0-9_-]{1,32}$`.
fn valid_mid(mid: &str) -> bool {
    (1..=32).contains(&mid.len())
        && mid
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
}

/// The ICE half of Validate: the candidate as an RTCIceCandidateInit with
/// bounded members and nothing else.
fn valid_candidate(encoded: &str) -> bool {
    if encoded.len() > 8192 {
        return false;
    }
    let Some(Value::Object(members)) = gojson::parse_document(encoded.as_bytes()) else {
        return false;
    };
    let mut has_candidate = false;
    for (key, value) in &members {
        let ok = match (key.as_str(), value) {
            // json.Unmarshal of null into a string leaves it empty.
            ("candidate", Value::Null) => true,
            ("candidate", Value::Str(text)) => text.len() <= 4096,
            ("sdpMid" | "usernameFragment", Value::Null) => true,
            ("sdpMid" | "usernameFragment", Value::Str(text)) => text.len() <= 256,
            ("sdpMLineIndex", Value::Null) => true,
            ("sdpMLineIndex", Value::Num(n)) => n
                .parse::<f64>()
                .is_ok_and(|f| (0.0..=65535.0).contains(&f) && f.trunc() == f),
            _ => false,
        };
        if !ok {
            return false;
        }
        has_candidate |= key == "candidate";
    }
    has_candidate
}

impl Signal {
    /// P2PSignalData.Validate.
    pub fn valid(&self) -> bool {
        if self.call_id.is_empty() || self.call_id.len() > 128 {
            return false;
        }
        if !matches!(self.kind.as_str(), "offer" | "answer" | "ice-candidate") {
            return false;
        }
        let no_v1 = self.description_id.is_empty()
            && self.description_revision == 0
            && self.reply_to_description_id.is_empty()
            && self.capabilities.is_empty()
            && self.sources.is_empty();
        if self.kind == "ice-candidate" {
            return self.sdp.is_empty()
                && self.media_protocol == 0
                && no_v1
                && self.candidate.as_deref().is_some_and(valid_candidate);
        }
        if self.sdp.is_empty() || self.sdp.len() > 30000 || self.candidate.is_some() {
            return false;
        }
        if self.media_protocol == 0 {
            return no_v1;
        }
        if self.media_protocol != 1
            || self.description_revision == 0
            || self.description_revision > 9_007_199_254_740_991
        {
            return false;
        }
        if !valid_id(&self.description_id) || self.capabilities.len() > 1 || self.sources.len() > 4
        {
            return false;
        }
        if self.kind == "offer" {
            if !self.reply_to_description_id.is_empty() {
                return false;
            }
        } else if !valid_id(&self.reply_to_description_id) {
            return false;
        }
        if self.capabilities.iter().any(|c| c != "screen-audio-v1") {
            return false;
        }
        let mut mids: Vec<&str> = Vec::new();
        let mut kinds: Vec<&str> = Vec::new();
        for source in &self.sources {
            if !valid_mid(&source.mid)
                || mids.contains(&source.mid.as_str())
                || kinds.contains(&source.source.as_str())
            {
                return false;
            }
            mids.push(&source.mid);
            kinds.push(&source.source);
            match source.source.as_str() {
                "microphone" | "camera" | "screen-video" => {}
                "screen-audio" if self.capabilities.len() == 1 => {}
                _ => return false,
            }
        }
        true
    }

    /// json.Marshal(P2PSignalData): everything after `type` is omitempty.
    pub fn to_json(&self) -> String {
        let mut o = Obj::new()
            .str("call_id", &self.call_id)
            .str("type", &self.kind);
        if !self.sdp.is_empty() {
            o = o.str("sdp", &self.sdp);
        }
        if let Some(candidate) = &self.candidate {
            o = o.raw("candidate", candidate);
        }
        if self.media_protocol != 0 {
            o = o.raw("media_protocol", &self.media_protocol.to_string());
        }
        if !self.description_id.is_empty() {
            o = o.str("description_id", &self.description_id);
        }
        if self.description_revision != 0 {
            o = o.raw(
                "description_revision",
                &self.description_revision.to_string(),
            );
        }
        if !self.reply_to_description_id.is_empty() {
            o = o.str("reply_to_description_id", &self.reply_to_description_id);
        }
        if !self.capabilities.is_empty() {
            let items: Vec<String> = self.capabilities.iter().map(|c| json_string(c)).collect();
            o = o.raw("capabilities", &format!("[{}]", items.join(",")));
        }
        if !self.sources.is_empty() {
            let items: Vec<String> = self
                .sources
                .iter()
                .map(|s| {
                    Obj::new()
                        .str("mid", &s.mid)
                        .str("source", &s.source)
                        .finish()
                })
                .collect();
            o = o.raw("sources", &format!("[{}]", items.join(",")));
        }
        o.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID1: &str = "00000000-0000-4000-8000-000000000001";

    /// A named change to a valid signal that Validate must refuse.
    type Mutation = (&'static str, fn(&mut Signal));

    fn read(frame_d: &str) -> Option<Signal> {
        decode(&normalize(Some(frame_d))?)
    }

    /// validP2PDescription (ws/p2p_signal_validation_test.go).
    fn description() -> Signal {
        Signal {
            call_id: "call".into(),
            kind: "offer".into(),
            sdp: "v=0".into(),
            media_protocol: 1,
            description_id: ID1.into(),
            description_revision: 1,
            capabilities: vec!["screen-audio-v1".into()],
            sources: vec![
                Source {
                    mid: "0".into(),
                    source: "microphone".into(),
                },
                Source {
                    mid: "1".into(),
                    source: "screen-audio".into(),
                },
            ],
            ..Signal::default()
        }
    }

    fn ice(candidate: &str) -> Signal {
        Signal {
            call_id: "call".into(),
            kind: "ice-candidate".into(),
            candidate: normalize(Some(candidate)).filter(|c| c != "null"),
            ..Signal::default()
        }
    }

    #[test]
    fn end_payloads_follow_the_wire_compatibility_test() {
        // TestP2PCallEndWireCompatibility.
        let end = |d: Option<&str>| decode_end(&normalize(d)?);
        assert_eq!(end(None), Some(String::new()));
        assert_eq!(end(Some("null")), Some(String::new()));
        assert_eq!(end(Some("{}")), Some(String::new()));
        assert_eq!(
            end(Some(r#"{"call_id":"selected","user_id":"spoofed"}"#)),
            Some("selected".into())
        );
        // The last of two equal keys is the map's value.
        assert_eq!(
            end(Some(r#"{"call_id":"a","call_id":"b"}"#)),
            Some("b".into())
        );
        for dropped in [
            r#""text""#,
            "[1]",
            "5",
            r#"{"call_id":5}"#,
            r#"{"call_id":""}"#,
            r#"{"call_id":null}"#,
            r#"{"other":1}"#,
            r#"{"CALL_ID":"x"}"#,
            r#"{"call_id":"x","n":1e999}"#,
        ] {
            assert_eq!(end(Some(dropped)), None, "{dropped}");
        }
    }

    #[test]
    fn call_payloads_decode_like_the_typed_structs() {
        let init = |d: Option<&str>| decode_initiate(&normalize(d)?);
        assert_eq!(
            init(Some(r#"{"receiver_id":"r","call_type":"video"}"#)),
            Some(("r".into(), "video".into()))
        );
        // Missing fields decode; the handler refuses them with a warning.
        assert_eq!(init(None), Some((String::new(), String::new())));
        assert_eq!(init(Some("{}")), Some((String::new(), String::new())));
        assert_eq!(init(Some(r#""text""#)), None);
        assert_eq!(init(Some("[1]")), None);
        assert_eq!(init(Some(r#"{"receiver_id":5,"call_type":"voice"}"#)), None);
        // Keys that differ in case are read in sorted order: the exact
        // lower-case name comes last and wins.
        assert_eq!(
            init(Some(
                r#"{"receiver_id":"a","RECEIVER_ID":"b","call_type":"v"}"#
            )),
            Some(("a".into(), "v".into()))
        );
        let id = |d: &str| decode_call_id(&normalize(Some(d))?);
        assert_eq!(id(r#"{"call_id":"c"}"#), Some("c".into()));
        assert_eq!(id("null"), Some(String::new()));
        assert_eq!(id(r#"{"call_id":5}"#), None);
    }

    #[test]
    fn signals_decode_like_json_unmarshal() {
        let s = read(
            r#"{"type":"ice-candidate","call_id":"c","candidate":{"sdpMLineIndex":1.0,"candidate":"","sdpMid":null},"extra":true,"sdp":""}"#,
        )
        .unwrap();
        assert_eq!(
            s.to_json(),
            r#"{"call_id":"c","type":"ice-candidate","candidate":{"candidate":"","sdpMLineIndex":1,"sdpMid":null}}"#
        );
        assert!(s.valid());
        // Case variants in sorted order; a null leaves a string and a
        // number, and clears a candidate and a slice.
        let s = read(
            r#"{"call_id":"c","CALL_ID":"zzz","Type":"offer","sdp":null,"SDP":"upper","CANDIDATE":{"a":1},"candidate":null,
                "MEDIA_PROTOCOL":1,"media_protocol":null,"DESCRIPTION_REVISION":7,"description_revision":null,
                "CAPABILITIES":["a","b"],"capabilities":null}"#,
        )
        .unwrap();
        assert_eq!(
            s.to_json(),
            r#"{"call_id":"c","type":"offer","sdp":"upper","media_protocol":1,"description_revision":7}"#
        );
        assert_eq!(read("null"), Some(Signal::default()));
        assert_eq!(read("{}"), Some(Signal::default()));
        // -0 is an int but not a uint64 (strconv.ParseUint).
        assert_eq!(read(r#"{"media_protocol":-0}"#).unwrap().media_protocol, 0);
        assert_eq!(read(r#"{"description_revision":-0}"#), None);
        // float64 on the way in: 2^53+1 arrives as 2^53.
        assert_eq!(
            read(r#"{"description_revision":9007199254740993}"#)
                .unwrap()
                .description_revision,
            9_007_199_254_740_992
        );
        assert_eq!(
            read(r#"{"description_revision":9007199254740991.0}"#)
                .unwrap()
                .description_revision,
            9_007_199_254_740_991
        );
        for refused in [
            r#""text""#,
            "[1]",
            "5",
            "true",
            r#"{"call_id":true}"#,
            r#"{"sdp":5}"#,
            r#"{"media_protocol":1.5}"#,
            r#"{"media_protocol":"1"}"#,
            r#"{"media_protocol":1e20}"#,
            r#"{"description_revision":-1}"#,
            r#"{"description_revision":1e21}"#,
            r#"{"description_revision":18446744073709551615}"#,
            r#"{"capabilities":"x"}"#,
            r#"{"capabilities":[1]}"#,
            r#"{"sources":[1]}"#,
            r#"{"sources":{"mid":"0"}}"#,
            r#"{"sources":[{"mid":1}]}"#,
            r#"{"x":1e999}"#,
        ] {
            assert_eq!(read(refused), None, "{refused}");
        }
        // Any JSON value is a candidate until Validate looks at it.
        assert_eq!(
            read(r#"{"candidate":false}"#).unwrap().candidate.as_deref(),
            Some("false")
        );
    }

    #[test]
    fn a_second_array_decodes_into_the_first_ones_slice() {
        // Vectors from encoding/json (go1.27.5).
        let out = |d: &str| read(d).unwrap().to_json();
        assert_eq!(
            out(
                r#"{"SOURCES":[{"mid":"0","source":"microphone"},{"mid":"9","source":"camera"}],"sources":[{"mid":"1"}]}"#
            ),
            r#"{"call_id":"","type":"","sources":[{"mid":"1","source":"microphone"}]}"#
        );
        assert_eq!(
            out(
                r#"{"SOURCES":[{"mid":"0","source":"microphone"},{"mid":"9","source":"camera"}],"Sources":[{"mid":"1"}],"sources":[{},{}]}"#
            ),
            r#"{"call_id":"","type":"","sources":[{"mid":"1","source":"microphone"},{"mid":"9","source":"camera"}]}"#
        );
        assert_eq!(
            out(
                r#"{"SOURCES":[{"mid":"0","source":"microphone"}],"sources":[{"MID":"5","mid":null}]}"#
            ),
            r#"{"call_id":"","type":"","sources":[{"mid":"5","source":"microphone"}]}"#
        );
        assert_eq!(
            out(r#"{"SOURCES":[{"mid":"0","source":"microphone"}],"sources":[null]}"#),
            r#"{"call_id":"","type":"","sources":[{"mid":"0","source":"microphone"}]}"#
        );
        assert_eq!(
            out(
                r#"{"sources":[{"mid":"0","source":"microphone","x":1},null,{"MID":"a","Source":"b"}]}"#
            ),
            r#"{"call_id":"","type":"","sources":[{"mid":"0","source":"microphone"},{"mid":"","source":""},{"mid":"a","source":"b"}]}"#
        );
        assert_eq!(
            out(r#"{"CAPABILITIES":["screen-audio-v1","b"],"capabilities":[null]}"#),
            r#"{"call_id":"","type":"","capabilities":["screen-audio-v1"]}"#
        );
        assert_eq!(
            out(
                r#"{"CAPABILITIES":["a","b","c"],"Capabilities":["x"],"capabilities":[null,null,null,null]}"#
            ),
            r#"{"call_id":"","type":"","capabilities":["x","b","c",""]}"#
        );
        assert_eq!(
            out(r#"{"CAPABILITIES":["a","b","c"],"Capabilities":[],"capabilities":[null,null]}"#),
            r#"{"call_id":"","type":"","capabilities":["",""]}"#
        );
        assert_eq!(
            out(r#"{"CAPABILITIES":["a","b"],"capabilities":[]}"#),
            r#"{"call_id":"","type":""}"#
        );
    }

    #[test]
    fn validation_follows_the_go_table() {
        // TestP2PSignalValidation.
        assert!(description().valid());
        let mutations: [Mutation; 16] = [
            ("unknown-type", |d| d.kind = "source-map".into()),
            ("long-sdp", |d| d.sdp = "x".repeat(30001)),
            ("partial", |d| d.media_protocol = 0),
            ("unsupported", |d| d.media_protocol = 2),
            ("zero-revision", |d| d.description_revision = 0),
            ("unsafe-js-number", |d| {
                d.description_revision = 9_007_199_254_740_992
            }),
            ("invalid-id", |d| d.description_id = "invalid".into()),
            ("answer-no-relation", |d| d.kind = "answer".into()),
            ("offer-relation", |d| {
                d.reply_to_description_id = d.description_id.clone()
            }),
            ("unknown-capability", |d| {
                d.capabilities = vec!["unknown".into()]
            }),
            ("duplicate-mid", |d| d.sources[1].mid = "0".into()),
            ("duplicate-source", |d| {
                d.sources[1].source = "microphone".into()
            }),
            ("invalid-mid", |d| d.sources[1].mid = "bad mid".into()),
            ("unknown-source", |d| d.sources[1].source = "unknown".into()),
            ("audio-no-capability", |d| d.capabilities.clear()),
            ("candidate-in-offer", |d| {
                d.candidate = Some(r#"{"candidate":""}"#.into())
            }),
        ];
        for (name, mutate) in mutations {
            let mut d = description();
            mutate(&mut d);
            assert!(!d.valid(), "{name}");
        }
        let legacy = |kind: &str| Signal {
            call_id: "call".into(),
            kind: kind.into(),
            sdp: "v=0".into(),
            ..Signal::default()
        };
        assert!(legacy("offer").valid());
        assert!(legacy("answer").valid());
        assert!(ice(r#"{"candidate":"candidate:1","sdpMid":"0","sdpMLineIndex":0,"usernameFragment":"abc"}"#).valid());
        assert!(ice(r#"{"candidate":"","sdpMid":null,"sdpMLineIndex":null}"#).valid());
        // More refusals of the same function.
        let more: [Mutation; 12] = [
            ("no call id", |d| d.call_id.clear()),
            ("long call id", |d| d.call_id = "x".repeat(129)),
            ("no sdp", |d| d.sdp.clear()),
            ("nil uuid", |d| {
                d.description_id = "00000000-0000-0000-0000-000000000000".into()
            }),
            ("bare hex uuid", |d| d.description_id = ID1.replace('-', "")),
            ("braced uuid", |d| d.description_id = format!("{{{ID1}}}")),
            ("urn uuid", |d| d.description_id = format!("urn:uuid:{ID1}")),
            ("two capabilities", |d| {
                d.capabilities = vec!["screen-audio-v1".into(); 2]
            }),
            ("five sources", |d| {
                d.sources = ["a", "b", "c", "d", "e"]
                    .iter()
                    .map(|m| Source {
                        mid: (*m).into(),
                        source: "camera".into(),
                    })
                    .collect()
            }),
            ("empty mid", |d| d.sources[0].mid.clear()),
            ("long mid", |d| d.sources[0].mid = "m".repeat(33)),
            ("mid with a newline", |d| d.sources[0].mid = "0\n".into()),
        ];
        for (name, mutate) in more {
            let mut d = description();
            mutate(&mut d);
            assert!(!d.valid(), "{name}");
        }
        let mut upper = description();
        upper.description_id = ID1.replace('0', "A").to_uppercase();
        assert!(upper.valid());
        let mut longest = description();
        longest.call_id = "x".repeat(128);
        longest.sdp = "x".repeat(30000);
        longest.description_revision = 9_007_199_254_740_991;
        longest.sources[0].mid = "a_B-".repeat(8);
        assert!(longest.valid());
        let mut answer = description();
        answer.kind = "answer".into();
        answer.reply_to_description_id = ID1.into();
        assert!(answer.valid());
        // A legacy description carries none of the v1 fields.
        for mutate in [
            (|d| d.description_id = ID1.into()) as fn(&mut Signal),
            |d| d.description_revision = 1,
            |d| d.reply_to_description_id = ID1.into(),
            |d| d.capabilities = vec!["screen-audio-v1".into()],
            |d| d.sources = vec![Source::default()],
        ] {
            let mut d = legacy("offer");
            mutate(&mut d);
            assert!(!d.valid());
        }
    }

    #[test]
    fn ice_candidates_are_bounded() {
        // TestP2PSignalICEBounds.
        for (name, candidate) in [
            ("null", "null"),
            ("array", r#"["candidate"]"#),
            ("unknown", r#"{"candidate":"","actor":"other"}"#),
            ("negative", r#"{"candidate":"","sdpMLineIndex":-1}"#),
            ("fraction", r#"{"candidate":"","sdpMLineIndex":0.5}"#),
            ("wrong-mid", r#"{"candidate":"","sdpMid":1}"#),
            ("string", r#""candidate""#),
            ("number", "5"),
            ("no candidate member", r#"{"sdpMid":"0"}"#),
            ("empty object", "{}"),
            ("another case", r#"{"Candidate":""}"#),
            ("candidate number", r#"{"candidate":5}"#),
            (
                "index too large",
                r#"{"candidate":"","sdpMLineIndex":65536}"#,
            ),
            ("index string", r#"{"candidate":"","sdpMLineIndex":"1"}"#),
            (
                "fragment bool",
                r#"{"candidate":"","usernameFragment":false}"#,
            ),
        ] {
            assert!(!ice(candidate).valid(), "{name}");
        }
        let text = |n: usize| format!(r#"{{"candidate":"{}"}}"#, "x".repeat(n));
        assert!(ice(&text(4096)).valid());
        assert!(!ice(&text(4097)).valid(), "oversize");
        let mid = |n: usize| format!(r#"{{"candidate":"","sdpMid":"{}"}}"#, "m".repeat(n));
        assert!(ice(&mid(256)).valid());
        assert!(!ice(&mid(257)).valid());
        // The 8192-byte bound is on the marshalled candidate: `<` takes six
        // bytes there.
        assert!(ice(&format!(r#"{{"candidate":"{}"}}"#, "<".repeat(1300))).valid());
        assert!(!ice(&format!(r#"{{"candidate":"{}"}}"#, "<".repeat(1400))).valid());
        assert!(ice(r#"{"candidate":null,"sdpMLineIndex":65535,"usernameFragment":null}"#).valid());
        // An ICE signal carries nothing of a description.
        let mut with_sdp = ice(r#"{"candidate":""}"#);
        with_sdp.sdp = "v=0".into();
        assert!(!with_sdp.valid());
        let mut with_protocol = ice(r#"{"candidate":""}"#);
        with_protocol.media_protocol = 1;
        assert!(!with_protocol.valid());
        let mut with_capability = ice(r#"{"candidate":""}"#);
        with_capability.capabilities = vec!["x".into()];
        assert!(!with_capability.valid());
    }

    #[test]
    fn signals_marshal_in_struct_order_with_html_escapes() {
        let mut d = description();
        d.sdp = "v=0\r\n<a> & \u{2028}".into();
        assert_eq!(
            d.to_json(),
            "{\"call_id\":\"call\",\"type\":\"offer\",\"sdp\":\"v=0\\r\\n\\u003ca\\u003e \\u0026 \\u2028\",\
             \"media_protocol\":1,\"description_id\":\"00000000-0000-4000-8000-000000000001\",\"description_revision\":1,\
             \"capabilities\":[\"screen-audio-v1\"],\"sources\":[{\"mid\":\"0\",\"source\":\"microphone\"},{\"mid\":\"1\",\"source\":\"screen-audio\"}]}"
        );
        let mut answer = description();
        answer.kind = "answer".into();
        answer.reply_to_description_id = ID1.into();
        answer.capabilities.clear();
        answer.sources.clear();
        assert_eq!(
            answer.to_json(),
            r#"{"call_id":"call","type":"answer","sdp":"v=0","media_protocol":1,"description_id":"00000000-0000-4000-8000-000000000001","description_revision":1,"reply_to_description_id":"00000000-0000-4000-8000-000000000001"}"#
        );
    }
}
