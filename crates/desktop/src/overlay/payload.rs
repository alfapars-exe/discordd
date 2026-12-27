//! What each overlay page receives: only the fields it draws. Port of
//! electron/overlay-hud-payload.ts and electron/overlay-action-payload.ts.
use serde::Serialize;
use serde_json::{Value, json};

use super::contract::{GameNotice, Snapshot, on};
use super::geometry::Geometry;
use super::notices::Greeting;

pub struct HudState {
    pub notices: Vec<GameNotice>,
    pub go_live: Option<Greeting>,
    pub welcome: Option<Greeting>,
    pub notification_actions_failed: bool,
    pub unlocked: bool,
    pub layout_save_failed: bool,
    pub quick_actions_failed: bool,
}

#[derive(Debug, Serialize)]
pub struct ReplyButton {
    pub id: String,
    pub row: usize,
}

fn value(snapshot: &Snapshot) -> Value {
    // Plain data with text keys: it cannot fail.
    serde_json::to_value(snapshot).unwrap_or_default()
}

pub fn hud(snapshot: &Snapshot, geometry: Option<&Geometry>, state: &HudState) -> Value {
    let rows = |count: fn(&Geometry) -> usize| geometry.map_or(0, count);
    let height = |of: fn(&Geometry) -> f64| geometry.map_or(0.0, of);
    let mut notices = state.notices.clone();
    notices.truncate(rows(|g| g.notice_rows));

    let mut shown = snapshot.clone();
    let (activity, chat) = (rows(|g| g.activity_rows), rows(|g| g.chat_rows));
    let notifications = rows(|g| g.notification_rows);
    shown.voice_overlay_activity = Some(activity > 0);
    shown.activities.get_or_insert_default().truncate(activity);
    shown.voice_overlay_notifications = Some(notifications > 0);
    shown
        .notifications
        .get_or_insert_default()
        .truncate(notifications);
    shown.voice_overlay_chat = Some(chat > 0);
    if chat > 0 {
        // The newest messages are the last ones.
        let messages = shown.chat_messages.get_or_insert_default();
        messages.drain(..messages.len().saturating_sub(chat));
    } else {
        shown.chat_status = None;
        shown.chat_messages = None;
    }

    let mut page = value(&shown);
    page["voiceOverlayMaxParticipants"] = json!(rows(|g| g.max_participants));
    page["mediaHeight"] = json!(height(|g| g.media_height));
    page["goLiveHeight"] = json!(height(|g| g.go_live_height));
    page["welcomeHeight"] = json!(height(|g| g.welcome_height));
    page["gameActivityNoticeHeight"] = json!(rows(|g| g.notice_rows) * 48);
    page["gameActivityNotices"] = json!(notices);
    page["goLive"] = json!(state.go_live);
    page["welcome"] = json!(state.welcome);
    page["notificationActionsUnavailable"] =
        json!(on(snapshot.voice_overlay_notification_actions) && state.notification_actions_failed);
    page["unlocked"] = json!(state.unlocked);
    page["layoutSaveFailed"] = json!(state.layout_save_failed);
    page["quickActionsUnavailable"] = json!(state.quick_actions_failed);
    page
}

/// Takes the absent fields out, as a page would see `undefined`.
fn without_nulls(mut page: Value) -> Value {
    if let Some(fields) = page.as_object_mut() {
        fields.retain(|_, value| !value.is_null());
    }
    page
}

pub fn chat_actions(snapshot: &Snapshot, expanded: bool) -> Value {
    without_nulls(json!({
        "enabled": true, "voiceOverlayChat": true, "voiceOverlayChatActions": true,
        "chatStatus": "ready", "chatMessages": [], "chatActionSession": snapshot.chat_action_session,
        "voiceOverlayChatCompose": expanded,
        "chatComposeSession": snapshot.chat_compose_session.as_ref().filter(|_| expanded),
        "participants": [], "voiceOverlayNotifications": false, "notifications": [],
    }))
}

/// Sent before the chat buttons go: nothing they could act with stays.
pub fn chat_actions_off() -> Value {
    json!({
        "enabled": false, "voiceOverlayChat": false, "voiceOverlayChatActions": false,
        "participants": [],
    })
}

/// Opaque ids, row numbers and sessions; no name, conversation or text.
pub fn notification_actions(snapshot: &Snapshot, buttons: &[ReplyButton]) -> Value {
    without_nulls(json!({
        "enabled": true, "voiceOverlayNotifications": true, "voiceOverlayNotificationActions": true,
        "notificationActionSession": snapshot.notification_action_session, "participants": [],
        "notificationReplySession": snapshot.notification_reply_session,
        "notificationReplyButtons": buttons,
        "voiceOverlayChat": false, "voiceOverlayChatActions": false, "voiceOverlayChatCompose": false,
    }))
}

pub fn voice_actions(snapshot: &Snapshot, unlocked: bool) -> Value {
    let mut page = value(&Snapshot {
        participants: Vec::new(),
        activities: Some(Vec::new()),
        voice_overlay_activity: Some(false),
        voice_overlay_notifications: Some(false),
        voice_overlay_notification_actions: Some(false),
        notification_action_session: None,
        notifications: Some(Vec::new()),
        notification_status: None,
        voice_overlay_chat: Some(false),
        voice_overlay_chat_actions: Some(false),
        voice_overlay_chat_compose: Some(false),
        chat_status: None,
        chat_messages: None,
        chat_action_session: None,
        chat_compose_session: None,
        chat_compose_label: None,
        ..snapshot.clone()
    });
    page["unlocked"] = json!(unlocked);
    page
}

/// The composer knows its session and the name of the channel, nothing else.
pub fn composer(snapshot: &Snapshot, session: &str) -> Value {
    without_nulls(json!({
        "enabled": true, "voiceOverlayChatCompose": true, "chatComposeSession": session,
        "chatComposeLabel": snapshot.chat_compose_label,
    }))
}

#[cfg(test)]
mod tests {
    use super::super::contract::tests::{NOW, person, snapshot};
    use super::super::geometry::calculate;
    use super::*;
    use crate::bounds::Rect;

    fn state() -> HudState {
        HudState {
            notices: Vec::new(),
            go_live: None,
            welcome: None,
            notification_actions_failed: true,
            unlocked: false,
            layout_save_failed: true,
            quick_actions_failed: false,
        }
    }

    fn rows() -> Snapshot {
        let say = |id: &str| json!({ "id": id, "author": "fixture", "text": id });
        let card = |id: &str| json!({ "userId": id, "label": id, "gameName": id });
        snapshot(&json!({
            "participants": [], "voiceOverlayChat": true, "chatStatus": "ready",
            "chatMessages": [say("old"), say("middle"), say("new")],
            "activities": [card("first"), card("second")],
            "voiceOverlayNotifications": true, "notificationStatus": "ready", "voiceOverlayNotificationActions": true,
            "notifications": [{ "id": "first", "category": "message" }, { "id": "second", "category": "mention" }],
        }))
    }

    #[test]
    fn the_main_overlay_gets_the_newest_messages_and_the_first_other_rows() {
        let snapshot = rows();
        let area = Rect {
            x: 0.0,
            y: 0.0,
            width: 1920.0,
            height: 1080.0,
        };
        let geometry = Geometry {
            chat_rows: 2,
            activity_rows: 1,
            notification_rows: 1,
            max_participants: 3,
            ..calculate(&snapshot, area, NOW).unwrap()
        };
        let page = hud(&snapshot, Some(&geometry), &state());
        let ids = |list: &str, key: &str| {
            let rows = page[list].as_array().unwrap().iter();
            rows.map(|row| row[key].as_str().unwrap())
                .collect::<Vec<_>>()
        };
        assert_eq!(ids("chatMessages", "id"), ["middle", "new"]);
        assert_eq!(ids("activities", "userId"), ["first"]);
        assert_eq!(ids("notifications", "id"), ["first"]);
        assert_eq!(page["voiceOverlayMaxParticipants"], 3);
        assert_eq!(page["notificationActionsUnavailable"], true);
        assert_eq!(page["layoutSaveFailed"], true);
    }

    #[test]
    fn without_a_place_no_panel_is_shown() {
        let page = hud(&rows(), None, &state());
        assert_eq!(page["voiceOverlayChat"], false);
        assert!(page.get("chatMessages").is_none() && page.get("chatStatus").is_none());
        for list in ["activities", "notifications", "gameActivityNotices"] {
            assert_eq!(page[list], json!([]), "{list}");
        }
        assert_eq!(page["mediaHeight"], 0.0);
        assert_eq!(page["voiceOverlayMaxParticipants"], 0);
        let quiet = snapshot(&json!({ "voiceOverlayNotificationActions": false }));
        assert_eq!(
            hud(&quiet, None, &state())["notificationActionsUnavailable"],
            false
        );
    }

    fn private() -> Snapshot {
        snapshot(&json!({
            "participants": [person("private-user")],
            "voiceOverlayChat": true, "voiceOverlayChatActions": true, "voiceOverlayChatCompose": true, "chatStatus": "ready",
            "chatMessages": [{ "id": "private-message", "author": "private-author", "text": "private-body" }],
            "chatActionSession": "open-grant", "chatComposeSession": "compose-grant", "chatComposeLabel": "private-channel",
            "activities": [{ "userId": "private-user", "label": "private-activity", "gameName": "private-game" }],
            "voiceOverlayNotifications": true, "voiceOverlayNotificationActions": true, "notificationStatus": "ready",
            "notifications": [{ "id": "private-notification", "category": "message" }],
            "notificationReplyIds": ["private-notification"], "notificationReplySession": "reply-grant",
            "notificationActionSession": "inbox-grant", "voiceActionSession": "voice-grant",
        }))
    }

    fn hides(page: &Value, secrets: &[&str]) {
        let wire = page.to_string();
        for secret in secrets {
            assert!(!wire.contains(secret), "{secret} in {wire}");
        }
    }

    #[test]
    fn the_chat_buttons_may_write_only_when_expanded_and_never_see_messages() {
        for expanded in [false, true] {
            let page = chat_actions(&private(), expanded);
            assert_eq!(page["chatActionSession"], "open-grant");
            assert_eq!(page.get("chatComposeSession").is_some(), expanded);
            hides(
                &page,
                &["private-", "inbox-grant", "reply-grant", "voice-grant"],
            );
        }
    }

    #[test]
    fn the_notification_buttons_get_ids_and_rows_only() {
        let button = ReplyButton {
            id: "opaque-reply".into(),
            row: 2,
        };
        let page = notification_actions(&private(), &[button]);
        assert_eq!(
            page["notificationReplyButtons"],
            json!([{ "id": "opaque-reply", "row": 2 }])
        );
        assert_eq!(page["notificationActionSession"], "inbox-grant");
        assert_eq!(page["notificationReplySession"], "reply-grant");
        hides(
            &page,
            &["private-", "compose-grant", "open-grant", "voice-grant"],
        );
    }

    #[test]
    fn the_call_buttons_get_no_people_chat_or_games() {
        let page = voice_actions(&private(), true);
        assert_eq!(page["unlocked"], true);
        assert_eq!(page["voiceActionSession"], "voice-grant");
        for list in ["participants", "activities", "notifications"] {
            assert_eq!(page[list], json!([]));
        }
        hides(
            &page,
            &[
                "private-body",
                "private-user",
                "private-game",
                "private-channel",
                "compose-grant",
            ],
        );
    }
}
