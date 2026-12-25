//! Port of electron/voice-overlay-contract.test.ts. The tests of the load
//! fence and of the acknowledged snapshot are in hud_tests.rs.
use serde_json::json;

use super::*;

pub const NOW: i64 = 1_800_000_000_000;

/// The page's snapshot with some fields changed; null takes a field away.
pub fn raw(patch: &Value) -> Value {
    let base = json!({
        "enabled": true,
        "participants": [person("user-123")],
        "speakingOpacity": 100, "idleOpacity": 35, "scale": 100,
        "position": "bottom-left", "speakingOnly": false,
        "voiceOverlayAvatarSize": "small", "voiceOverlayNameDisplay": "always",
        "voiceOverlayMaxParticipants": 25,
    });
    merge(&base, patch)
}

pub fn merge(base: &Value, patch: &Value) -> Value {
    let mut merged = base.clone();
    for (key, value) in patch.as_object().unwrap() {
        if value.is_null() {
            merged.as_object_mut().unwrap().remove(key);
        } else {
            merged[key] = value.clone();
        }
    }
    merged
}

pub fn person(id: &str) -> Value {
    json!({
        "id": id, "name": "Ada", "avatarUrl": "/api/uploads/avatars/ada.png",
        "speaking": true, "muted": false, "deafened": false,
    })
}

pub fn snapshot(patch: &Value) -> Snapshot {
    parse(patch).expect("a valid snapshot")
}

fn parse(patch: &Value) -> Option<Snapshot> {
    Snapshot::parse(&raw(patch), NOW)
}

fn refused(base: &Value, patches: &[Value]) {
    assert!(parse(base).is_some(), "the base itself is refused: {base}");
    for patch in patches {
        assert!(parse(&merge(base, patch)).is_none(), "accepted {patch}");
    }
}

/// Null does not take the field away here: the page sent null.
fn refused_values(base: &Value, key: &str, values: &[Value]) {
    for value in values {
        let mut sent = raw(base);
        sent[key] = value.clone();
        assert!(Snapshot::parse(&sent, NOW).is_none(), "{key}: {value}");
    }
}

pub fn notice(kind: &str, number: u32) -> Value {
    json!({
        "noticeId": format!("12345678-1234-4234-8234-{number:012}"),
        "label": "Friend", "gameName": "CS2", "kind": kind, "expiresAt": NOW + 10_000,
    })
}

#[test]
fn only_known_fields_come_through_and_old_pages_get_defaults() {
    let full = parse(&json!({ "ignored": { "untrusted": true } })).unwrap();
    assert_eq!(full, parse(&json!({})).unwrap());
    assert!(
        serde_json::to_value(&full)
            .unwrap()
            .get("ignored")
            .is_none()
    );
    assert!(
        serde_json::to_value(&full)
            .unwrap()
            .get("voiceOverlayChat")
            .is_none()
    );
    let old = json!({
        "voiceOverlayAvatarSize": null, "voiceOverlayNameDisplay": null,
        "voiceOverlayMaxParticipants": null,
    });
    assert_eq!(parse(&old).unwrap(), full);
}

#[test]
fn flags_are_strictly_boolean() {
    for key in [
        "voiceOverlayPinned",
        "voiceOverlayQuickActions",
        "voiceOverlayClickableActions",
        "voiceOverlayCompatibility",
        "voiceOverlayVideo",
        "voiceOverlayStreams",
        "voiceOverlayActivity",
        "voiceOverlayGameActivityNotifications",
        "voiceOverlayNowPlayingNotifications",
        "voiceOverlayWelcome",
        "voiceOverlayGoLive",
        "goLiveEligible",
        "voiceOverlayNotifications",
        "voiceOverlayNotificationActions",
        "voiceOverlayChat",
        "voiceOverlayChatActions",
        "voiceOverlayChatCompose",
        "selfMuted",
        "selfDeafened",
    ] {
        assert!(parse(&json!({ key: false })).is_some(), "{key}");
        let wrong = [json!(1), json!("true"), json!(null), json!({}), json!([])];
        refused_values(&json!({}), key, &wrong);
    }
}

#[test]
fn quick_actions_accept_only_a_bounded_session() {
    let parsed = snapshot(&json!({
        "voiceOverlayQuickActions": true, "voiceOverlayClickableActions": false,
        "voiceActionSession": "session-a", "selfMuted": false, "selfDeafened": true,
    }));
    assert_eq!(parsed.voice_action_session.as_deref(), Some("session-a"));
    let wrong = [json!("x".repeat(257)), json!("bad\nvalue"), json!(null)];
    refused_values(&json!({}), "voiceActionSession", &wrong);
}

#[test]
fn activity_cards_are_bounded_unique_and_hold_only_what_is_shown() {
    let card = json!({ "userId": "friend", "label": "Friend", "gameName": "Game", "executablePath": "not-forwarded" });
    let base = json!({ "voiceOverlayActivity": true, "activities": [card] });
    assert_eq!(
        serde_json::to_value(snapshot(&base).activities).unwrap(),
        json!([{ "userId": "friend", "label": "Friend", "gameName": "Game" }])
    );
    refused(
        &base,
        &[
            json!({ "activities": [card, card] }),
            json!({ "activities": (0..6).map(|n| merge(&card, &json!({ "userId": n.to_string() }))).collect::<Vec<_>>() }),
            json!({ "activities": [merge(&card, &json!({ "label": "bad\nname" }))] }),
            json!({ "activities": [merge(&card, &json!({ "gameName": "x".repeat(129) }))] }),
        ],
    );
}

#[test]
fn notifications_are_three_opaque_indicators_without_content() {
    let base = json!({
        "voiceOverlayNotifications": true, "notificationStatus": "ready",
        "notifications": [
            { "id": "notification-1", "category": "mention", "body": "must not cross" },
            { "id": "notification-2", "category": "friend_request", "actor": "private-user" },
        ],
    });
    assert_eq!(
        serde_json::to_value(snapshot(&base).notifications).unwrap(),
        json!([{ "id": "notification-1", "category": "mention" }, { "id": "notification-2", "category": "friend_request" }])
    );
    let one = |id: &str, category: &str| json!({ "id": id, "category": category });
    refused(
        &base,
        &[
            json!({ "notificationStatus": "unknown" }),
            json!({ "voiceOverlayNotifications": false, "notifications": [] }),
            json!({ "notifications": (["a", "b", "c", "d"].map(|id| one(id, "system"))) }),
            json!({ "notifications": [one("n", "mention"), one("n", "reply")] }),
            json!({ "notifications": [one("n", "dm")] }),
            json!({ "notifications": [one("\n", "system")] }),
            json!({ "notificationStatus": "loading" }),
        ],
    );
}

#[test]
fn an_inbox_session_needs_its_own_consent_and_something_unread() {
    let base = json!({
        "voiceOverlayNotifications": true, "voiceOverlayNotificationActions": true,
        "notificationStatus": "ready", "notifications": [{ "id": "n1", "category": "mention" }],
        "notificationActionSession": "auth-gen:opaque",
    });
    refused(
        &base,
        &[
            json!({ "voiceOverlayNotificationActions": false }),
            json!({ "voiceOverlayNotifications": false }),
            json!({ "notificationStatus": "loading" }),
            json!({ "notifications": [] }),
        ],
    );
}

#[test]
fn chat_is_bounded_and_line_endings_are_made_one() {
    let base = json!({
        "voiceOverlayChat": true, "chatStatus": "ready",
        "chatMessages": [{ "id": "m1", "author": "Ada", "text": "first\r\nsecond\rthird\tline" }],
    });
    let parsed = snapshot(&base);
    assert_eq!(
        parsed.chat_messages.unwrap()[0].text,
        "first\nsecond\nthird\tline"
    );
    let say = |id: &str, text: &str| json!({ "id": id, "author": "Ada", "text": text });
    refused(
        &base,
        &[
            json!({ "voiceOverlayChat": false }),
            json!({ "chatStatus": "unavailable" }),
            json!({ "chatStatus": "loading" }),
            json!({ "chatStatus": null }),
            json!({ "chatMessages": [{ "id": "m1", "author": "Ada", "text": "hello", "html": "<b>" }] }),
            json!({ "chatMessages": [say("m1", "bad\u{1}text")] }),
            json!({ "chatMessages": [say("m1", " \n")] }),
            json!({ "chatMessages": [say("m1", &"x".repeat(501))] }),
            json!({ "chatMessages": (0..6).map(|n| say(&n.to_string(), "hello")).collect::<Vec<_>>() }),
            json!({ "chatMessages": [say("m1", "hello"), say("m1", "again")] }),
        ],
    );
    assert!(
        parse(
            &json!({ "voiceOverlayChat": true, "chatStatus": "unavailable", "chatMessages": [] })
        )
        .is_some()
    );
}

#[test]
fn opening_the_chat_needs_a_ready_panel_and_a_bounded_session() {
    let base = json!({
        "voiceOverlayChat": true, "voiceOverlayChatActions": true, "chatStatus": "ready",
        "chatMessages": [], "chatActionSession": "scope:opaque",
    });
    refused(
        &base,
        &[
            json!({ "voiceOverlayChat": false }),
            json!({ "voiceOverlayChatActions": false }),
            json!({ "chatStatus": "unavailable" }),
            json!({ "chatActionSession": "bad\nvalue" }),
            json!({ "chatActionSession": "x".repeat(257) }),
        ],
    );
}

#[test]
fn writing_in_the_chat_needs_its_own_session_and_both_settings() {
    let base = json!({
        "voiceOverlayChat": true, "voiceOverlayChatActions": true, "voiceOverlayChatCompose": true,
        "chatStatus": "ready", "chatMessages": [], "chatActionSession": "open-scope",
        "chatComposeSession": "compose-scope", "chatComposeLabel": "general",
    });
    refused(
        &base,
        &[
            json!({ "voiceOverlayChat": false }),
            json!({ "voiceOverlayChatActions": false }),
            json!({ "voiceOverlayChatCompose": false }),
            json!({ "chatStatus": "unavailable" }),
            json!({ "chatComposeSession": null }),
            json!({ "chatComposeSession": "bad\nvalue" }),
            json!({ "chatComposeSession": "x".repeat(257) }),
            json!({ "chatComposeLabel": "bad\nlabel" }),
            json!({ "chatComposeLabel": "bad\u{85}label" }),
            json!({ "chatComposeLabel": "x".repeat(129) }),
        ],
    );
    let off = json!({ "chatComposeSession": null, "chatComposeLabel": null, "voiceOverlayChatCompose": false });
    assert!(parse(&merge(&base, &off)).is_some());
}

#[test]
fn widget_options_accept_only_their_documented_values() {
    let parsed = snapshot(&json!({
        "voiceOverlayAvatarSize": "large", "voiceOverlayNameDisplay": "speaking", "voiceOverlayMaxParticipants": 0,
    }));
    assert_eq!(parsed.voice_overlay_avatar_size, AvatarSize::Large);
    assert_eq!(parsed.voice_overlay_name_display, NameDisplay::Speaking);
    assert_eq!(parsed.voice_overlay_max_participants, 0);
    refused(
        &json!({}),
        &[
            json!({ "voiceOverlayAvatarSize": "medium" }),
            json!({ "voiceOverlayNameDisplay": "quiet" }),
            json!({ "voiceOverlayMaxParticipants": -1 }),
            json!({ "voiceOverlayMaxParticipants": 26 }),
            json!({ "voiceOverlayMaxParticipants": 1.5 }),
        ],
    );
}

#[test]
fn malformed_settings_and_participants_are_refused() {
    let with = |patch: Value| json!({ "participants": [merge(&person("a"), &patch)] });
    refused(
        &json!({}),
        &[
            json!({ "enabled": 1 }),
            json!({ "speakingOnly": "false" }),
            json!({ "speakingOpacity": "100" }),
            json!({ "idleOpacity": 101 }),
            json!({ "scale": 74 }),
            json!({ "position": "bottom-right-extra" }),
            with(json!({ "muted": 0 })),
            with(json!({ "id": " " })),
            with(json!({ "name": "\nname" })),
            with(json!({ "avatarUrl": "javascript:alert(1)" })),
            with(json!({ "avatarUrl": "//evil.invalid/a.png" })),
            with(json!({ "avatarUrl": "/a\\b" })),
            with(json!({ "avatarUrl": "https://user:pass@host.test/a.png" })),
            json!({ "participants": [person("a"), person("a")] }),
            json!({ "participants": (0..65).map(|n| person(&n.to_string())).collect::<Vec<_>>() }),
        ],
    );
    assert!(parse(&with(json!({ "avatarUrl": "" }))).is_some());
    assert!(parse(&with(json!({ "avatarUrl": "https://host.test/a.png" }))).is_some());
    for value in [json!(null), json!([]), json!("text")] {
        assert!(Snapshot::parse(&value, NOW).is_none());
    }
}

#[test]
fn a_page_cannot_write_what_only_the_shell_decides() {
    assert!(
        parse(&json!({ "voiceOverlayWelcome": true, "overlayNotificationDurationMs": 20000 }))
            .is_some()
    );
    assert!(parse(&json!({ "voiceOverlayGoLive": true, "goLiveEligible": true, "goLiveSession": "room-a" })).is_some());
    refused(
        &json!({}),
        &[
            json!({ "overlayNotificationDurationMs": 0 }),
            json!({ "overlayNotificationDurationMs": 20001 }),
            json!({ "overlayNotificationDurationMs": 3000.5 }),
            json!({ "welcome": { "id": 1, "expiresAt": 999_999 } }),
            json!({ "welcomeHeight": 32 }),
            json!({ "voiceOverlayGoLive": true, "goLiveEligible": true }),
            json!({ "goLiveSession": "bad\nroom" }),
            json!({ "goLive": { "id": 1, "expiresAt": 99999 } }),
            json!({ "goLiveHeight": 64 }),
        ],
    );
}

#[test]
fn replies_name_only_listed_messages_and_need_a_session() {
    let base = json!({
        "voiceOverlayNotifications": true, "voiceOverlayNotificationActions": true, "notificationStatus": "ready",
        "notifications": [{ "id": "mention", "category": "mention" }, { "id": "friend", "category": "friend_request" }],
        "notificationReplyIds": ["mention"], "notificationReplySession": "reply-session",
    });
    let direct = json!({ "notifications": [{ "id": "dm", "category": "message" }], "notificationReplyIds": ["dm"] });
    assert!(parse(&merge(&base, &direct)).is_some());
    refused(
        &base,
        &[
            json!({ "notificationReplyIds": ["missing"] }),
            json!({ "notificationReplyIds": ["friend"] }),
            json!({ "notificationReplyIds": ["mention", "mention"] }),
            json!({ "notificationReplySession": null }),
            json!({ "notificationReplySession": "bad\nsession" }),
            json!({ "notificationReplyButtons": [{ "id": "mention", "row": 0 }] }),
            json!({ "voiceOverlayNotificationActions": false }),
        ],
    );
}

#[test]
fn game_notices_expire_and_each_kind_has_its_own_setting() {
    let (activity, playing) = (notice("game_activity", 1), notice("now_playing", 2));
    let base = json!({
        "voiceOverlayCompatibility": true, "voiceOverlayGameActivityNotifications": true,
        "voiceOverlayNowPlayingNotifications": false, "gameActivityNotices": [activity, playing],
    });
    let kept = |patch: Value| {
        let notices = snapshot(&merge(&base, &patch)).game_activity_notices;
        serde_json::to_value(notices).unwrap()
    };
    assert_eq!(kept(json!({})), json!([activity]));
    assert_eq!(
        kept(json!({ "voiceOverlayGameActivityNotifications": false })),
        json!([])
    );
    assert_eq!(
        kept(json!({ "voiceOverlayNowPlayingNotifications": true })),
        json!([activity, playing])
    );
    let old = merge(&activity, &json!({ "expiresAt": NOW - 1 }));
    assert_eq!(kept(json!({ "gameActivityNotices": [old] })), json!([]));
    assert!(snapshot(&base).visible_notices(NOW + 10_000).is_empty());
}

#[test]
fn a_game_notice_carries_no_identity_link_or_long_life() {
    let good = notice("game_activity", 1);
    let with = |patch: Value| json!({ "gameActivityNotices": [merge(&good, &patch)] });
    refused(
        &json!({ "voiceOverlayGameActivityNotifications": true, "gameActivityNotices": [good] }),
        &[
            with(json!({ "userId": "private" })),
            with(json!({ "ticket": "private" })),
            with(json!({ "url": "steam://run/730" })),
            with(json!({ "noticeId": "user-id" })),
            with(json!({ "label": "x".repeat(81) })),
            with(json!({ "gameName": "x".repeat(81) })),
            with(json!({ "label": "bad\nlabel" })),
            with(json!({ "kind": "join" })),
            with(json!({ "expiresAt": "never" })),
            with(json!({ "expiresAt": NOW + 21_000 })),
            json!({ "gameActivityNotices": [good, good] }),
            json!({ "gameActivityNotices": (0..4).map(|n| notice("game_activity", n)).collect::<Vec<_>>() }),
        ],
    );
}
