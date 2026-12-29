//! Port of electron/voice-overlay-window.test.ts: the windows are records,
//! the clock and the pointer are numbers.
use std::collections::BTreeMap;

use super::super::contract::tests::{merge, notice, person, raw, snapshot};
use super::*;
use crate::files::test_dir;

const AREA: Rect = region(-1000.0, 0.0, (900.0, 700.0));
const GAME: &str = "game:12345678-1234-4234-8234-123456789abc";
const OTHER: &str = "game:87654321-1234-4234-8234-123456789abc";

#[derive(Default)]
struct Screen {
    visible: bool,
    focused: usize,
    rect: Option<Rect>,
    regions: Vec<Rect>,
    pages: Vec<Value>,
}

struct Rig {
    hud: Hud,
    layout: Arc<Layout>,
    env: Env,
    windows: BTreeMap<u32, (Id, Screen)>,
    closed: Vec<Id>,
    main: Vec<(&'static str, Value)>,
    focused_main: usize,
    media: Vec<bool>,
    through: bool,
    /// Pages listen as soon as their window is open.
    loads: bool,
    file: std::path::PathBuf,
}

impl Rig {
    fn new(name: &str) -> Self {
        let file = test_dir(&format!("hud-{name}")).join("layout.json");
        let layout = Arc::new(Layout::new(file.clone()));
        Self {
            hud: Hud::new(Arc::clone(&layout)),
            layout,
            env: Env {
                now: 1000,
                work_area: region(0.0, 0.0, (1200.0, 800.0)),
                cursor: None,
            },
            windows: BTreeMap::new(),
            closed: Vec::new(),
            main: Vec::new(),
            focused_main: 0,
            media: Vec::new(),
            through: true,
            loads: true,
            file,
        }
    }

    fn run<T>(&mut self, act: impl FnOnce(&mut Hud, &Env) -> T) -> T {
        let env = self.env;
        let result = act(&mut self.hud, &env);
        self.settle();
        result
    }

    fn settle(&mut self) {
        loop {
            let effects = self.hud.take_effects();
            if effects.is_empty() {
                return;
            }
            for effect in effects {
                self.apply(effect);
            }
        }
    }

    fn at(&mut self, id: Id) -> &mut Screen {
        let (_, screen) = self
            .windows
            .get_mut(&id.generation)
            .expect("an open window");
        screen
    }

    fn apply(&mut self, effect: Effect) {
        match effect {
            Effect::Open { id, rect, regions } => {
                let screen = Screen {
                    rect: Some(rect),
                    regions,
                    ..Screen::default()
                };
                assert!(self.windows.insert(id.generation, (id, screen)).is_none());
                if self.loads {
                    let env = self.env;
                    self.hud.ready(&env, id);
                }
            }
            Effect::Close(id) => {
                assert!(self.windows.remove(&id.generation).is_some());
                self.closed.push(id);
            }
            Effect::Place(id, rect) => self.at(id).rect = Some(rect),
            Effect::Shape(id, regions) => self.at(id).regions = regions,
            Effect::Show(id) => self.at(id).visible = true,
            Effect::ShowFocused(id) => {
                let window = self.at(id);
                window.visible = true;
                window.focused += 1;
            }
            Effect::Hide(id) => self.at(id).visible = false,
            Effect::ClickThrough(_, through) => self.through = through,
            Effect::Page(id, page) => self.at(id).pages.push(page),
            Effect::Main(channel, value) => self.main.push((channel, value)),
            Effect::FocusMain => self.focused_main += 1,
            Effect::Media { revoke } => self.media.push(revoke),
        }
    }

    fn show(&mut self, patch: &Value) {
        self.show_in(patch, Some(AREA), None);
    }

    fn show_in(&mut self, patch: &Value, area: Option<Rect>, context: Option<&str>) {
        let next = snapshot(patch);
        self.run(|hud, env| hud.update(env, next, area, context));
    }

    fn toggle(&mut self) {
        self.run(Hud::toggle_lock);
    }

    fn drag(&mut self, x: f64, y: f64) {
        let id = self.id(Surface::Hud);
        let rect = self.rect(Surface::Hud);
        self.at(id).rect = Some(Rect { x, y, ..rect });
        self.run(|hud, env| hud.moved(env, id, (x, y)));
    }

    fn id(&self, surface: Surface) -> Id {
        let mut found = self
            .windows
            .values()
            .filter(|(id, _)| id.surface == surface);
        found.next_back().expect("a window").0
    }

    fn has(&self, surface: Surface) -> bool {
        self.windows.values().any(|(id, _)| id.surface == surface)
    }

    fn get(&self, surface: Surface) -> &Screen {
        &self.windows[&self.id(surface).generation].1
    }

    fn seen(&self, surface: Surface) -> bool {
        self.has(surface) && self.get(surface).visible
    }

    fn rect(&self, surface: Surface) -> Rect {
        self.get(surface).rect.expect("a place")
    }

    fn last(&self, surface: Surface) -> &Value {
        self.get(surface).pages.last().expect("a page")
    }

    /// The pointer inside a window, after the click gap.
    fn point(&mut self, surface: Surface, x: f64, y: f64) {
        let rect = self.rect(surface);
        self.env.cursor = Some((rect.x + x, rect.y + y));
        self.env.now += CLICK_GAP + 1;
    }

    fn after(&mut self, milliseconds: i64) {
        self.env.now += milliseconds;
        if self
            .hud
            .next_deadline()
            .is_some_and(|at| at <= self.env.now)
        {
            self.run(Hud::tick);
        }
    }

    fn click(
        &mut self,
        surface: Surface,
        value: &Value,
        act: fn(&mut Hud, &Env, Id, &Value) -> bool,
    ) -> bool {
        let id = self.id(surface);
        self.run(|hud, env| act(hud, env, id, value))
    }

    fn compose(&mut self, session: &str) -> bool {
        self.point(Surface::Chat, 8.0, 10.0);
        self.click(Surface::Chat, &json!(session), Hud::open_composer)
    }

    fn send(&mut self, id: Id, request: &str, text: &str) -> oneshot::Receiver<&'static str> {
        let session = self.hud.composing.clone().unwrap_or_default();
        let raw = json!({ "session": session, "requestId": request, "text": text });
        self.run(|hud, env| hud.send_chat(env, id, &raw))
    }

    fn resolve(&mut self, session: &str, request: &str, result: &str) -> bool {
        let raw = json!({ "session": session, "requestId": request, "result": result });
        self.run(|hud, env| hud.resolve_chat(env, &raw))
    }
}

fn with(base: &Value, patch: Value) -> Value {
    merge(base, &patch)
}

/// One person talking in a game.
fn voice() -> Value {
    json!({ "voiceOverlayMode": "game", "participants": [person("one")], "position": "top-left" })
}

fn quick() -> Value {
    with(
        &voice(),
        json!({
            "voiceOverlayQuickActions": true, "voiceOverlayClickableActions": true,
            "voiceActionSession": "session-a",
        }),
    )
}

/// Notifications and chat with their buttons, and nobody in the call.
fn panels() -> Value {
    let row = |n: u32, category: &str| json!({ "id": format!("n-{n}"), "category": category });
    with(
        &voice(),
        json!({
            "participants": [], "voiceOverlayMaxParticipants": 0,
            "voiceOverlayNotifications": true, "notificationStatus": "ready",
            "notifications": [row(0, "mention"), row(1, "reply"), row(2, "friend_request")],
            "voiceOverlayNotificationActions": true, "notificationActionSession": "inbox",
            "voiceOverlayChat": true, "chatStatus": "ready", "voiceOverlayChatActions": true,
            "chatMessages": [{ "id": "m", "author": "Ada", "text": "private" }],
            "chatActionSession": "chat",
        }),
    )
}

fn composing(session: &str) -> Value {
    with(
        &panels(),
        json!({
            "voiceOverlayChatCompose": true, "chatComposeSession": session,
            "chatComposeLabel": "general",
        }),
    )
}

fn replying() -> Value {
    with(
        &panels(),
        json!({
            "notificationReplySession": "reply", "notificationReplyIds": ["n-0", "n-1"],
        }),
    )
}

fn off() -> Value {
    with(&voice(), json!({ "enabled": false }))
}

fn answer(mut receiver: oneshot::Receiver<&'static str>) -> &'static str {
    receiver.try_recv().expect("an answer")
}

#[test]
fn the_shortcut_unlocks_only_what_is_seen_and_keeps_the_place_for_that_game() {
    let mut rig = Rig::new("lock");
    rig.toggle();
    assert!(rig.windows.is_empty());
    rig.show_in(&voice(), Some(AREA), Some(GAME));
    assert!(rig.through && rig.seen(Surface::Hud));
    assert_eq!(rig.hud.drag_area(), None);
    rig.toggle();
    assert!(!rig.through);
    assert_eq!(rig.last(Surface::Hud)["unlocked"], true);
    assert_eq!(rig.hud.drag_area(), Some(AREA));
    rig.drag(-900.0, 100.0);
    rig.toggle();
    assert!(rig.through);
    let saved = rig.layout.get(GAME).expect("a place");
    assert!(saved.x > 0.0 && saved.x < 1.0 && saved.y > 0.0 && saved.y < 1.0);

    // A pinned overlay stays where it is.
    rig.show(&with(&voice(), json!({ "voiceOverlayPinned": true })));
    rig.toggle();
    assert!(rig.through);
    let rect = rig.rect(Surface::Hud);
    assert_eq!((rect.x.round(), rect.y.round()), (-900.0, 100.0));

    // The next window starts there; another game does not.
    rig.run(Hud::close);
    rig.show_in(&voice(), Some(AREA), Some(GAME));
    let rect = rig.rect(Surface::Hud);
    assert_eq!((rect.x.round(), rect.y.round()), (-900.0, 100.0));
    rig.show_in(&voice(), Some(AREA), Some(OTHER));
    assert_ne!(rig.rect(Surface::Hud), rect);
}

#[test]
fn a_place_that_cannot_be_saved_is_said_and_not_forgotten() {
    let mut rig = Rig::new("save");
    rig.show_in(&voice(), Some(AREA), Some(GAME));
    // A folder in the file's place refuses every write.
    std::fs::create_dir(&rig.file).expect("a folder");
    rig.toggle();
    rig.toggle();
    assert_eq!(rig.last(Surface::Hud)["layoutSaveFailed"], true);
    rig.toggle();
    rig.show_in(&voice(), Some(AREA), Some(OTHER));
    assert_eq!(rig.last(Surface::Hud)["layoutSaveFailed"], true);
    let before = rig.rect(Surface::Hud);
    assert!(!rig.run(Hud::reset_layout));
    assert_eq!(rig.rect(Surface::Hud), before);
    std::fs::remove_dir(&rig.file).expect("removed");
    assert!(rig.run(Hud::reset_layout));
    assert_eq!(rig.last(Surface::Hud)["layoutSaveFailed"], false);
    assert_eq!(rig.last(Surface::Hud)["position"], "center-left");
    assert!(rig.through && rig.layout.get(GAME).is_none());
}

#[test]
fn a_moved_game_a_hidden_overlay_and_another_corner_lock_it() {
    let mut rig = Rig::new("relock");
    rig.show_in(&voice(), Some(AREA), Some(GAME));
    rig.toggle();
    rig.show_in(&voice(), Some(region(-900.0, 0.0, (900.0, 700.0))), None);
    assert!(rig.through);
    rig.toggle();
    assert!(!rig.through);
    rig.show(&off());
    assert!(rig.through && !rig.seen(Surface::Hud));
    rig.toggle();
    assert!(rig.through);
    rig.show(&voice());
    assert!(rig.layout.get(GAME).is_some());
    rig.show(&with(&voice(), json!({ "position": "bottom-right" })));
    assert!(rig.layout.get(GAME).is_none());
    let rect = rig.rect(Surface::Hud);
    assert!(rect.x + rect.width > AREA.x + AREA.width - 100.0);
}

#[test]
fn the_voice_buttons_work_only_where_the_pointer_is() {
    let mut rig = Rig::new("voice");
    rig.show(&quick());
    assert!(rig.seen(Surface::Actions));
    let round = (40.0, 40.0);
    let shape = vec![region(0.0, 0.0, round), region(48.0, 0.0, round)];
    assert_eq!(rig.get(Surface::Actions).regions, shape);
    let page = rig.last(Surface::Actions);
    assert!(page["participants"].as_array().is_some_and(Vec::is_empty));
    let press = |rig: &mut Rig, surface, action: &str, session: &str| {
        let id = rig.id(surface);
        let (action, session) = (json!(action), json!(session));
        rig.run(|hud, env| hud.voice_action(env, id, &action, &session))
    };
    let mute = "toggle-mute";
    assert!(
        !press(&mut rig, Surface::Actions, mute, "session-a"),
        "no pointer"
    );
    rig.point(Surface::Actions, 6.0, 8.0);
    assert!(rig.through, "the overlay itself lets every click through");
    assert!(!press(&mut rig, Surface::Hud, mute, "session-a"));
    assert!(!press(
        &mut rig,
        Surface::Actions,
        "toggle-deafen",
        "session-a"
    ));
    assert!(!press(&mut rig, Surface::Actions, mute, "stale"));
    assert!(press(&mut rig, Surface::Actions, mute, "session-a"));
    assert!(
        !press(&mut rig, Surface::Actions, mute, "session-a"),
        "a double click"
    );
    let sent = (
        "overlay-voice-action",
        json!({ "action": mute, "session": "session-a" }),
    );
    assert_eq!(rig.main, [sent]);
    rig.point(Surface::Actions, 44.0, 8.0);
    assert!(
        !press(&mut rig, Surface::Actions, mute, "session-a"),
        "the gap"
    );

    // Not clickable: only while unlocked, and then also from the overlay.
    rig.show(&with(
        &quick(),
        json!({ "voiceOverlayClickableActions": false }),
    ));
    assert!(!rig.seen(Surface::Actions));
    rig.point(Surface::Actions, 6.0, 8.0);
    assert!(!press(&mut rig, Surface::Actions, mute, "session-a"));
    rig.toggle();
    assert!(rig.seen(Surface::Actions));
    assert!(press(&mut rig, Surface::Hud, mute, "session-a"));
    rig.point(Surface::Actions, 6.0, 8.0);
    rig.show(&with(
        &quick(),
        json!({ "voiceActionSession": "session-b" }),
    ));
    assert!(!press(&mut rig, Surface::Actions, mute, "session-a"));
}

#[test]
fn a_failed_button_window_is_tried_again_only_after_its_feature_was_off() {
    for (surface, flag, session, warning) in [
        (
            Surface::Actions,
            "voiceOverlayQuickActions",
            "voiceActionSession",
            "quickActionsUnavailable",
        ),
        (
            Surface::Notifications,
            "voiceOverlayNotificationActions",
            "notificationActionSession",
            "notificationActionsUnavailable",
        ),
        (
            Surface::Chat,
            "voiceOverlayChatActions",
            "chatActionSession",
            "",
        ),
    ] {
        let mut rig = Rig::new(&format!("failed-{}", surface.name()));
        let all = with(&panels(), quick());
        let all = with(&all, json!({ "participants": [] }));
        rig.show(&all);
        let failed = rig.id(surface);
        rig.run(|hud, env| hud.failed(env, failed));
        assert_eq!(rig.closed, [failed]);
        if !warning.is_empty() {
            assert_eq!(rig.last(Surface::Hud)[warning], true);
        }
        rig.show(&all);
        assert!(!rig.has(surface), "{surface:?}");
        rig.show(&with(&all, json!({ flag: false, session: null })));
        rig.show(&all);
        assert!(rig.seen(surface), "{surface:?}");
        assert_ne!(rig.id(surface), failed);
        // Another document in the window is a failure too.
        let reloaded = rig.id(surface);
        rig.run(|hud, env| hud.reloaded(env, reloaded));
        assert!(!rig.has(surface), "{surface:?}");
        // News of the first window means nothing now.
        rig.show(&off());
        rig.show(&all);
        rig.run(|hud, env| hud.failed(env, failed));
        assert!(rig.seen(surface), "{surface:?}");
    }
}

#[test]
fn button_pages_learn_nothing_but_their_session() {
    let mut rig = Rig::new("private");
    rig.show(&panels());
    let hud = rig.rect(Surface::Hud);
    assert_eq!(
        rig.last(Surface::Hud)["notifications"]
            .as_array()
            .map(Vec::len),
        Some(3)
    );
    let inbox = rig.last(Surface::Notifications);
    assert_eq!(inbox["notificationActionSession"], "inbox");
    assert!(inbox.get("notifications").is_none() && inbox.get("chatActionSession").is_none());
    assert_eq!(
        rig.get(Surface::Notifications).regions,
        [region(0.0, 0.0, BUTTON)]
    );
    let chat = rig.last(Surface::Chat);
    assert_eq!(chat["chatActionSession"], "chat");
    assert_eq!(chat["chatMessages"], json!([]));
    assert!(chat.get("notificationActionSession").is_none());
    let rect = rig.rect(Surface::Chat);
    assert_eq!((rect.x, rect.y), (hud.x + hud.width - 96.0, hud.y + 8.0));

    rig.show(&with(
        &panels(),
        json!({ "voiceOverlayChatActions": false, "chatActionSession": null }),
    ));
    assert!(!rig.seen(Surface::Chat));
    let bare = rig.last(Surface::Chat);
    assert!(bare.get("chatActionSession").is_none() && bare["enabled"] == false);
    rig.show(&panels());
    assert!(rig.seen(Surface::Chat));
}

type Click = fn(&mut Hud, &Env, Id, &Value) -> bool;
type Confirm = fn(&mut Hud, &Env, &Value) -> bool;

#[test]
fn a_click_brings_the_app_forward_once_and_only_when_it_agrees_in_time() {
    let request = json!({ "session": "reply", "notificationId": "n-0" });
    let cases: [(Surface, f64, Value, Click, Confirm, Value); 3] = [
        (
            Surface::Notifications,
            10.0,
            json!("inbox"),
            Hud::open_inbox,
            Hud::confirm_inbox,
            json!({ "notificationActionSession": "next" }),
        ),
        (
            Surface::Notifications,
            31.0,
            request,
            Hud::prepare_reply,
            Hud::confirm_reply,
            json!({ "notificationReplySession": "next" }),
        ),
        (
            Surface::Chat,
            10.0,
            json!("chat"),
            Hud::open_chat,
            Hud::confirm_chat,
            json!({ "chatActionSession": "next" }),
        ),
    ];
    for (number, (surface, y, value, click, confirm, next)) in cases.into_iter().enumerate() {
        let mut rig = Rig::new(&format!("click-{number}"));
        let other = if surface == Surface::Chat {
            Surface::Notifications
        } else {
            Surface::Chat
        };
        rig.show(&replying());
        rig.point(surface, 88.0, y);
        assert!(!rig.click(surface, &value, click), "outside its edge");
        rig.point(surface, 5.0, y);
        assert!(!rig.click(other, &value, click), "another window");
        assert!(!rig.click(surface, &json!("stale"), click));
        assert!(!rig.run(|hud, env| confirm(hud, env, &value)), "no click");
        assert!(rig.click(surface, &value, click));
        assert!(!rig.click(surface, &value, click), "a double click");
        assert!(!rig.run(|hud, env| confirm(hud, env, &json!("stale"))));
        assert!(!rig.run(|hud, env| confirm(hud, env, &value)), "used up");
        rig.point(surface, 5.0, y);
        assert!(rig.click(surface, &value, click));
        assert!(rig.run(|hud, env| confirm(hud, env, &value)));
        assert!(!rig.run(|hud, env| confirm(hud, env, &value)));
        assert_eq!(rig.focused_main, 1);

        rig.point(surface, 5.0, y);
        assert!(rig.click(surface, &value, click));
        rig.after(CLICK_LIFE + 1);
        assert!(!rig.run(|hud, env| confirm(hud, env, &value)), "too late");
        rig.point(surface, 5.0, y);
        assert!(rig.click(surface, &value, click));
        rig.show(&with(&replying(), next));
        rig.show(&replying());
        assert!(
            !rig.run(|hud, env| confirm(hud, env, &value)),
            "a new session"
        );
        rig.point(surface, 5.0, y);
        assert!(rig.click(surface, &value, click));
        let window = rig.id(surface);
        rig.run(|hud, env| hud.failed(env, window));
        assert!(!rig.run(|hud, env| confirm(hud, env, &value)), "no window");
        assert_eq!(rig.focused_main, 1);
    }
}

#[test]
fn a_reply_button_answers_only_for_its_own_visible_row() {
    let mut rig = Rig::new("reply");
    let request = |id: &str| json!({ "session": "reply", "notificationId": id });
    rig.show(&replying());
    assert_eq!(rig.get(Surface::Notifications).regions.len(), 3);
    let page = rig.last(Surface::Notifications);
    assert_eq!(page["notificationReplyButtons"][0]["id"], "n-0");
    rig.point(Surface::Notifications, 5.0, 31.0);
    let mut extra = request("n-0");
    extra["url"] = json!("https://example.invalid");
    for bad in [extra, request("n-1"), request("n-2"), request("")] {
        assert!(
            !rig.click(Surface::Notifications, &bad, Hud::prepare_reply),
            "{bad}"
        );
    }
    rig.point(Surface::Notifications, 5.0, 63.0);
    assert!(rig.click(Surface::Notifications, &request("n-1"), Hud::prepare_reply));
    // A game too low for the second row.
    let low = Rect {
        height: 140.0,
        ..AREA
    };
    rig.show_in(&replying(), Some(low), None);
    rig.point(Surface::Notifications, 5.0, 63.0);
    assert!(!rig.click(Surface::Notifications, &request("n-1"), Hud::prepare_reply));
}

#[test]
fn the_composer_takes_the_focus_once_and_gets_only_its_channel() {
    let mut rig = Rig::new("composer");
    rig.show(&composing("one"));
    let buttons = [region(0.0, 0.0, BUTTON), region(96.0, 0.0, BUTTON)];
    assert_eq!(rig.get(Surface::Chat).regions, buttons);
    assert_eq!(rig.rect(Surface::Chat).width, 184.0);
    assert!(rig.last(Surface::Chat).get("chatComposeLabel").is_none());
    rig.point(Surface::Chat, 88.0, 10.0);
    assert!(!rig.click(Surface::Chat, &json!("one"), Hud::open_composer));
    assert!(!rig.compose("stale"));
    assert!(!rig.click(Surface::Notifications, &json!("one"), Hud::open_composer));
    assert!(rig.compose("one"));
    let window = rig.get(Surface::Composer);
    assert_eq!((window.visible, window.focused), (true, 1));
    let rect = rig.rect(Surface::Composer);
    assert_eq!((rect.width, rect.height), (360.0, 280.0));
    let page = rig.last(Surface::Composer);
    assert_eq!(page["chatComposeLabel"], "general");
    assert!(page.get("chatMessages").is_none() && page.get("chatActionSession").is_none());
    rig.show(&with(
        &composing("one"),
        json!({ "chatComposeLabel": "renamed" }),
    ));
    assert_eq!(rig.last(Surface::Composer)["chatComposeLabel"], "renamed");
    assert_eq!(rig.get(Surface::Composer).focused, 1);
    assert!(rig.compose("one"), "the open one comes forward");
    assert_eq!(rig.get(Surface::Composer).focused, 2);

    let small = Rect {
        width: 200.0,
        height: 200.0,
        ..AREA
    };
    rig.run(Hud::close);
    rig.show_in(&composing("two"), Some(small), None);
    if rig.seen(Surface::Chat) {
        assert!(rig.compose("two"));
        assert_eq!(rig.rect(Surface::Composer), small);
    }
}

#[test]
fn a_message_goes_to_the_app_once_and_gets_one_answer() {
    let mut rig = Rig::new("send");
    rig.show(&composing("one"));
    assert!(rig.compose("one"));
    let id = rig.id(Surface::Composer);
    let other = rig.id(Surface::Notifications);
    assert_eq!(answer(rig.send(other, "a", "hello")), "unavailable");
    let long = "x".repeat(2001);
    for text in ["bad\u{1}text", "c1\u{85}", "a\rb", " \n ", "", &long] {
        assert_eq!(answer(rig.send(id, "bad", text)), "failed", "{text:?}");
    }
    let wrong = json!({ "session": "two", "requestId": "a", "text": "hello" });
    assert_eq!(
        answer(rig.run(|hud, env| hud.send_chat(env, id, &wrong))),
        "failed"
    );
    let extra = json!({ "session": "one", "requestId": "a", "text": "hello", "to": "x" });
    assert_eq!(
        answer(rig.run(|hud, env| hud.send_chat(env, id, &extra))),
        "failed"
    );

    let sent = rig.send(id, "a", "hello\tthere\n");
    let expected = json!({ "session": "one", "requestId": "a", "text": "hello\tthere\n" });
    assert_eq!(rig.main.last(), Some(&("overlay-chat-send", expected)));
    assert_eq!(answer(rig.send(id, "b", "another")), "unavailable");
    assert!(!rig.resolve("one", "b", "sent"));
    assert!(!rig.resolve("two", "a", "sent"));
    assert!(!rig.resolve("one", "a", "perhaps"));
    assert!(rig.resolve("one", "a", "sent"));
    assert_eq!(answer(sent), "sent");
    assert!(!rig.resolve("one", "a", "sent"));
    assert_eq!(answer(rig.send(id, "a", "again")), "unavailable");

    let sent = rig.send(id, "slow", "wait");
    rig.after(SEND_LIMIT);
    assert_eq!(answer(sent), "failed");
    assert_eq!(answer(rig.send(id, "slow", "again")), "unavailable");
}

#[test]
fn a_composer_forgets_requests_only_with_its_session() {
    let mut rig = Rig::new("ledger");
    rig.show(&composing("one"));
    assert!(rig.compose("one"));
    let id = rig.id(Surface::Composer);
    for number in 0..MAX_SENDS {
        let sent = rig.send(id, &format!("r{number}"), "text");
        assert!(rig.resolve("one", &format!("r{number}"), "sent"));
        assert_eq!(answer(sent), "sent");
    }
    assert_eq!(answer(rig.send(id, "more", "text")), "unavailable");
    let chat = rig.id(Surface::Chat);
    assert!(!rig.run(|hud, _| hud.close_chat(chat, &json!("one"))));
    assert!(!rig.run(|hud, _| hud.close_chat(id, &json!("two"))));
    assert!(rig.run(|hud, _| hud.close_chat(id, &json!("one"))));
    let closed = ("overlay-chat-composer-closed", json!({ "session": "one" }));
    assert_eq!(rig.main.last(), Some(&closed));
    assert!(!rig.has(Surface::Composer));
    assert_eq!(answer(rig.send(id, "late", "text")), "unavailable");
    assert!(!rig.compose("one"), "a closed session does not open again");
    rig.show(&composing("two"));
    assert!(rig.compose("two"));
}

#[test]
fn whatever_ends_the_composer_answers_the_message_that_waits() {
    for reason in [
        "reload",
        "crash",
        "chat window",
        "consent",
        "session",
        "off",
        "hidden",
    ] {
        let mut rig = Rig::new(&format!("ends-{}", reason.replace(' ', "-")));
        rig.show(&composing("one"));
        assert!(rig.compose("one"));
        let id = rig.id(Surface::Composer);
        let sent = rig.send(id, "a", "text");
        let chat = rig.id(Surface::Chat);
        match reason {
            "reload" => rig.run(|hud, env| hud.reloaded(env, id)),
            "crash" => rig.run(|hud, env| hud.failed(env, id)),
            "chat window" => rig.run(|hud, env| hud.failed(env, chat)),
            "consent" => rig.show(&panels()),
            "session" => rig.show(&composing("two")),
            "off" => rig.show(&off()),
            _ => rig.run(|hud, _| hud.hide_hud()),
        }
        assert_eq!(answer(sent), "unavailable", "{reason}");
        assert!(!rig.has(Surface::Composer), "{reason}");
        let closed = ("overlay-chat-composer-closed", json!({ "session": "one" }));
        assert!(rig.main.contains(&closed), "{reason}");
        if ["reload", "crash", "hidden"].contains(&reason) {
            rig.show(&composing("one"));
            assert!(!rig.compose("one"), "{reason}");
        }
    }
}

#[test]
fn compatibility_takes_every_button_away_and_late_pages_do_not_bring_them_back() {
    let mut rig = Rig::new("passive");
    let all = with(
        &with(&composing("one"), quick()),
        json!({ "participants": [] }),
    );
    let all = with(
        &all,
        json!({ "notificationReplySession": "reply", "notificationReplyIds": ["n-0"] }),
    );
    rig.show(&all);
    let request = json!({ "session": "reply", "notificationId": "n-0" });
    rig.point(Surface::Notifications, 5.0, 31.0);
    assert!(rig.click(Surface::Notifications, &request, Hud::prepare_reply));
    assert!(rig.compose("one"));
    let id = rig.id(Surface::Composer);
    let sent = rig.send(id, "a", "draft");
    rig.toggle();
    assert!(!rig.through);
    let passive = with(&all, json!({ "voiceOverlayCompatibility": true }));
    rig.show(&passive);
    assert_eq!(answer(sent), "unavailable");
    assert!(rig.through && rig.seen(Surface::Hud) && !rig.has(Surface::Composer));
    let buttons = [Surface::Actions, Surface::Notifications, Surface::Chat];
    for surface in buttons {
        let id = rig.id(surface);
        rig.run(|hud, env| hud.ready(env, id));
        assert!(!rig.seen(surface), "{surface:?}");
    }
    rig.toggle();
    assert!(rig.through);
    assert!(!rig.run(|hud, env| hud.confirm_reply(env, &request)));
    assert!(!rig.click(Surface::Chat, &json!("chat"), Hud::open_chat));
    assert!(!rig.compose("one"));
    assert_eq!(rig.focused_main, 0);
    rig.show(&all);
    assert!(rig.through, "not unlocked by itself");
    assert!(buttons.into_iter().all(|surface| rig.seen(surface)));
}

#[test]
fn nothing_is_seen_before_its_page_listens() {
    let mut rig = Rig::new("loading");
    rig.loads = false;
    rig.show(&quick());
    let hud = rig.id(Surface::Hud);
    assert!(!rig.seen(Surface::Hud) && !rig.has(Surface::Actions));
    assert_eq!(rig.hud.media_window(), None);
    rig.run(|hud_state, env| hud_state.reloaded(env, hud));
    rig.run(|hud_state, env| hud_state.ready(env, hud));
    assert!(rig.seen(Surface::Hud) && !rig.seen(Surface::Actions));
    assert_eq!(rig.hud.media_window(), Some((hud, true)));
    let actions = rig.id(Surface::Actions);
    rig.run(|hud_state, env| hud_state.ready(env, actions));
    assert!(rig.seen(Surface::Actions));
    // A new document of the overlay: no video until it listens again.
    rig.media.clear();
    rig.run(|hud_state, env| hud_state.reloaded(env, hud));
    assert_eq!(
        (rig.hud.media_window(), &rig.media[..]),
        (None, &[true][..])
    );
    let pages = rig.get(Surface::Hud).pages.len();
    rig.show(&quick());
    assert_eq!(rig.get(Surface::Hud).pages.len(), pages);
    rig.run(|hud_state, env| hud_state.ready(env, hud));
    assert!(rig.get(Surface::Hud).pages.len() > pages);

    // Turned off while it loads: it stays hidden.
    rig.run(Hud::close);
    rig.show(&voice());
    let hud = rig.id(Surface::Hud);
    rig.show(&off());
    rig.run(|hud_state, env| hud_state.ready(env, hud));
    assert!(!rig.seen(Surface::Hud));
}

#[test]
fn a_failed_overlay_waits_until_it_is_turned_off_and_on() {
    let mut rig = Rig::new("hud-failed");
    rig.show(&quick());
    let first = rig.id(Surface::Hud);
    rig.run(|hud, env| hud.failed(env, first));
    assert!(rig.windows.is_empty());
    rig.show(&quick());
    assert!(rig.windows.is_empty());
    rig.show(&off());
    rig.show(&quick());
    assert!(rig.seen(Surface::Hud) && rig.seen(Surface::Actions));
    let second = rig.id(Surface::Hud);
    rig.run(|hud, env| hud.failed(env, first));
    rig.run(|hud, env| hud.reloaded(env, first));
    assert_eq!(rig.id(Surface::Hud), second);
    assert!(rig.seen(Surface::Hud));
}

#[test]
fn the_panels_do_not_need_a_call_and_keep_their_row_limits() {
    let mut rig = Rig::new("rows");
    let cards: Vec<_> = (0..5)
        .map(|n| json!({ "userId": format!("f{n}"), "label": "Friend", "gameName": "Game" }))
        .collect();
    let activity = with(
        &voice(),
        json!({ "participants": [], "voiceOverlayMaxParticipants": 0,
            "voiceOverlayActivity": true, "activities": cards }),
    );
    let low = Rect {
        height: 220.0,
        ..AREA
    };
    rig.show_in(&activity, Some(low), None);
    assert!(rig.seen(Surface::Hud));
    let rows = |rig: &Rig| {
        rig.last(Surface::Hud)["activities"]
            .as_array()
            .map_or(0, Vec::len)
    };
    let shown = rows(&rig);
    assert!(shown > 0 && shown < 5);
    rig.toggle();
    assert_eq!(rows(&rig), shown);
    rig.toggle();
    assert_eq!(rows(&rig), shown);
}

#[test]
fn the_welcome_comes_once_each_time_the_overlay_appears() {
    let mut rig = Rig::new("welcome");
    let welcome = with(&voice(), json!({ "voiceOverlayWelcome": true }));
    let id = |rig: &Rig| rig.last(Surface::Hud)["welcome"]["id"].as_u64();
    rig.show_in(&welcome, Some(AREA), Some(GAME));
    let first = id(&rig).expect("a welcome");
    let ends = &rig.last(Surface::Hud)["welcome"]["expiresAt"];
    assert_eq!(*ends, rig.env.now + 5000);
    rig.show_in(&welcome, Some(AREA), Some(GAME));
    assert_eq!(id(&rig), Some(first));
    rig.after(5001);
    assert_eq!(id(&rig), None, "it goes without a new snapshot");
    rig.show_in(&welcome, Some(AREA), Some(GAME));
    assert_eq!(id(&rig), None);
    rig.show(&off());
    rig.show_in(&welcome, Some(AREA), Some(GAME));
    let second = id(&rig).expect("another");
    assert!(second > first);
    rig.show_in(&welcome, Some(AREA), Some(OTHER));
    assert!(id(&rig) > Some(second));
    rig.show(&voice());
    assert_eq!(id(&rig), None);
    rig.show(&welcome);
    assert_eq!(id(&rig), None, "a setting is not an appearance");
}

#[test]
fn the_sharing_hint_belongs_to_one_room_and_one_appearance() {
    let mut rig = Rig::new("go-live");
    let hint = with(
        &voice(),
        json!({ "voiceOverlayGoLive": true, "goLiveEligible": true, "goLiveSession": "a" }),
    );
    let unready = with(&hint, json!({ "goLiveEligible": false }));
    let id = |rig: &Rig| rig.last(Surface::Hud)["goLive"]["id"].as_u64();
    rig.show_in(&unready, Some(AREA), Some(GAME));
    assert_eq!(id(&rig), None);
    rig.show(&hint);
    assert_eq!(id(&rig), None, "ready later is not an appearance");
    rig.show(&off());
    rig.show(&hint);
    let first = id(&rig).expect("a hint");
    rig.show(&hint);
    assert_eq!(id(&rig), Some(first));
    rig.show(&with(&hint, json!({ "goLiveSession": "b" })));
    assert_eq!(id(&rig), None);
    rig.show(&hint);
    assert_eq!(id(&rig), None);
    rig.show(&off());
    rig.show(&hint);
    assert!(id(&rig) > Some(first));
    rig.after(5001);
    assert_eq!(id(&rig), None);
    rig.run(Hud::close);
    rig.show_in(
        &with(&hint, json!({ "voiceOverlayMode": "desktop" })),
        None,
        Some(DESKTOP),
    );
    assert_eq!(id(&rig), None, "no game");
}

#[test]
fn game_notices_end_by_themselves_and_cleared_ones_stay_away() {
    let mut rig = Rig::new("notices");
    let entry = |number: u32, life: i64, now: i64| {
        let mut entry = notice("game_activity", number);
        entry["expiresAt"] = json!(now + life);
        entry
    };
    let showing = |entries: Vec<Value>, now: i64| {
        let patch = with(
            &voice(),
            json!({ "voiceOverlayGameActivityNotifications": true, "gameActivityNotices": entries }),
        );
        Snapshot::parse(&raw(&patch), now).expect("valid")
    };
    let count = |rig: &Rig| {
        rig.last(Surface::Hud)["gameActivityNotices"]
            .as_array()
            .map_or(0, Vec::len)
    };
    let now = rig.env.now;
    let both = showing(vec![entry(1, 6000, now), entry(2, 9000, now)], now);
    let show = |rig: &mut Rig, next: &Snapshot| {
        let next = next.clone();
        rig.run(|hud, env| hud.update(env, next, Some(AREA), Some(GAME)));
    };
    show(&mut rig, &both);
    let shown = count(&rig);
    assert!(shown > 0);
    rig.after(6000);
    assert_eq!(count(&rig), 1);
    rig.run(|hud, env| hud.clear_notices(env, &[]));
    assert_eq!(count(&rig), 0);
    show(&mut rig, &both);
    assert_eq!(count(&rig), 0, "a late snapshot");
    assert!(rig.seen(Surface::Hud));
}

#[test]
fn an_overlay_on_the_desktop_uses_the_primary_screen() {
    let mut rig = Rig::new("desktop");
    let desktop = with(
        &voice(),
        json!({ "voiceOverlayMode": "desktop", "position": "bottom-right" }),
    );
    rig.show_in(&desktop, None, Some(DESKTOP));
    let rect = rig.rect(Surface::Hud);
    assert!(rect.x > 600.0 && rect.x + rect.width <= 1200.0);
    assert!(rect.y > 300.0 && rect.y + rect.height <= 800.0);
    rig.toggle();
    assert_eq!(rig.hud.drag_area(), None, "it may go to another screen");
}

#[test]
fn a_label_names_one_window_and_nothing_else_does() {
    for surface in [
        Surface::Hud,
        Surface::Actions,
        Surface::Notifications,
        Surface::Chat,
        Surface::Composer,
    ] {
        let id = Id {
            surface,
            generation: 12,
        };
        assert_eq!(Id::parse(&id.to_string()), Some(id));
    }
    for label in [
        "main",
        "overlay",
        "overlay-hud",
        "overlay-hud-",
        "overlay-hud-01",
        "overlay-hud-+1",
        "overlay-other-1",
        "Overlay-hud-1",
        "overlay-hud-1-2",
        "overlay-hud--1",
    ] {
        assert_eq!(Id::parse(label), None, "{label}");
    }
}
