//! What the two pages may say to each other to set up the overlay's video.
//! Port of electron/overlay-media-contract.ts: only video, only one way, and
//! only addresses of this computer and its own network.
use std::collections::HashSet;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value, json};

use super::contract::is_uuid;

const MAX_SDP: usize = 28_000;
const MAX_CANDIDATE: usize = 2048;
const MAX_VIDEOS: usize = 4;
const MAX_REVISION: i64 = (1 << 53) - 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Camera,
    Screen,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Send,
    Receive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    Closed,
    Scope,
    Source,
    Error,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Source {
    pub mid: String,
    pub tile: String,
    pub kind: Kind,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    pub offer: String,
    pub description: String,
    /// Empty when there are no more.
    pub text: String,
    pub mid: Option<String>,
    pub index: Option<usize>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Message {
    Offer {
        description: String,
        /// The videos' names in the order of the text.
        mids: Vec<String>,
        sources: Vec<Source>,
    },
    Answer {
        description: String,
        reply_to: String,
        mids: Vec<String>,
    },
    Candidate(Candidate),
    End(Reason),
}

/// A checked message with the text to pass on.
#[derive(Debug, Clone, PartialEq)]
pub struct Envelope {
    pub scope: Scope,
    pub message: Message,
    pub raw: Value,
}

/// Which lease a message belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scope {
    pub session: String,
    pub revision: i64,
}

impl Kind {
    pub fn parse(raw: &Value) -> Option<Self> {
        match raw.as_str()? {
            "camera" => Some(Self::Camera),
            "screen" => Some(Self::Screen),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Camera => "camera",
            Self::Screen => "screen",
        }
    }
}

impl Reason {
    const ALL: [Self; 4] = [Self::Closed, Self::Scope, Self::Source, Self::Error];

    fn name(self) -> &'static str {
        match self {
            Self::Closed => "closed",
            Self::Scope => "scope",
            Self::Source => "source",
            Self::Error => "error",
        }
    }
}

impl Scope {
    pub fn parse(raw: &Map<String, Value>) -> Option<Self> {
        let revision = raw.get("revision")?.as_i64()?;
        (1..=MAX_REVISION).contains(&revision).then_some(())?;
        Some(Self {
            session: id(raw.get("session")?)?,
            revision,
        })
    }

    pub fn end(&self, reason: Reason) -> Value {
        json!({
            "protocol": 1, "session": self.session, "revision": self.revision,
            "kind": "end", "reason": reason.name(),
        })
    }
}

fn id(raw: &Value) -> Option<String> {
    let text = raw.as_str()?;
    let used = text.bytes().any(|byte| byte != b'0' && byte != b'-');
    (is_uuid(text) && used).then(|| text.to_owned())
}

pub fn token(raw: &Value, limit: usize) -> Option<String> {
    raw.as_str()
        .filter(|text| is_token(text, limit))
        .map(str::to_owned)
}

fn is_token(text: &str, limit: usize) -> bool {
    let plain = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-';
    (1..=limit).contains(&text.len()) && text.bytes().all(plain)
}

pub fn only(raw: &Map<String, Value>, keys: &[&str]) -> bool {
    raw.keys().all(|key| keys.contains(&key.as_str()))
}

/// At most `digits` digits and not above `most`.
fn number(text: &str, digits: usize, most: u64) -> Option<u64> {
    let plain = (1..=digits).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_digit());
    plain
        .then(|| text.parse().ok())
        .flatten()
        .filter(|number| *number <= most)
}

/// This computer or its own network; `.local` is the name the browser puts
/// in place of an address.
fn is_local_address(text: &str) -> bool {
    if let Some(name) = text.to_ascii_lowercase().strip_suffix(".local") {
        let plain = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'-';
        return (1..=63).contains(&name.len()) && name.bytes().all(plain);
    }
    if let Ok(address) = text.parse::<Ipv4Addr>() {
        return address.is_private() || address.is_loopback() || address.is_link_local();
    }
    // Not the form that ends with an IPv4 address.
    !text.contains('.')
        && text.parse::<Ipv6Addr>().is_ok_and(|address| {
            address.is_loopback() || address.is_unique_local() || address.is_unicast_link_local()
        })
}

fn is_ice(text: &str, limit: usize) -> bool {
    let plain = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'+' || byte == b'/';
    (1..=limit).contains(&text.len()) && text.bytes().all(plain)
}

/// Only addresses of the machine itself, none learnt from a STUN or TURN
/// server. An empty text means that there are no more.
fn is_local_candidate(text: &str) -> bool {
    text.is_empty() || check_candidate(text).is_some()
}

fn check_candidate(text: &str) -> Option<()> {
    let fail = |ok: bool| ok.then_some(());
    fail(text.len() <= MAX_CANDIDATE && text.bytes().all(|b| (0x20..=0x7e).contains(&b)))?;
    let parts: Vec<_> = text.split_ascii_whitespace().collect();
    let (fixed, extra) = parts.split_at_checked(8)?;
    let &[
        foundation,
        component,
        transport,
        priority,
        address,
        port,
        typ,
        host,
    ] = fixed
    else {
        return None;
    };
    fail(is_ice(foundation.strip_prefix("candidate:")?, 64))?;
    let tcp = transport.eq_ignore_ascii_case("tcp");
    fail(tcp || transport.eq_ignore_ascii_case("udp"))?;
    number(priority, 10, u32::MAX.into())?;
    fail(number(port, 5, 65535)? > 0)?;
    fail(component == "1" && is_local_address(address) && typ == "typ" && host == "host")?;
    let (pairs, rest) = extra.as_chunks::<2>();
    fail(rest.is_empty())?;
    let mut seen = HashSet::new();
    for [key, value] in pairs {
        fail(seen.insert(*key))?;
        match *key {
            "tcptype" => fail(tcp && ["active", "passive", "so"].contains(value))?,
            "ufrag" => fail(is_ice(value, 256))?,
            "generation" | "network-id" | "network-cost" => {
                number(value, 10, u64::MAX)?;
            }
            _ => return None,
        }
    }
    fail(!tcp || seen.contains("tcptype"))
}

static SERVER: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?i)(stun|turns?):"));
static FINGERPRINT: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"(?i)^a=fingerprint:sha-256 ([0-9a-f]{2}:){31}[0-9a-f]{2}$"));
static REFUSED: LazyLock<Regex> = LazyLock::new(|| {
    pattern(r"(?i)^a=(ice-server|remote-candidates|sctp-port|sctpmap|msid-semantic:.*data)")
});

#[allow(clippy::expect_used)]
fn pattern(text: &str) -> Regex {
    Regex::new(text).expect("a fixed pattern")
}

#[derive(Default)]
struct Section {
    mid: Option<String>,
    direction: Option<Direction>,
}

fn is_own_address(text: &str) -> bool {
    text == "0.0.0.0" || text == "::" || is_local_address(text)
}

/// The names of the videos, when that is all the text describes.
fn video_mids(raw: &Value, direction: Direction) -> Option<Vec<String>> {
    let fail = |ok: bool| ok.then_some(());
    let sdp = raw.as_str()?;
    let printable = |b: u8| (0x20..=0x7e).contains(&b) || b == b'\r' || b == b'\n';
    fail((1..=MAX_SDP).contains(&sdp.len()) && sdp.bytes().all(printable))?;
    fail(!SERVER.is_match(sdp))?;
    let mut sections: Vec<Section> = Vec::new();
    let mut fingerprint = false;
    for line in sdp.split('\n').map(str::trim) {
        let parts: Vec<_> = line.split_ascii_whitespace().collect();
        if let Some(media) = line.strip_prefix("m=") {
            let media: Vec<_> = media.split_ascii_whitespace().collect();
            let &[what, port, profile, ..] = &media[..] else {
                return None;
            };
            // Port 0 is a video that was turned down.
            let active = number(port, 5, 65535)? != 0;
            fail(active && what == "video" && profile == "UDP/TLS/RTP/SAVPF")?;
            sections.push(Section::default());
            fail(sections.len() <= MAX_VIDEOS)?;
        } else if let Some(mid) = line.strip_prefix("a=mid:") {
            let section = sections.last_mut()?;
            fail(section.mid.is_none() && is_token(mid, 32))?;
            section.mid = Some(mid.into());
        } else if ["a=sendonly", "a=recvonly", "a=sendrecv", "a=inactive"].contains(&line) {
            let section = sections.last_mut()?;
            let wanted = match direction {
                Direction::Send => "a=sendonly",
                Direction::Receive => "a=recvonly",
            };
            fail(section.direction.is_none() && line == wanted)?;
            section.direction = Some(direction);
        } else if line.starts_with("a=candidate:") {
            fail(is_local_candidate(&line[2..]))?;
        } else if line.starts_with("c=") {
            let &[net, family, address] = &parts[..] else {
                return None;
            };
            fail(net == "c=IN" && ["IP4", "IP6"].contains(&family) && is_own_address(address))?;
        } else if line.starts_with("o=") {
            fail(parts.len() == 6 && is_own_address(parts[5]))?;
        } else if line.starts_with("a=fingerprint:") {
            fail(FINGERPRINT.is_match(line))?;
            fingerprint = true;
        } else {
            fail(!REFUSED.is_match(line))?;
        }
    }
    fail(fingerprint && !sections.is_empty())?;
    let complete = |section: Section| section.direction.and(section.mid);
    let mids = sections
        .into_iter()
        .map(complete)
        .collect::<Option<Vec<_>>>()?;
    fail(mids.iter().collect::<HashSet<_>>().len() == mids.len())?;
    Some(mids)
}

fn sources(raw: &Value, mids: &[String]) -> Option<Vec<Source>> {
    let list = raw.as_array().filter(|list| list.len() == mids.len())?;
    let mut sources: Vec<Source> = Vec::new();
    for source in list {
        let source = source.as_object()?;
        let next = Source {
            mid: token(source.get("mid")?, 32)?,
            tile: token(source.get("tileId")?, 64)?,
            kind: Kind::parse(source.get("kind")?)?,
        };
        let taken = |old: &Source| old.mid == next.mid || old.tile == next.tile;
        let known = only(source, &["mid", "tileId", "kind"]) && mids.contains(&next.mid);
        if !known || sources.iter().any(taken) {
            return None;
        }
        sources.push(next);
    }
    fair(sources.iter().map(|source| source.kind)).then_some(sources)
}

/// At most two cameras and two screens.
pub fn fair(kinds: impl Iterator<Item = Kind> + Clone) -> bool {
    [Kind::Camera, Kind::Screen]
        .into_iter()
        .all(|kind| kinds.clone().filter(|k| *k == kind).count() <= 2)
}

/// `null` is an answer here, a missing field is not.
fn nullable<T>(raw: &Value, read: impl FnOnce(&Value) -> Option<T>) -> Option<Option<T>> {
    if raw.is_null() {
        Some(None)
    } else {
        read(raw).map(Some)
    }
}

fn candidate(raw: &Map<String, Value>) -> Option<Candidate> {
    let inner = raw.get("candidate")?.as_object()?;
    let known = ["candidate", "sdpMid", "sdpMLineIndex", "usernameFragment"];
    let text = inner.get("candidate")?.as_str()?;
    let fragment = inner.get("usernameFragment").unwrap_or(&Value::Null);
    let fragment = nullable(fragment, |f| f.as_str().map(|f| is_ice(f, 256)))?;
    if !only(inner, &known) || !is_local_candidate(text) || fragment == Some(false) {
        return None;
    }
    let index = |raw: &Value| usize::try_from(raw.as_u64()?).ok().filter(|i| *i < 4);
    Some(Candidate {
        offer: id(raw.get("offerId")?)?,
        description: id(raw.get("descriptionId")?)?,
        text: text.into(),
        mid: nullable(inner.get("sdpMid")?, |mid| token(mid, 32))?,
        index: nullable(inner.get("sdpMLineIndex")?, index)?,
    })
}

impl Envelope {
    pub fn parse(value: &Value) -> Option<Self> {
        let raw = value.as_object()?;
        if raw.get("protocol")?.as_i64() != Some(1) {
            return None;
        }
        let scope = Scope::parse(raw)?;
        let has = |keys: &[&str]| {
            let common = ["protocol", "session", "revision", "kind"];
            raw.len() == common.len() + keys.len() && only(raw, &[&common, keys].concat())
        };
        let message = match raw.get("kind")?.as_str()? {
            "end" if has(&["reason"]) => {
                let reason = raw.get("reason")?.as_str()?;
                let known = Reason::ALL.into_iter().find(|r| r.name() == reason);
                Message::End(known?)
            }
            "candidate" if has(&["offerId", "descriptionId", "candidate"]) => {
                Message::Candidate(candidate(raw)?)
            }
            "answer" if has(&["descriptionId", "replyTo", "sdp"]) => {
                let description = id(raw.get("descriptionId")?)?;
                let reply_to = id(raw.get("replyTo")?)?;
                if description == reply_to {
                    return None;
                }
                Message::Answer {
                    description,
                    reply_to,
                    mids: video_mids(raw.get("sdp")?, Direction::Receive)?,
                }
            }
            "offer" if has(&["descriptionId", "sdp", "sources"]) => {
                let mids = video_mids(raw.get("sdp")?, Direction::Send)?;
                Message::Offer {
                    description: id(raw.get("descriptionId")?)?,
                    sources: sources(raw.get("sources")?, &mids)?,
                    mids,
                }
            }
            _ => return None,
        };
        Some(Self {
            scope,
            message,
            raw: value.clone(),
        })
    }
}

#[cfg(test)]
pub mod tests {
    use super::super::contract::tests::merge;
    use super::*;

    pub const SESSION: &str = "11111111-1111-4111-8111-111111111111";
    pub const OFFER: &str = "22222222-2222-4222-8222-222222222222";
    pub const ANSWER: &str = "33333333-3333-4333-8333-333333333333";
    pub const HOST: &str = "candidate:1 1 udp 100 127.0.0.1 1234 typ host";

    pub fn sdp(direction: &str, mids: &[&str]) -> String {
        let mut lines: Vec<String> = ["v=0", "o=- 1 1 IN IP4 127.0.0.1", "s=-", "t=0 0"]
            .map(String::from)
            .into();
        for mid in mids {
            lines.extend([
                "m=video 9 UDP/TLS/RTP/SAVPF 96".into(),
                "c=IN IP4 0.0.0.0".into(),
                format!("a=mid:{mid}"),
                format!("a={direction}"),
                format!("a=fingerprint:sha-256 {}", ["AA"; 32].join(":")),
            ]);
        }
        lines.join("\r\n")
    }

    pub fn offer() -> Value {
        json!({
            "protocol": 1, "session": SESSION, "revision": 1, "kind": "offer",
            "descriptionId": OFFER, "sdp": sdp("sendonly", &["0"]),
            "sources": [{ "mid": "0", "tileId": "camera-a", "kind": "camera" }],
        })
    }

    pub fn answer() -> Value {
        json!({
            "protocol": 1, "session": SESSION, "revision": 1, "kind": "answer",
            "descriptionId": ANSWER, "replyTo": OFFER, "sdp": sdp("recvonly", &["0"]),
        })
    }

    pub fn candidate_of(description: &str) -> Value {
        json!({
            "protocol": 1, "session": SESSION, "revision": 1, "kind": "candidate",
            "offerId": OFFER, "descriptionId": description,
            "candidate": { "candidate": HOST, "sdpMid": "0", "sdpMLineIndex": 0 },
        })
    }

    fn ok(value: &Value) -> bool {
        Envelope::parse(value).is_some()
    }

    #[test]
    fn a_message_says_nothing_more_than_it_may() {
        for good in [offer(), answer(), candidate_of(OFFER)] {
            assert_eq!(Envelope::parse(&good).expect("valid").raw, good);
        }
        let source = |mid: &str, kind: &str| json!({ "sources": [{ "mid": mid, "tileId": "tile", "kind": kind }] });
        for patch in [
            json!({ "protocol": 2 }),
            json!({ "revision": 0 }),
            json!({ "revision": 9_007_199_254_740_992_i64 }),
            json!({ "session": "bad" }),
            json!({ "session": "00000000-0000-0000-0000-000000000000" }),
            json!({ "token": "secret" }),
            source("1", "camera"),
            source("0", "audio"),
        ] {
            assert!(!ok(&merge(&offer(), &patch)), "{patch}");
        }
        assert!(!ok(&merge(&answer(), &json!({ "replyTo": ANSWER }))));
        let end = |reason: &str| json!({ "protocol": 1, "session": SESSION, "revision": 1, "kind": "end", "reason": reason });
        assert!(ok(&end("scope")) && !ok(&end("raw-error-message")));
    }

    #[test]
    fn two_cameras_and_two_screens_are_the_most() {
        let videos = |kinds: [&str; 4], tiles: [&str; 4]| {
            let sources: Vec<_> = (0..4)
                .map(|n| json!({ "mid": n.to_string(), "tileId": tiles[n], "kind": kinds[n] }))
                .collect();
            let sdp = sdp("sendonly", &["0", "1", "2", "3"]);
            merge(&offer(), &json!({ "sdp": sdp, "sources": sources }))
        };
        let tiles = ["a", "b", "c", "d"];
        let fair = ["camera", "camera", "screen", "screen"];
        assert!(ok(&videos(fair, tiles)));
        assert!(!ok(&videos(["camera"; 4], tiles)));
        assert!(!ok(&videos(fair, ["same"; 4])));
    }

    #[test]
    fn a_description_holds_only_video_in_one_direction_and_no_far_address() {
        let base = sdp("sendonly", &["0"]);
        let more = |line: &str| format!("{base}\r\n{line}");
        assert!(video_mids(&json!(base), Direction::Send).is_some());
        assert!(video_mids(&json!(sdp("recvonly", &["0"])), Direction::Receive).is_some());
        for bad in [
            base.replace("m=video", "m=audio"),
            base.replace("m=video 9", "m=video 0"),
            base.replace("a=sendonly", "a=recvonly"),
            base.replace("0.0.0.0", "8.8.8.8"),
            base.replace("127.0.0.1", "8.8.8.8"),
            base.replace("a=mid:0", "a=mid:0\r\na=mid:1"),
            base.replace("sha-256", "sha-1"),
            more("m=application 9 UDP/DTLS/SCTP webrtc-datachannel"),
            more("a=recvonly"),
            more("a=candidate:1 1 udp 1 8.8.8.8 1234 typ host"),
            more("a=candidate:1 1 udp 1 10.0.0.1 1234 typ relay"),
            more("a=ice-server:turn:example.org"),
            more("a=sctp-port:5000"),
            sdp("sendonly", &["0", "0"]),
            sdp("sendonly", &[]),
            "x".repeat(MAX_SDP + 1),
        ] {
            assert!(video_mids(&json!(bad), Direction::Send).is_none(), "{bad}");
        }
    }

    #[test]
    fn only_addresses_of_this_computer_and_its_network_count() {
        for good in [
            "10.0.0.1",
            "127.0.0.1",
            "192.168.1.2",
            "172.16.0.1",
            "172.31.255.255",
            "169.254.1.1",
            "::1",
            "0:0:0:0:0:0:0:1",
            "fc00::1",
            "fdff::2",
            "fe80::1",
            "febf::2",
            "fixture.local",
        ] {
            assert!(is_local_address(good), "{good}");
        }
        for bad in [
            "8.8.8.8",
            "172.32.0.1",
            "192.0.2.1",
            "010.1.2.3",
            "256.0.0.1",
            "0.0.0.0",
            "example.com",
            "a.b.local",
            "localhost",
            "https://127.0.0.1",
            "2001:4860::1",
            "::fc00:1",
            "::ffff:10.0.0.1",
            "fc00:::1",
            "fc00::1%eth0",
            "1::2::3",
        ] {
            assert!(!is_local_address(bad), "{bad}");
        }
    }

    #[test]
    fn a_candidate_is_one_of_the_machine_itself() {
        let valid = "candidate:123 1 udp 1234 10.0.0.1 12345 typ host generation 0 \
                     ufrag fixture network-id 1 network-cost 10";
        assert!(is_local_candidate(valid) && is_local_candidate(""));
        assert!(is_local_candidate(
            "candidate:1 1 tcp 1234 fixture.local 9 typ host tcptype passive"
        ));
        for bad in [
            valid.replace("typ host", "typ srflx"),
            valid.replace("typ host", "typ relay"),
            valid.replace("10.0.0.1", "8.8.8.8"),
            valid.replace(" 1 udp", " 2 udp"),
            valid.replace(" udp ", " tcp "),
            valid.replace(" udp ", " evil "),
            valid.replace("12345 typ", "65536 typ"),
            format!("{valid} raddr 8.8.8.8"),
            format!("{valid} generation 0"),
            format!("{valid} generation"),
        ] {
            assert!(!is_local_candidate(&bad), "{bad}");
        }
        for (key, value) in [
            ("sdpMLineIndex", json!(4)),
            ("sdpMid", json!("a b")),
            ("url", json!("x")),
        ] {
            let mut raw = candidate_of(OFFER);
            raw["candidate"][key] = value;
            assert!(!ok(&raw), "{key}");
        }
    }
}
