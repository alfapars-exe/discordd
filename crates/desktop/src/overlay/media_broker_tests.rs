//! Port of electron/overlay-media-broker.test.ts. Who may call what is
//! checked by the commands, see commands.rs.
use super::super::contract::tests::merge;
use super::super::hud::Surface;
use super::super::media_contract::tests::{
    ANSWER, OFFER, SESSION, answer, candidate_of, offer, sdp,
};
use super::*;

const fn page(generation: u32) -> Id {
    Id {
        surface: Surface::Hud,
        generation,
    }
}

struct Rig {
    broker: Broker,
    world: World,
    main: Vec<(&'static str, Value)>,
    overlay: Vec<(&'static str, Value)>,
}

impl Rig {
    fn new() -> Self {
        Self {
            broker: Broker::default(),
            world: World {
                now: 0,
                overlay: Some((page(1), true)),
                cameras: true,
                screens: true,
                enabled: true,
            },
            main: Vec::new(),
            overlay: Vec::new(),
        }
    }

    fn opened() -> Self {
        let mut rig = Self::new();
        assert!(rig.run(|b, w| b.set_ready(w, true)));
        assert!(rig.open(1));
        rig
    }

    fn run<T>(&mut self, act: impl FnOnce(&mut Broker, &World) -> T) -> T {
        let result = act(&mut self.broker, &self.world);
        for event in self.broker.take_events() {
            let list = match event.to {
                Side::Main => &mut self.main,
                Side::Overlay => &mut self.overlay,
            };
            list.push((event.channel, event.value));
        }
        result
    }

    fn open(&mut self, revision: i64) -> bool {
        self.run(|b, w| b.open(w, &scope(&json!({ "revision": revision }))))
    }

    fn send(&mut self, side: Side, raw: &Value) -> bool {
        self.run(|b, w| b.send(w, side, raw))
    }

    fn ready(&mut self) -> bool {
        self.run(|b, w| b.availability(w))["ready"] == true
    }

    fn ended(&self) -> bool {
        let ends = |list: &[(&str, Value)]| list.iter().any(|(_, value)| value["kind"] == "end");
        ends(&self.main) && ends(&self.overlay)
    }
}

fn scope(patch: &Value) -> Value {
    let base = json!({
        "session": SESSION, "revision": 1,
        "tiles": [{ "tileId": "camera-a", "kind": "camera", "label": "Camera" }],
    });
    merge(&base, patch)
}

fn seen(patch: &Value) -> Value {
    let base = json!({
        "session": SESSION, "revision": 1, "tileId": "camera-a",
        "visible": true, "width": 1920, "height": 1080, "fps": 60,
    });
    merge(&base, patch)
}

#[test]
fn a_lease_needs_a_ready_visible_overlay_and_the_setting() {
    let mut rig = Rig::new();
    assert!(!rig.open(1));
    assert!(rig.run(|b, w| b.set_ready(w, true)));
    rig.world.overlay = Some((page(1), false));
    assert!(!rig.open(1));
    rig.world.overlay = Some((page(1), true));
    rig.world.cameras = false;
    assert!(!rig.open(1));
    rig.world.cameras = true;
    assert!(rig.open(1));
    assert_eq!(rig.overlay, [("overlay-media-lease", scope(&json!({})))]);
    rig.world.overlay = None;
    assert!(!rig.run(|b, w| b.set_ready(w, true)));
}

#[test]
fn a_lease_says_nothing_more_than_it_may() {
    let tile = |id: &str, kind: &str| json!({ "tileId": id, "kind": kind });
    for patch in [
        json!({ "token": "secret" }),
        json!({ "tiles": [] }),
        json!({ "tiles": [tile("x", "audio")] }),
        json!({ "tiles": [merge(&tile("x", "camera"), &json!({ "label": "x".repeat(81) }))] }),
        json!({ "tiles": [tile("x", "camera"), tile("x", "screen")] }),
        json!({ "tiles": [tile("a", "camera"), tile("b", "camera"), tile("c", "camera")] }),
    ] {
        let mut rig = Rig::new();
        rig.run(|b, w| b.set_ready(w, true));
        assert!(!rig.run(|b, w| b.open(w, &scope(&patch))), "{patch}");
    }
}

#[test]
fn the_offer_goes_one_way_and_its_answer_back() {
    let mut rig = Rig::opened();
    assert!(!rig.send(Side::Overlay, &offer()));
    let other = json!({ "sources": [{ "mid": "0", "tileId": "other", "kind": "camera" }] });
    assert!(!rig.send(Side::Main, &merge(&offer(), &other)));
    assert!(rig.send(Side::Main, &offer()));
    assert!(!rig.send(Side::Main, &offer()));
    assert!(!rig.send(Side::Main, &answer()));
    let stranger = merge(&answer(), &json!({ "replyTo": SESSION }));
    assert!(!rig.send(Side::Overlay, &stranger));
    let video = merge(&answer(), &json!({ "sdp": sdp("recvonly", &["1"]) }));
    assert!(!rig.send(Side::Overlay, &video));
    assert!(rig.send(Side::Overlay, &answer()));
    assert_eq!(rig.main.last(), Some(&("overlay-media", answer())));
}

#[test]
fn early_candidates_wait_for_their_answer_and_all_are_counted() {
    let mut rig = Rig::opened();
    let (ours, theirs) = (candidate_of(OFFER), candidate_of(ANSWER));
    assert!(!rig.send(Side::Main, &ours));
    assert!(rig.send(Side::Main, &offer()));
    for _ in 0..MAX_EARLY {
        assert!(rig.send(Side::Overlay, &theirs));
    }
    assert!(!rig.send(Side::Overlay, &theirs));
    let before = rig.main.len();
    assert!(rig.send(Side::Overlay, &answer()));
    assert_eq!(rig.main.len() - before, MAX_EARLY + 1);
    assert!(!rig.send(Side::Overlay, &candidate_of(SESSION)));
    let mut other = ours.clone();
    other["candidate"]["sdpMid"] = json!("1");
    assert!(!rig.send(Side::Main, &other));
    for _ in 1..MAX_CANDIDATES {
        assert!(rig.send(Side::Main, &ours));
    }
    assert!(!rig.send(Side::Main, &ours));
}

#[test]
fn hiding_a_setting_and_a_lost_player_end_the_lease_on_both_sides() {
    let changes: [fn(&mut Rig); 5] = [
        |rig| rig.world.overlay = Some((page(1), false)),
        |rig| rig.world.overlay = None,
        |rig| rig.world.cameras = false,
        |rig| rig.world.enabled = false,
        |rig| assert!(rig.run(|b, w| b.set_ready(w, false))),
    ];
    for change in changes {
        let mut rig = Rig::opened();
        change(&mut rig);
        rig.run(Broker::refresh);
        assert!(rig.ended());
        assert!(!rig.send(Side::Main, &offer()));
    }
}

#[test]
fn another_page_or_a_revoke_needs_a_new_player_and_a_new_lease() {
    let swap: fn(&mut Rig) = |rig| rig.world.overlay = Some((page(2), true));
    for change in [swap, |rig| rig.run(Broker::revoke)] {
        let mut rig = Rig::opened();
        let first = rig.run(|b, w| b.availability(w));
        change(&mut rig);
        rig.run(Broker::refresh);
        assert!(!rig.send(Side::Overlay, &answer()) && !rig.open(2) && !rig.ready());
        let next = rig.run(|b, w| b.availability(w));
        assert_ne!(first["windowGeneration"], next["windowGeneration"]);
        assert!(rig.main.contains(&("overlay-media-availability", next)));
        rig.run(|b, w| b.set_ready(w, true));
        assert!(rig.open(2));
    }
}

#[test]
fn hiding_keeps_the_player_but_not_the_lease() {
    let mut rig = Rig::opened();
    rig.world.overlay = Some((page(1), false));
    rig.run(Broker::refresh);
    assert!(!rig.ready() && !rig.send(Side::Main, &offer()));
    rig.world.overlay = Some((page(1), true));
    rig.run(Broker::refresh);
    assert!(rig.ready() && rig.open(2));
}

#[test]
fn a_revision_is_used_once_and_a_newer_one_replaces_it() {
    let mut rig = Rig::opened();
    assert!(!rig.open(1));
    assert!(rig.open(2));
    assert!(rig.ended());
    assert!(!rig.send(Side::Main, &offer()));
    for revision in 3..=10 {
        assert!(rig.open(revision));
    }
    assert!(!rig.open(11), "too many at once");
    rig.world.now += OPENS_WITHIN;
    assert!(rig.open(11));
}

#[test]
fn a_viewport_is_bounded_and_empty_while_nothing_is_seen() {
    let mut rig = Rig::opened();
    let hidden = json!({ "visible": false, "width": 0, "height": 0, "fps": 0 });
    for good in [json!({}), hidden] {
        assert!(rig.run(|b, w| b.viewport(w, &seen(&good))));
        assert_eq!(
            rig.main.last(),
            Some(&("overlay-media-viewport", seen(&good)))
        );
    }
    for bad in [
        json!({ "tileId": "other" }),
        json!({ "revision": 2 }),
        json!({ "width": 1921 }),
        json!({ "height": 1081 }),
        json!({ "fps": 61 }),
        json!({ "visible": false }),
        json!({ "width": 0 }),
        json!({ "more": 1 }),
    ] {
        assert!(!rig.run(|b, w| b.viewport(w, &seen(&bad))), "{bad}");
    }
    let mut rig = Rig::opened();
    for _ in 0..MAX_VIEWPORTS {
        assert!(rig.run(|b, w| b.viewport(w, &seen(&json!({})))));
    }
    assert!(!rig.run(|b, w| b.viewport(w, &seen(&json!({})))));
    rig.world.now += 1000;
    assert!(rig.run(|b, w| b.viewport(w, &seen(&json!({})))));
}

#[test]
fn saying_ready_twice_changes_nothing() {
    let mut rig = Rig::opened();
    let (events, before) = (rig.main.len(), rig.run(|b, w| b.availability(w)));
    assert!(rig.run(|b, w| b.set_ready(w, true)));
    assert_eq!(rig.main.len(), events);
    assert_eq!(rig.run(|b, w| b.availability(w)), before);
}
