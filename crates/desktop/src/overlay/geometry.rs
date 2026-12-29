//! How large the overlay is and where it stands, in device-independent
//! pixels. Port of electron/voice-overlay-geometry.ts.
use super::contract::{AvatarSize, Position, Snapshot, Status, on};
use crate::bounds::Rect;

const MARGIN: f64 = 24.0;
const PADDING: f64 = 8.0;
const ROW_GAP: f64 = 6.0;
const ROW_WIDTH: f64 = 280.0;
const MIN_WIDTH: f64 = 180.0;
/// Below this the panels with text do not fit.
const PANEL_WIDTH: f64 = 196.0;
const NOTIFICATION_ROW: f64 = 32.0;
const CHAT_ROW: f64 = 72.0;
const ACTIVITY_ROW: f64 = 40.0;
const NOTICE_ROW: f64 = 48.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Geometry {
    pub rect: Rect,
    pub should_show: bool,
    pub visible_participants: usize,
    pub max_participants: usize,
    pub activity_rows: usize,
    pub chat_rows: usize,
    pub notification_rows: usize,
    pub notice_rows: usize,
    pub actions_height: f64,
    pub welcome_height: f64,
    pub go_live_height: f64,
    pub media_height: f64,
}

/// JavaScript's `Math.round`.
fn round(value: f64) -> f64 {
    (value + 0.5).floor()
}

fn clamp(value: f64, min: f64, max: f64) -> f64 {
    value.min(max).max(min)
}

fn counted(rows: usize) -> f64 {
    // Never more than 64.
    #[allow(clippy::cast_precision_loss)]
    let rows = rows as f64;
    rows
}

/// How many whole rows fit; none when there is no room at all.
fn fitting(room: f64, row: f64) -> usize {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let rows = (room / row).floor().max(0.0) as usize;
    rows
}

/// The title line and its rows; nothing without rows.
fn panel(rows: usize, row: f64) -> f64 {
    if rows > 0 {
        20.0 + counted(rows) * row
    } else {
        0.0
    }
}

fn length<T>(list: Option<&Vec<T>>) -> usize {
    list.map_or(0, Vec::len)
}

/// Keeps a window inside the area; an oversized one at its top left.
/// Monitors left of the main one have negative coordinates.
pub fn constrain((x, y): (f64, f64), size: Rect, area: Rect) -> (f64, f64) {
    (
        round(clamp(
            x,
            area.x,
            area.x + (area.width - size.width).max(0.0),
        )),
        round(clamp(
            y,
            area.y,
            area.y + (area.height - size.height).max(0.0),
        )),
    )
}

/// The place as fractions of the free room, which a resized game keeps.
pub fn normalize(at: (f64, f64), size: Rect, area: Rect) -> (f64, f64) {
    let (x, y) = constrain(at, size, area);
    let share = |offset: f64, room: f64| if room > 0.0 { offset / room } else { 0.0 };
    (
        share(x - area.x, area.width - size.width),
        share(y - area.y, area.height - size.height),
    )
}

pub fn restore((x, y): (f64, f64), size: Rect, area: Rect) -> (f64, f64) {
    let at = (
        area.x + x * (area.width - size.width).max(0.0),
        area.y + y * (area.height - size.height).max(0.0),
    );
    constrain(at, size, area)
}

/// The configured number of people is an upper bound; the area can lower it.
/// None when the area itself is unusable.
pub fn calculate(snapshot: &Snapshot, area: Rect, now: i64) -> Option<Geometry> {
    let sides = [area.x, area.y, area.width, area.height];
    if !sides.iter().all(|side| side.is_finite()) || area.width < 1.0 || area.height < 1.0 {
        return None;
    }
    let margin_x = MARGIN.min(((area.width - 1.0) / 2.0).floor());
    let margin_y = MARGIN.min(((area.height - 1.0) / 2.0).floor());
    let max_width = (area.width - margin_x * 2.0).floor().max(1.0);
    let max_height = (area.height - margin_y * 2.0).floor().max(1.0);
    let wide = max_width >= PANEL_WIDTH;

    let scale = snapshot.scale / 100.0;
    let row = match snapshot.voice_overlay_avatar_size {
        AvatarSize::Large => 48.0,
        AvatarSize::Small => 36.0,
    };
    let people = |count: usize| {
        if count == 0 {
            0.0
        } else {
            (counted(count) * row + (counted(count) - 1.0) * ROW_GAP) * scale
        }
    };
    let matching = snapshot
        .participants
        .iter()
        .filter(|person| !snapshot.speaking_only || person.speaking)
        .count();
    let max_people = snapshot.voice_overlay_max_participants as usize;
    let requested = matching.min(max_people);
    // A normal five-person game call stays visible before optional panels
    // take the height.
    let reserved = if snapshot.is_game() {
        people(requested.min(5)).min((max_height - PADDING * 2.0).max(0.0))
    } else {
        0.0
    };

    let extra = max_height - reserved;
    let go_live = snapshot.is_game()
        && on(snapshot.voice_overlay_go_live)
        && on(snapshot.go_live_eligible)
        && wide
        && extra >= 192.0;
    let go_live_height = if go_live { 64.0 } else { 0.0 };
    let welcome = on(snapshot.voice_overlay_welcome) && wide && extra - go_live_height >= 128.0;
    let welcome_height = if welcome { 32.0 } else { 0.0 };
    let media_room = extra - welcome_height - go_live_height - PADDING * 2.0;
    let media = on(snapshot.voice_overlay_video) || on(snapshot.voice_overlay_streams);
    let media_height = if media && wide && media_room >= 120.0 {
        media_room.min(320.0)
    } else {
        0.0
    };

    let content = max_height - welcome_height - go_live_height - media_height;
    let actions = on(snapshot.voice_overlay_quick_actions)
        && snapshot.voice_action_session.is_some()
        && max_width >= 112.0
        && content >= 64.0;
    let actions_height = if actions { 48.0 } else { 0.0 };

    let ready_rows = |status: Option<Status>, count: usize, max: usize| {
        if status == Some(Status::Ready) {
            count.clamp(1, max)
        } else {
            1
        }
    };
    let notification_rows = if on(snapshot.voice_overlay_notifications) && wide {
        let room = content - reserved - PADDING * 2.0 - actions_height - 20.0;
        let count = length(snapshot.notifications.as_ref());
        ready_rows(snapshot.notification_status, count, 3).min(fitting(room, NOTIFICATION_ROW))
    } else {
        0
    };
    let notification_height = panel(notification_rows, NOTIFICATION_ROW);
    let activity = on(snapshot.voice_overlay_activity)
        && wide
        && content - reserved >= PADDING * 2.0 + actions_height + notification_height + 60.0;
    let activity_least = if activity { 60.0 } else { 0.0 };
    let chat_rows = if on(snapshot.voice_overlay_chat) && snapshot.chat_status.is_some() && wide {
        let room = content
            - reserved
            - PADDING * 2.0
            - actions_height
            - notification_height
            - activity_least
            - 20.0;
        let count = length(snapshot.chat_messages.as_ref());
        ready_rows(snapshot.chat_status, count, 5).min(fitting(room, CHAT_ROW))
    } else {
        0
    };
    let chat_height = panel(chat_rows, CHAT_ROW);

    let room = content
        - PADDING * 2.0
        - actions_height
        - notification_height
        - activity_least
        - chat_height;
    let capacity = fitting(room.max(0.0) / scale + ROW_GAP, row + ROW_GAP);
    let usable = max_width >= (MIN_WIDTH * scale + PADDING * 2.0).ceil();
    let max_participants = if usable { max_people.min(capacity) } else { 0 };
    let visible_participants = requested.min(max_participants);
    let people_height = people(visible_participants);

    let activity_rows = if activity {
        let room = content
            - PADDING * 2.0
            - actions_height
            - notification_height
            - chat_height
            - people_height
            - 20.0;
        let count = length(snapshot.activities.as_ref()).max(1);
        count.min(fitting(room, ACTIVITY_ROW)).max(1)
    } else {
        0
    };
    let activity_height = panel(activity_rows, ACTIVITY_ROW);

    // Short-lived notices use only what all the others left.
    let base = people_height
        + PADDING * 2.0
        + actions_height
        + notification_height
        + activity_height
        + chat_height
        + welcome_height
        + go_live_height
        + media_height;
    let notice_rows = if wide {
        let count = snapshot.visible_notices(now).len();
        count.min(fitting(max_height - base, NOTICE_ROW))
    } else {
        0
    };

    let width = clamp((ROW_WIDTH * scale + PADDING * 2.0).ceil(), 1.0, max_width);
    let height = clamp(
        (base + counted(notice_rows) * NOTICE_ROW).ceil(),
        1.0,
        max_height,
    );
    let x = match snapshot.position {
        Position::TopRight | Position::BottomRight => area.x + area.width - width - margin_x,
        _ => area.x + margin_x,
    };
    let y = match snapshot.position {
        Position::CenterLeft => area.y + (area.height - height) / 2.0,
        Position::BottomLeft | Position::BottomRight => area.y + area.height - height - margin_y,
        _ => area.y + margin_y,
    };
    let some = visible_participants + activity_rows + notification_rows + chat_rows + notice_rows;
    Some(Geometry {
        rect: Rect {
            x: round(clamp(x, area.x, area.x + area.width - width)),
            y: round(clamp(y, area.y, area.y + area.height - height)),
            width,
            height,
        },
        should_show: snapshot.enabled && (some > 0 || actions_height > 0.0 || media_height > 0.0),
        visible_participants,
        max_participants,
        activity_rows,
        chat_rows,
        notification_rows,
        notice_rows,
        actions_height,
        welcome_height,
        go_live_height,
        media_height,
    })
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::super::contract::tests::{NOW, merge, notice, person, snapshot};
    use super::*;

    const fn area(x: f64, y: f64, width: f64, height: f64) -> Rect {
        Rect {
            x,
            y,
            width,
            height,
        }
    }

    fn people(count: usize) -> Value {
        json!(
            (0..count)
                .map(|n| person(&format!("u-{n}")))
                .collect::<Vec<_>>()
        )
    }

    fn of(patch: &Value, area: Rect) -> Geometry {
        let base = json!({ "position": "top-left", "participants": people(25) });
        calculate(&snapshot(&merge(&base, patch)), area, NOW).unwrap()
    }

    fn size(width: f64, height: f64) -> Rect {
        area(0.0, 0.0, width, height)
    }

    fn messages(count: usize) -> Value {
        json!(
            (0..count)
                .map(|n| json!({ "id": n.to_string(), "author": "Ada", "text": "hello" }))
                .collect::<Vec<_>>()
        )
    }

    fn mentions(count: usize) -> Value {
        json!(
            (0..count)
                .map(|n| json!({ "id": format!("n-{n}"), "category": "mention" }))
                .collect::<Vec<_>>()
        )
    }

    fn inside(rect: Rect, area: Rect) {
        assert!(rect.x >= area.x && rect.x + rect.width <= area.x + area.width);
        assert!(rect.y >= area.y && rect.y + rect.height <= area.y + area.height);
    }

    const LARGE: Rect = area(0.0, 0.0, 3840.0, 2160.0);

    #[test]
    fn the_size_follows_rows_avatars_scale_and_spacing() {
        let one = of(&json!({ "participants": people(1) }), LARGE);
        assert_eq!((one.rect.width, one.rect.height), (296.0, 52.0));
        assert_eq!(one.visible_participants, 1);
        let large = of(
            &json!({ "voiceOverlayAvatarSize": "large", "scale": 150 }),
            LARGE,
        );
        assert_eq!((large.rect.width, large.rect.height), (436.0, 2032.0));
        assert_eq!(large.visible_participants, 25);
        assert_eq!(of(&json!({}), LARGE).rect.height, 1060.0);
    }

    #[test]
    fn nobody_to_show_hides_the_overlay() {
        assert!(!of(&json!({ "voiceOverlayMaxParticipants": 0 }), LARGE).should_show);
        assert!(!of(&json!({ "participants": [] }), LARGE).should_show);
        let quiet = merge(&person("a"), &json!({ "speaking": false }));
        let silent = of(
            &json!({ "speakingOnly": true, "participants": [quiet] }),
            LARGE,
        );
        assert_eq!(
            (silent.visible_participants, silent.should_show),
            (0, false)
        );
        assert!(!of(&json!({ "enabled": false }), LARGE).should_show);
    }

    #[test]
    fn the_area_bounds_every_scale() {
        for scale in [75, 100, 150] {
            let screen = area(-1920.0, 0.0, 1920.0, 1080.0);
            let shown = of(
                &json!({ "scale": scale, "voiceOverlayAvatarSize": "large" }),
                screen,
            );
            assert!(shown.visible_participants > 0);
            inside(shown.rect, screen);
        }
        let small = of(
            &json!({ "voiceOverlayAvatarSize": "large" }),
            size(400.0, 300.0),
        );
        assert!(small.visible_participants < 25 && small.should_show);
    }

    #[test]
    fn all_corners_keep_their_margin_and_tiny_areas_hold_the_window() {
        let screen = area(-1280.0, -200.0, 1280.0, 1024.0);
        for position in ["top-left", "top-right", "bottom-left", "bottom-right"] {
            let rect = of(
                &json!({ "position": position, "participants": people(1) }),
                screen,
            )
            .rect;
            inside(rect, screen);
            let right = position.ends_with("right");
            let bottom = position.starts_with("bottom");
            let gap_x = if right {
                -rect.x - rect.width
            } else {
                rect.x + 1280.0
            };
            let gap_y = if bottom {
                824.0 - rect.y - rect.height
            } else {
                rect.y + 200.0
            };
            assert_eq!((gap_x, gap_y), (24.0, 24.0), "{position}");
        }
        let tiny = area(-5.0, -9.0, 30.0, 20.0);
        inside(of(&json!({}), tiny).rect, tiny);
        let base = snapshot(&json!({}));
        for wrong in [
            size(0.0, 5.0),
            size(f64::NAN, 5.0),
            size(5.0, f64::INFINITY),
        ] {
            assert!(calculate(&base, wrong, NOW).is_none());
        }
    }

    #[test]
    fn five_people_stand_in_the_middle_left_whether_they_speak_or_not() {
        let mut five = people(5);
        five[4]["muted"] = json!(true);
        five[4]["speaking"] = json!(false);
        for scale in [75, 100, 150] {
            let screen = area(-1920.0, 100.0, 1920.0, 1080.0);
            let shown = of(
                &json!({ "position": "center-left", "participants": five, "scale": scale }),
                screen,
            );
            assert_eq!(shown.visible_participants, 5);
            assert_eq!(shown.rect.x, screen.x + 24.0);
            assert!((shown.rect.y + shown.rect.height / 2.0 - 640.0).abs() <= 0.5);
        }
    }

    #[test]
    fn quick_actions_do_not_depend_on_anyone_speaking() {
        let quiet = merge(&person("a"), &json!({ "speaking": false }));
        let base = json!({
            "speakingOnly": true, "participants": [quiet],
            "voiceOverlayQuickActions": true, "voiceActionSession": "call-a",
        });
        let screen = size(1200.0, 800.0);
        let shown = of(&base, screen);
        assert_eq!((shown.visible_participants, shown.rect.height), (0, 64.0));
        assert!(shown.should_show);
        let with = |patch: Value| of(&merge(&base, &patch), screen).should_show;
        assert!(with(json!({ "voiceOverlayMaxParticipants": 0 })));
        assert!(with(json!({ "participants": [] })));
        assert!(!with(
            json!({ "participants": [], "voiceActionSession": null })
        ));
    }

    #[test]
    fn activity_has_an_empty_state_and_is_capped_by_the_room() {
        let cards: Vec<Value> = (0..5)
            .map(|n| json!({ "userId": n.to_string(), "label": "Friend", "gameName": "Game" }))
            .collect();
        let base = json!({
            "participants": [], "voiceOverlayMaxParticipants": 0,
            "voiceOverlayActivity": true, "activities": cards,
        });
        let screen = area(-500.0, 50.0, 500.0, 240.0);
        let shown = of(&base, screen);
        assert!(shown.should_show && (1..5).contains(&shown.activity_rows));
        inside(shown.rect, screen);
        assert_eq!(
            of(&merge(&base, &json!({ "activities": [] })), screen).activity_rows,
            1
        );
        assert!(!of(&merge(&base, &json!({ "enabled": false })), screen).should_show);
        assert!(!of(&base, size(500.0, 50.0)).should_show);
    }

    #[test]
    fn notifications_reserve_their_own_rows() {
        let base = json!({
            "participants": [], "voiceOverlayMaxParticipants": 0, "voiceOverlayNotifications": true,
            "notificationStatus": "ready", "notifications": mentions(3),
        });
        let screen = size(600.0, 400.0);
        let roomy = of(&base, screen);
        assert_eq!((roomy.notification_rows, roomy.rect.height), (3, 132.0));
        assert!(roomy.should_show);
        let short = of(&base, size(600.0, 120.0));
        assert!((1..3).contains(&short.notification_rows) && short.rect.height <= 120.0);
        let failed = json!({ "notificationStatus": "unavailable", "notifications": [] });
        assert_eq!(of(&merge(&base, &failed), screen).notification_rows, 1);
        assert!(!of(&json!({ "participants": [] }), screen).should_show);
    }

    #[test]
    fn the_chat_is_bounded_to_the_rows_that_fit() {
        let base = json!({
            "participants": [], "voiceOverlayMaxParticipants": 0,
            "voiceOverlayChat": true, "chatStatus": "ready", "chatMessages": messages(5),
        });
        let roomy = of(&base, size(600.0, 800.0));
        assert_eq!((roomy.chat_rows, roomy.rect.height), (5, 396.0));
        let short = of(&base, size(600.0, 200.0));
        assert_eq!(short.chat_rows, 1);
        assert!(short.rect.height <= 200.0);
        let none = of(&base, size(600.0, 100.0));
        assert_eq!((none.chat_rows, none.should_show), (0, false));
    }

    #[test]
    fn all_panels_together_stay_inside() {
        let screen = area(-800.0, 0.0, 600.0, 500.0);
        let shown = of(
            &json!({
                "voiceOverlayChat": true, "chatStatus": "ready", "chatMessages": messages(5),
                "voiceOverlayNotifications": true, "notificationStatus": "ready", "notifications": mentions(3),
                "voiceOverlayActivity": true, "activities": [{ "userId": "f", "label": "F", "gameName": "G" }],
                "voiceOverlayQuickActions": true, "voiceActionSession": "call-a",
            }),
            screen,
        );
        assert!((1..5).contains(&shown.chat_rows));
        assert!(shown.notification_rows > 0 && shown.activity_rows > 0);
        inside(shown.rect, screen);
    }

    #[test]
    fn optional_panels_leave_a_game_call_its_five_rows() {
        let shown = of(
            &json!({
                "voiceOverlayMode": "game", "position": "center-left", "participants": people(5),
                "voiceOverlayVideo": true, "voiceOverlayChat": true, "chatStatus": "ready",
                "chatMessages": messages(5), "voiceOverlayActivity": true, "activities": [],
                "voiceOverlayNotifications": true, "notificationStatus": "ready", "notifications": [],
            }),
            size(1280.0, 720.0),
        );
        assert_eq!(shown.visible_participants, 5);
        assert!(shown.rect.height <= 672.0);
    }

    #[test]
    fn a_welcome_takes_a_row_but_is_never_the_only_reason_to_show() {
        let base = json!({
            "voiceOverlayQuickActions": true, "voiceActionSession": "call", "participants": people(1),
        });
        let screen = size(900.0, 700.0);
        let welcome = merge(&base, &json!({ "voiceOverlayWelcome": true }));
        let shown = of(&welcome, screen);
        assert_eq!(shown.welcome_height, 32.0);
        assert_eq!(shown.rect.height, of(&base, screen).rect.height + 32.0);
        let alone = json!({ "participants": [], "voiceOverlayQuickActions": false });
        assert!(!of(&merge(&welcome, &alone), screen).should_show);
        let tiny = of(&welcome, size(900.0, 115.0));
        assert!(tiny.welcome_height == 0.0 && tiny.should_show && tiny.rect.height <= 115.0);
    }

    #[test]
    fn going_live_is_suggested_only_over_an_eligible_game() {
        let base = json!({
            "voiceOverlayMode": "game", "voiceOverlayGoLive": true, "goLiveEligible": true,
            "goLiveSession": "room", "voiceOverlayWelcome": true, "participants": people(1),
        });
        let screen = size(900.0, 700.0);
        let shown = of(&base, screen);
        assert_eq!((shown.go_live_height, shown.welcome_height), (64.0, 32.0));
        let height = |patch: Value| of(&merge(&base, &patch), screen).go_live_height;
        assert_eq!(height(json!({ "goLiveEligible": false })), 0.0);
        assert_eq!(height(json!({ "voiceOverlayMode": "desktop" })), 0.0);
        assert_eq!(of(&base, size(900.0, 180.0)).go_live_height, 0.0);
        assert!(!of(&merge(&base, &json!({ "participants": [] })), screen).should_show);
    }

    #[test]
    fn media_alone_is_enough_when_there_is_room_for_it() {
        let base = json!({ "participants": [], "voiceOverlayVideo": true });
        for screen in [
            size(1200.0, 800.0),
            area(-300.0, 10.0, 280.0, 220.0),
            size(50.0, 80.0),
        ] {
            let shown = of(&base, screen);
            assert!(shown.media_height <= 320.0);
            assert_eq!(shown.should_show, shown.media_height > 0.0);
            inside(shown.rect, screen);
        }
    }

    #[test]
    fn game_notices_use_only_spare_room() {
        let notices: Vec<Value> = (0..3).map(|n| notice("game_activity", n)).collect();
        let on = json!({ "voiceOverlayGameActivityNotifications": true, "gameActivityNotices": notices });
        let base = json!({ "participants": people(5), "voiceOverlayMode": "game", "voiceOverlayVideo": true });
        for height in [140.0, 300.0, 500.0, 720.0, 1080.0] {
            let screen = size(1280.0, height);
            let (before, after) = (of(&base, screen), of(&merge(&base, &on), screen));
            assert_eq!(after.visible_participants, before.visible_participants);
            assert_eq!(after.media_height, before.media_height);
            assert!(after.notice_rows <= 3);
            inside(after.rect, screen);
        }
        let alone = of(
            &merge(&on, &json!({ "participants": [] })),
            size(600.0, 500.0),
        );
        assert_eq!((alone.notice_rows, alone.should_show), (3, true));
    }

    #[test]
    fn a_saved_place_follows_a_resized_game() {
        let widget = size(200.0, 100.0);
        let game = area(-1000.0, 0.0, 800.0, 600.0);
        let point = normalize((-700.0, 250.0), widget, game);
        assert_eq!(point, (0.5, 0.5));
        assert_eq!(
            restore(point, widget, area(100.0, 200.0, 400.0, 300.0)),
            (200.0, 300.0)
        );
        assert_eq!(
            normalize((10.0, 10.0), widget, size(100.0, 50.0)),
            (0.0, 0.0)
        );
    }

    #[test]
    fn dragging_stays_inside_the_game() {
        let game = area(-1200.0, -100.0, 800.0, 600.0);
        let widget = size(200.0, 100.0);
        assert_eq!(constrain((500.0, -200.0), widget, game), (-600.0, -100.0));
        assert_eq!(constrain((-1000.0, 100.0), widget, game), (-1000.0, 100.0));
        assert_eq!(
            constrain((500.0, 500.0), size(900.0, 700.0), game),
            (-1200.0, -100.0)
        );
    }
}
