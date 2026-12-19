//! models/preferences.go and the JSON handling of the preferences repository
//! (repository/postgres_preferences.go), byte for byte:
//!
//! - `Validate` decodes the patch into `map[string]any` (numbers as float64,
//!   the last of duplicate keys wins) and checks every namespace;
//! - `FilterDeviceLocalPreferences` re-marshals only the top level and
//!   `voice_settings` (sorted keys); deeper values stay as stored, compacted
//!   and HTML-escaped as json.Marshal writes a json.RawMessage;
//! - the upsert decodes with UseNumber, merges object leaves and marshals the
//!   whole document, so every level is sorted and number literals are kept.
//!
//! Vectors from Go itself: tools/preferences-vectors.go.

use crate::gojson::{self, Value};
use crate::goresp::json_string;
use std::collections::BTreeMap;

pub const MAX_PATCH_BYTES: usize = 64 * 1024;
pub const MAX_STORED_BYTES: usize = 256 * 1024;

/// A value decoded into Go's `any`: maps keep the last of duplicate keys.
#[derive(Debug, Clone, PartialEq)]
pub enum Any {
    Null,
    Bool(bool),
    Num(String),
    Str(String),
    Arr(Vec<Any>),
    Obj(BTreeMap<String, Any>),
}

impl From<Value> for Any {
    fn from(v: Value) -> Any {
        match v {
            Value::Null => Any::Null,
            Value::Bool(b) => Any::Bool(b),
            Value::Num(n) => Any::Num(n),
            Value::Str(s) => Any::Str(s),
            Value::Array(items) => Any::Arr(items.into_iter().map(Any::from).collect()),
            Value::Object(members) => Any::Obj(
                members
                    .into_iter()
                    .map(|(k, v)| (k, Any::from(v)))
                    .collect(),
            ),
        }
    }
}

/// json.Marshal of a decoded `any`.
pub fn marshal(a: &Any) -> String {
    let mut out = String::new();
    write_any(a, &mut out);
    out
}

fn write_any(a: &Any, out: &mut String) {
    match a {
        Any::Null => out.push_str("null"),
        Any::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Any::Num(n) => out.push_str(n),
        Any::Str(s) => out.push_str(&json_string(s)),
        Any::Arr(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_any(item, out);
            }
            out.push(']');
        }
        Any::Obj(map) => {
            out.push('{');
            for (i, (k, v)) in map.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&json_string(k));
                out.push(':');
                write_any(v, out);
            }
            out.push('}');
        }
    }
}

/// A map of already encoded values, written with sorted keys.
fn object_text(map: &BTreeMap<String, String>) -> String {
    let mut out = String::from("{");
    for (i, (k, v)) in map.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(&json_string(k));
        out.push(':');
        out.push_str(v);
    }
    out.push('}');
    out
}

/// json.Unmarshal into map[string]json.RawMessage, the values as json.Marshal
/// writes them again. None for anything but a whole object document.
fn raw_members(data: &[u8]) -> Option<BTreeMap<String, String>> {
    let spans = gojson::object_spans(data)?;
    Some(
        spans
            .into_iter()
            .map(|(k, r)| (k, gojson::compact_html(&data[r])))
            .collect(),
    )
}

/// models.FilterDeviceLocalPreferences; None is its "invalid stored
/// preferences" error.
pub fn filter(data: &[u8]) -> Option<String> {
    let mut top = raw_members(data)?;
    if let Some(raw) = top.get("voice_settings").cloned()
        && let Some(mut voice) = raw_members(raw.as_bytes())
    {
        for key in [
            "inputDevice",
            "outputDevice",
            "cameraDevice",
            "muteHotkeyGlobal",
        ] {
            voice.remove(key);
        }
        if let Some(engine) = voice.get("noiseReductionEngine")
            && let Some(Value::Str(s)) = gojson::parse_document(engine.as_bytes())
            && (s == "krisp" || s == "dpdfnet")
        {
            voice.insert("noiseReductionEngine".into(), "\"rnnoise\"".into());
        }
        top.insert("voice_settings".into(), object_text(&voice));
    }
    Some(object_text(&top))
}

/// decodePreferenceObject: the first value of `raw` (json.Decoder with
/// UseNumber), which must be an object.
pub fn decode_object(raw: &[u8]) -> Option<BTreeMap<String, Any>> {
    let gojson::Scan::Complete(end) = gojson::scan_first(raw) else {
        return None;
    };
    match gojson::parse_document(&raw[..end]).map(Any::from)? {
        Any::Obj(map) => Some(map),
        _ => None,
    }
}

/// mergePreferenceObject: null deletes, objects merge, anything else replaces.
pub fn merge(dst: &mut BTreeMap<String, Any>, patch: BTreeMap<String, Any>) {
    for (key, value) in patch {
        match value {
            Any::Null => {
                dst.remove(&key);
            }
            Any::Obj(object) => {
                let mut current = match dst.remove(&key) {
                    Some(Any::Obj(m)) => m,
                    _ => BTreeMap::new(),
                };
                merge(&mut current, object);
                dst.insert(key, Any::Obj(current));
            }
            other => {
                dst.insert(key, other);
            }
        }
    }
}

/// updatesProfileAudience: the patch has privacy.profileAudience.
pub fn updates_profile_audience(patch: &str) -> bool {
    let Some(root) = raw_members(patch.as_bytes()) else {
        return false;
    };
    let Some(privacy) = root.get("privacy") else {
        return false;
    };
    raw_members(privacy.as_bytes()).is_some_and(|m| m.contains_key("profileAudience"))
}

/// profileAudienceFromPreferences: the audience, or None for its errors (an
/// invalid document, a type error in privacy.profileAudience, an unknown
/// value).
pub fn profile_audience(data: &[u8]) -> Option<&'static str> {
    let mut audience = String::new();
    if !data.is_empty() {
        let Some(Value::Object(members)) = gojson::parse_document(data) else {
            return None;
        };
        // json.Unmarshal into struct{Privacy struct{ProfileAudience string}}:
        // keys match case-insensitively, a repeated object merges, null
        // leaves the value, a type error fails the whole read.
        let mut ok = true;
        for (key, value) in members {
            if gojson::fold(&key) != "privacy" {
                continue;
            }
            match value {
                Value::Null => {}
                Value::Object(inner) => {
                    for (k, v) in inner {
                        if gojson::fold(&k) != "profileaudience" {
                            continue;
                        }
                        match v {
                            Value::Null => {}
                            Value::Str(s) => audience = s,
                            _ => ok = false,
                        }
                    }
                }
                _ => ok = false,
            }
        }
        if !ok {
            return None;
        }
    }
    match audience.as_str() {
        "" | "all_servers" => Some("all_servers"),
        "small_servers" => Some("small_servers"),
        "friends_only" => Some("friends_only"),
        _ => None,
    }
}

/// gameActivityMembershipAudience after readSettings: the new-server
/// audience ("all", "small" or "none"), or None for any of its errors (a
/// type error anywhere in its fields, an unknown audience, too many or
/// invalid server override keys). `data` is the filtered document.
pub fn game_activity_audience(data: &[u8]) -> Option<&'static str> {
    #[derive(Default)]
    struct Privacy {
        audience: Option<String>,
        overrides: Option<BTreeMap<String, bool>>,
    }
    if data.is_empty() {
        return Some("none");
    }
    let Some(Value::Object(members)) = gojson::parse_document(data) else {
        return None;
    };
    // json.Unmarshal into struct{Privacy *struct{...}}: keys match
    // case-insensitively, null resets a pointer or map, a repeated object
    // merges into what the earlier one left, a type error fails the read.
    let mut ok = true;
    let mut privacy: Option<Privacy> = None;
    for (key, value) in members {
        if gojson::fold(&key) != "privacy" {
            continue;
        }
        match value {
            Value::Null => privacy = None,
            Value::Object(inner) => {
                let p = privacy.get_or_insert_with(Privacy::default);
                for (k, v) in inner {
                    match (gojson::fold(&k).as_str(), v) {
                        ("sharegameactivity", Value::Null | Value::Bool(_)) => {}
                        ("gameactivitynewserveraudience", Value::Null) => p.audience = None,
                        ("gameactivitynewserveraudience", Value::Str(s)) => p.audience = Some(s),
                        ("gameactivityserveroverrides", Value::Null) => p.overrides = None,
                        ("gameactivityserveroverrides", Value::Object(entries)) => {
                            let map = p.overrides.get_or_insert_with(BTreeMap::new);
                            for (id, flag) in entries {
                                match flag {
                                    Value::Bool(b) => {
                                        map.insert(id, b);
                                    }
                                    Value::Null => {
                                        map.insert(id, false);
                                    }
                                    _ => ok = false,
                                }
                            }
                        }
                        (
                            "sharegameactivity"
                            | "gameactivitynewserveraudience"
                            | "gameactivityserveroverrides",
                            _,
                        ) => ok = false,
                        _ => {}
                    }
                }
            }
            _ => ok = false,
        }
    }
    if !ok {
        return None;
    }
    let Some(p) = privacy else {
        return Some("none");
    };
    let audience = match p.audience.as_deref() {
        None | Some("none") => "none",
        Some("all") => "all",
        Some("small") => "small",
        Some(_) => return None,
    };
    let overrides = p.overrides.unwrap_or_default();
    if overrides.len() > 1024 {
        return None;
    }
    if overrides.keys().any(|id| {
        id.is_empty()
            || id.len() > 256
            || ["__proto__", "constructor", "prototype"].contains(&id.as_str())
    }) {
        return None;
    }
    Some(audience)
}

// ---- UpdatePreferencesRequest.Validate ----

enum V {
    Bool,
    Str(usize),
    Num(f64, f64),
    Enum(&'static [&'static str]),
    Nums(&'static [f64]),
    Obj(&'static [(&'static str, V)]),
    Map(usize, &'static V),
    Gifs,
}

const MEDIA: V = V::Obj(&[
    ("friendDMs", V::Enum(&["show", "blur", "block"])),
    ("otherDMs", V::Enum(&["show", "blur", "block"])),
    ("channels", V::Enum(&["show", "blur", "block"])),
]);

static NAMESPACES: &[(&str, V)] = &[
    ("theme", V::Str(128)),
    ("sidebar_sections", V::Map(256, &V::Bool)),
    ("sidebar_expanded", V::Bool),
    (
        "appearance",
        V::Obj(&[
            ("blurEnabled", V::Bool),
            ("blurStrength", V::Num(8.0, 40.0)),
            ("wallpaperEnabled", V::Bool),
            ("lightningEnabled", V::Bool),
            ("lightningBlur", V::Num(0.0, 20.0)),
            ("neonEnabled", V::Bool),
            ("neonIntensity", V::Num(0.0, 100.0)),
            ("uiScale", V::Num(50.0, 200.0)),
            ("avatarAnimation", V::Enum(&["hover", "always"])),
        ]),
    ),
    ("cosmetics_view", V::Obj(&[("plain", V::Bool)])),
    (
        "entrance_sounds",
        V::Obj(&[("enabled", V::Bool), ("volume", V::Num(0.0, 100.0))]),
    ),
    (
        "accessibility",
        V::Obj(&[
            ("chatFontSize", V::Num(12.0, 24.0)),
            ("alwaysUnderlineLinks", V::Bool),
            ("showDisplayNameStyles", V::Bool),
            ("density", V::Enum(&["compact", "default", "cozy"])),
            ("messageStyle", V::Enum(&["default", "compact"])),
            ("messageGroupGapPx", V::Num(0.0, 24.0)),
            ("saturation", V::Num(0.0, 100.0)),
            ("saturateCustomColors", V::Bool),
            ("highContrast", V::Bool),
            ("syncHighContrast", V::Bool),
            ("showSwitchIndicators", V::Bool),
            ("roleColorMode", V::Enum(&["names", "dots", "hidden"])),
            (
                "officialMessageStyle",
                V::Enum(&["default", "subtle", "prominent"]),
            ),
            ("reduceMotion", V::Bool),
            ("syncReducedMotion", V::Bool),
            ("disableAnimatedEmoji", V::Bool),
            ("autoplayGifs", V::Bool),
            (
                "stickerAnimation",
                V::Enum(&["always", "interaction", "never"]),
            ),
            ("notificationSoundVolume", V::Num(0.0, 100.0)),
            ("ttsEnabled", V::Bool),
            ("ttsRate", V::Num(0.5, 2.0)),
            (
                "notificationDuration",
                V::Nums(&[3.0, 5.0, 10.0, 15.0, 20.0]),
            ),
            ("showImageDescriptions", V::Bool),
            ("legacyComposer", V::Bool),
        ]),
    ),
    (
        "notifications",
        V::Obj(&[
            ("desktopEnabled", V::Bool),
            ("taskbarFlash", V::Bool),
            ("channelMessageNotifications", V::Bool),
            ("unreadBadge", V::Bool),
            ("reactionMode", V::Enum(&["all", "direct", "none"])),
            ("soundPack", V::Enum(&["classic", "soft", "minimal"])),
            ("messageSound", V::Bool),
            ("currentChannelSound", V::Bool),
            ("incomingCallSound", V::Bool),
            ("muteAllSounds", V::Bool),
            ("voiceStreamStartSound", V::Bool),
            ("voiceStreamStopSound", V::Bool),
            ("voiceJoinSound", V::Bool),
            ("voiceLeaveSound", V::Bool),
            ("voiceWatchStartSound", V::Bool),
            ("voiceWatchStopSound", V::Bool),
            ("voiceMuteSound", V::Bool),
            ("voiceUnmuteSound", V::Bool),
            ("voiceDeafenSound", V::Bool),
            ("voiceUndeafenSound", V::Bool),
            ("notifyWhenFocused", V::Bool),
            ("streamNotifications", V::Bool),
            ("desktopDelaySeconds", V::Nums(&[0.0, 3.0, 5.0, 10.0])),
            ("onlineFriendNotifications", V::Bool),
            ("friendAnniversaryNotifications", V::Bool),
            ("profileUpdateNotifications", V::Bool),
            ("upcomingEventNotifications", V::Bool),
        ]),
    ),
    (
        "email_preferences",
        V::Obj(&[
            ("communication", V::Bool),
            ("social", V::Bool),
            ("announcements", V::Bool),
            ("tips", V::Bool),
            ("recommendations", V::Bool),
            ("marketingUnsubscribed", V::Bool),
        ]),
    ),
    (
        "locale",
        V::Obj(&[("timeFormat", V::Enum(&["auto", "12", "24"]))]),
    ),
    (
        "privacy",
        V::Obj(&[
            ("improvementTelemetry", V::Bool),
            (
                "profileAudience",
                V::Enum(&["all_servers", "small_servers", "friends_only"]),
            ),
            ("shareGameActivity", V::Bool),
            ("allowFriendsToJoinGame", V::Bool),
            ("allowVoiceParticipantsToJoinGame", V::Bool),
            (
                "gameActivityNewServerAudience",
                V::Enum(&["all", "small", "none"]),
            ),
            ("gameActivityServerOverrides", V::Map(1024, &V::Bool)),
            ("shareProfileUpdates", V::Bool),
            ("shareOnlineUpdates", V::Bool),
            ("shareStreamUpdates", V::Bool),
            ("clipVoiceConsent", V::Bool),
            ("experiencePersonalization", V::Bool),
            (
                "friendRequests",
                V::Obj(&[
                    ("everyone", V::Bool),
                    ("mutual", V::Bool),
                    ("server", V::Bool),
                ]),
            ),
            ("ignoredUsers", V::Map(1024, &V::Bool)),
            ("personalizedFriendMessages", V::Bool),
            ("spamFilter", V::Enum(&["all", "nonfriends", "off"])),
            ("spamRestoredMessages", V::Map(1024, &V::Str(64))),
            ("serverDMDefault", V::Bool),
            ("serverDMOverrides", V::Map(1024, &V::Bool)),
            ("sensitiveMedia", MEDIA),
            ("disturbingMedia", MEDIA),
        ]),
    ),
    (
        "voice_settings",
        V::Obj(&[
            ("inputMode", V::Enum(&["voice_activity", "push_to_talk"])),
            ("pttKey", V::Str(64)),
            ("micSensitivity", V::Num(0.0, 100.0)),
            ("userVolumes", V::Map(1024, &V::Num(0.0, 200.0))),
            ("inputDevice", V::Str(1024)),
            ("outputDevice", V::Str(1024)),
            ("cameraDevice", V::Str(1024)),
            ("masterVolume", V::Num(0.0, 100.0)),
            ("inputVolume", V::Num(0.0, 200.0)),
            ("soundsEnabled", V::Bool),
            ("localMutedUsers", V::Map(1024, &V::Bool)),
            ("noiseReduction", V::Bool),
            (
                "noiseReductionEngine",
                V::Enum(&[
                    "rnnoise",
                    "krisp",
                    "webrtc",
                    "deepfilter",
                    "gtcrn",
                    "dtln",
                    "speex",
                    "dpdfnet",
                ]),
            ),
            (
                "noiseSuppressionLevel",
                V::Enum(&["low", "medium", "high", "maximum"]),
            ),
            ("deepfilterSuppression", V::Num(0.0, 100.0)),
            ("screenShareVolumes", V::Map(1024, &V::Num(0.0, 200.0))),
            ("screenShareAudio", V::Bool),
            (
                "screenShareQuality",
                V::Enum(&["720p", "1080p", "1440p", "native"]),
            ),
            ("screenShareFps", V::Nums(&[-1.0, 30.0, 60.0, 120.0])),
            ("screenShareShowCursor", V::Bool),
            ("screenShareLowLatency", V::Bool),
            ("screenShareMode", V::Enum(&["motion", "detail"])),
            ("cameraQuality", V::Enum(&["360p", "720p", "1080p"])),
            ("cameraFps", V::Nums(&[15.0, 30.0])),
            ("micProfile", V::Enum(&["konusma", "muzik"])),
            ("muteHotkeyEnabled", V::Bool),
            ("muteHotkey", V::Str(64)),
            ("muteHotkeyGlobal", V::Bool),
        ]),
    ),
    ("gif_favorites", V::Gifs),
];

/// A JSON number as encoding/json decodes it into float64 (it is always a
/// valid literal here; out of range is an error).
fn float(n: &str) -> Option<f64> {
    n.parse::<f64>().ok().filter(|f| f.is_finite())
}

fn valid(v: &V, a: &Any) -> bool {
    match (v, a) {
        (V::Bool, Any::Bool(_)) => true,
        (V::Str(max), Any::Str(s)) => s.chars().count() <= *max,
        (V::Num(min, max), Any::Num(n)) => float(n).is_some_and(|f| f >= *min && f <= *max),
        (V::Enum(values), Any::Str(s)) => values.contains(&s.as_str()),
        (V::Nums(values), Any::Num(n)) => float(n).is_some_and(|f| values.contains(&f)),
        (V::Obj(fields), Any::Obj(map)) => map.iter().all(|(k, value)| {
            fields
                .iter()
                .find(|(name, _)| *name == k)
                .is_some_and(|(_, field)| valid(field, value))
        }),
        (V::Map(max, inner), Any::Obj(map)) => {
            map.len() <= *max
                && map.iter().all(|(k, value)| {
                    !k.is_empty()
                        && k.len() <= 256
                        && !matches!(k.as_str(), "__proto__" | "constructor" | "prototype")
                        && valid(inner, value)
                })
        }
        (V::Gifs, Any::Arr(items)) => items.len() <= 50 && items.iter().all(valid_gif),
        _ => false,
    }
}

fn valid_gif(item: &Any) -> bool {
    let Any::Obj(map) = item else {
        return false;
    };
    let field = |key: &str, a: Option<&Any>| -> bool {
        match (key, a) {
            ("id", Some(Any::Str(s))) => !s.is_empty() && s.chars().count() <= 128,
            ("title", Some(a)) => valid(&V::Str(200), a),
            ("url" | "preview_url", Some(Any::Str(s))) => gif_url(s),
            ("width" | "height", Some(a)) => valid(&V::Num(0.0, 16384.0), a),
            _ => false,
        }
    };
    const FIELDS: [&str; 6] = ["id", "title", "url", "preview_url", "width", "height"];
    map.iter()
        .all(|(k, v)| FIELDS.contains(&k.as_str()) && field(k, Some(v)))
        && FIELDS.iter().all(|k| field(k, map.get(*k)))
}

/// %XX escapes as net/url's unescape accepts them; the decoded byte count.
fn unescaped_len(s: &str) -> Option<usize> {
    let b = s.as_bytes();
    let (mut i, mut n) = (0, 0);
    while i < b.len() {
        if b[i] == b'%' {
            if !(b.get(i + 1)?.is_ascii_hexdigit() && b.get(i + 2)?.is_ascii_hexdigit()) {
                return None;
            }
            i += 3;
        } else {
            i += 1;
        }
        n += 1;
    }
    Some(n)
}

/// validPreferenceGIFs' URL rule: url.Parse succeeds, http(s), no user info,
/// host static.klipy.com (any case, no port), a path longer than "/", no
/// whitespace.
pub fn gif_url(s: &str) -> bool {
    if s.len() > 2048 || s.contains([' ', '\t', '\n', '\r']) {
        return false;
    }
    if s.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return false;
    }
    let (rest, fragment) = s.split_once('#').unwrap_or((s, ""));
    if unescaped_len(fragment).is_none() {
        return false;
    }
    let Some((scheme, rest)) = rest.split_once(':') else {
        return false;
    };
    let mut chars = scheme.chars();
    if !chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        || !chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    {
        return false;
    }
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return false;
    }
    let rest = rest.split_once('?').map_or(rest, |(r, _)| r);
    let Some(after) = rest.strip_prefix("//") else {
        return false;
    };
    let (authority, path) = match after.find('/') {
        Some(i) => after.split_at(i),
        None => (after, ""),
    };
    authority.eq_ignore_ascii_case("static.klipy.com") && unescaped_len(path).is_some_and(|n| n > 1)
}

/// UpdatePreferencesRequest.Validate.
pub fn validate(data: &[u8]) -> bool {
    if data.is_empty() || data.len() > MAX_PATCH_BYTES {
        return false;
    }
    let Some(doc) = gojson::parse_document(data) else {
        return false;
    };
    // Every number must fit a float64, or the whole Unmarshal fails.
    fn numbers_fit(v: &Value) -> bool {
        match v {
            Value::Num(n) => float(n).is_some(),
            Value::Array(items) => items.iter().all(numbers_fit),
            Value::Object(members) => members.iter().all(|(_, v)| numbers_fit(v)),
            _ => true,
        }
    }
    if !numbers_fit(&doc) {
        return false;
    }
    let Any::Obj(map) = Any::from(doc) else {
        return false;
    };
    map.iter().all(|(key, value)| {
        NAMESPACES
            .iter()
            .find(|(name, _)| name == key)
            .is_some_and(|(_, v)| valid(v, value))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lines of `op<TAB>hex input<TAB>Go's result` from
    /// tools/preferences-vectors.go.
    const GO_VECTORS: &str = include_str!("../../tests/preferences_go_vectors.txt");

    #[test]
    fn matches_go() {
        let mut n = 0;
        for line in GO_VECTORS.lines().filter(|l| !l.is_empty()) {
            let mut parts = line.splitn(3, '\t');
            let (op, input, want) = (
                parts.next().unwrap(),
                parts.next().unwrap(),
                parts.next().unwrap(),
            );
            let input = hex::decode(input).unwrap();
            let got = match op {
                "validate" => validate(&input).to_string(),
                "filter" => filter(&input).unwrap_or_else(|| "ERR".into()),
                "audience" => profile_audience(&input).unwrap_or("ERR").to_string(),
                "updates" => updates_profile_audience(&String::from_utf8_lossy(&input)).to_string(),
                "gif" => gif_url(&String::from_utf8_lossy(&input)).to_string(),
                "merge" => {
                    let text = String::from_utf8_lossy(&input);
                    let (a, b) = text.split_once('\u{1}').unwrap();
                    match (decode_object(a.as_bytes()), decode_object(b.as_bytes())) {
                        (Some(mut dst), Some(patch)) => {
                            merge(&mut dst, patch);
                            marshal(&Any::Obj(dst))
                        }
                        _ => "ERR".into(),
                    }
                }
                _ => panic!("op {op}"),
            };
            assert_eq!(got, want, "{op} {:?}", String::from_utf8_lossy(&input));
            n += 1;
        }
        assert!(n > 50, "{n} vectors");
    }
}

#[cfg(test)]
mod game_activity_tests {
    use super::game_activity_audience as a;

    #[test]
    fn reads_like_go() {
        assert_eq!(a(b""), Some("none"));
        assert_eq!(a(b"{}"), Some("none"));
        assert_eq!(a(br#"{"privacy":null}"#), Some("none"));
        assert_eq!(
            a(br#"{"privacy":{"gameActivityNewServerAudience":"all"}}"#),
            Some("all")
        );
        assert_eq!(
            a(br#"{"PRIVACY":{"GameActivityNewServerAudience":"small"}}"#),
            Some("small")
        );
        assert_eq!(
            a(br#"{"privacy":{"gameActivityNewServerAudience":"all"},"privacy":{}}"#),
            Some("all")
        );
        assert_eq!(
            a(br#"{"privacy":{"gameActivityNewServerAudience":"all"},"privacy":null}"#),
            Some("none")
        );
        assert_eq!(a(br#"{"privacy":{"gameActivityNewServerAudience":"all","gameActivityNewServerAudience":null}}"#), Some("none"));
        assert_eq!(
            a(br#"{"privacy":{"gameActivityNewServerAudience":"friends"}}"#),
            None
        );
        assert_eq!(a(br#"{"privacy":{"shareGameActivity":"yes"}}"#), None);
        assert_eq!(a(br#"{"privacy":"x"}"#), None);
        assert_eq!(
            a(br#"{"privacy":{"gameActivityServerOverrides":{"":true}}}"#),
            None
        );
        assert_eq!(
            a(br#"{"privacy":{"gameActivityServerOverrides":{"constructor":false}}}"#),
            None
        );
        assert_eq!(
            a(br#"{"privacy":{"gameActivityServerOverrides":{"s1":1}}}"#),
            None
        );
        assert_eq!(a(br#"{"privacy":{"gameActivityServerOverrides":{"s1":null},"gameActivityNewServerAudience":"all"}}"#), Some("all"));
    }
}
