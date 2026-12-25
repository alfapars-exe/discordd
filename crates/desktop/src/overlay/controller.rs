//! Over which game the overlay is, or that it is on the desktop. Port of
//! electron/game-overlay-controller.ts.
//!
//! In game mode it shows only while a game the person chose is in front.
use super::contract::Snapshot;
use super::layout::DESKTOP;
use crate::bounds::Rect;

/// A registered game the overlay may cover.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub id: String,
    /// In the form `games::normalized` gives.
    pub path: String,
}

/// What `Hud::update` gets.
#[derive(Debug, PartialEq)]
pub struct Shown {
    pub snapshot: Snapshot,
    pub area: Option<Rect>,
    pub context: Option<String>,
}

#[derive(Default)]
pub struct Controller {
    snapshot: Option<Snapshot>,
    /// None until the games were read.
    targets: Option<Vec<Target>>,
    /// The reading that counts; an older one changes nothing.
    turn: u64,
    loading: bool,
}

fn hidden(snapshot: &Snapshot) -> Shown {
    Shown {
        snapshot: Snapshot {
            enabled: false,
            ..snapshot.clone()
        },
        area: None,
        context: None,
    }
}

impl Controller {
    fn wanted(&self, now: i64) -> bool {
        let wanted = |s: &Snapshot| s.is_game() && s.has_content(now);
        self.snapshot.as_ref().is_some_and(wanted)
    }

    fn forget(&mut self) {
        self.turn += 1;
        self.targets = None;
        self.loading = false;
    }

    /// The number of the reading to start, if there is one to start.
    pub fn set_snapshot(&mut self, snapshot: Snapshot, now: i64) -> Option<u64> {
        self.snapshot = Some(snapshot);
        if !self.wanted(now) {
            self.forget();
            None
        } else if self.targets.is_none() && !self.loading {
            self.policy_changed(now)
        } else {
            None
        }
    }

    /// The person changed the games. What was allowed before counts no more.
    pub fn policy_changed(&mut self, now: i64) -> Option<u64> {
        self.forget();
        self.loading = self.wanted(now);
        self.loading.then_some(self.turn)
    }

    /// The games could not be read when `targets` is empty.
    pub fn loaded(&mut self, turn: u64, targets: Vec<Target>) {
        if turn == self.turn && self.loading {
            self.loading = false;
            self.targets = Some(targets);
        }
    }

    /// Whether the window in front has to be watched.
    pub fn watches(&self) -> bool {
        self.targets.as_ref().is_some_and(|t| !t.is_empty())
    }

    /// The main window's page is gone; the answer hides what it showed.
    pub fn clear(&mut self) -> Option<Shown> {
        self.forget();
        self.snapshot.take().as_ref().map(hidden)
    }

    /// `front` is the normalized path of the program in front and its visible
    /// part of the screen.
    pub fn shown(&self, now: i64, front: Option<(&str, Rect)>) -> Option<Shown> {
        let snapshot = self.snapshot.as_ref()?;
        if !snapshot.is_game() {
            return Some(Shown {
                snapshot: snapshot.clone(),
                area: None,
                context: Some(DESKTOP.into()),
            });
        }
        let over = front.filter(|_| self.wanted(now)).and_then(|(path, area)| {
            let mut targets = self.targets.iter().flatten();
            Some((targets.find(|target| target.path == path)?, area))
        });
        Some(match over {
            None => hidden(snapshot),
            Some((game, area)) => Shown {
                snapshot: snapshot.clone(),
                area: Some(area),
                context: Some(format!("game:{}", game.id)),
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::contract::tests::{NOW, snapshot};
    use super::*;
    use serde_json::{Value, json};

    const PATH: &str = r"c:\games\example.exe";
    const AREA: Rect = Rect {
        x: 50.0,
        y: 50.0,
        width: 500.0,
        height: 400.0,
    };

    fn game(patch: &Value) -> Snapshot {
        let mut snapshot = snapshot(patch);
        snapshot.voice_overlay_mode = Some(super::super::contract::Mode::Game);
        snapshot
    }

    fn targets() -> Vec<Target> {
        vec![Target {
            id: "game".into(),
            path: PATH.into(),
        }]
    }

    fn running() -> Controller {
        let mut controller = Controller::default();
        let turn = controller.set_snapshot(game(&json!({})), NOW);
        controller.loaded(turn.expect("a reading"), targets());
        controller
    }

    fn enabled(controller: &Controller, path: Option<&str>) -> bool {
        let shown = controller.shown(NOW, path.map(|path| (path, AREA)));
        shown.expect("something").snapshot.enabled
    }

    #[test]
    fn the_desktop_needs_no_games_and_no_window_in_front() {
        let mut controller = Controller::default();
        assert_eq!(controller.shown(NOW, None), None);
        assert_eq!(controller.set_snapshot(snapshot(&json!({})), NOW), None);
        assert!(!controller.watches());
        let shown = controller.shown(NOW, Some((PATH, AREA))).expect("shown");
        assert!(shown.snapshot.enabled && shown.area.is_none());
        assert_eq!(shown.context.as_deref(), Some("desktop"));
    }

    #[test]
    fn a_game_needs_its_own_permission_and_to_be_in_front() {
        let mut controller = running();
        assert!(controller.watches());
        let shown = controller.shown(NOW, Some((PATH, AREA))).expect("shown");
        assert_eq!(shown.area, Some(AREA));
        assert_eq!(shown.context.as_deref(), Some("game:game"));
        assert!(!enabled(&controller, Some(r"c:\other\example.exe")));
        assert!(!enabled(&controller, None));
        // Taken back: hidden before the games are read again.
        let turn = controller.policy_changed(NOW).expect("a reading");
        assert!(!controller.watches() && !enabled(&controller, Some(PATH)));
        controller.loaded(turn, Vec::new());
        assert!(!controller.watches() && !enabled(&controller, Some(PATH)));
    }

    #[test]
    fn nothing_to_show_means_nobody_is_watched() {
        for patch in [
            json!({ "enabled": false }),
            json!({ "voiceOverlayMaxParticipants": 0 }),
            json!({ "participants": [] }),
        ] {
            let mut controller = running();
            assert_eq!(controller.set_snapshot(game(&patch), NOW), None);
            assert!(!controller.watches(), "{patch}");
            assert!(!enabled(&controller, Some(PATH)), "{patch}");
        }
        let activity = json!({
            "participants": [], "voiceOverlayMaxParticipants": 0,
            "voiceOverlayActivity": true, "activities": [],
        });
        let mut controller = Controller::default();
        assert!(controller.set_snapshot(game(&activity), NOW).is_some());
    }

    #[test]
    fn a_late_reading_brings_nothing_back() {
        let mut controller = Controller::default();
        let old = controller.set_snapshot(game(&json!({})), NOW).expect("one");
        assert_eq!(controller.set_snapshot(game(&json!({})), NOW), None);
        let new = controller.policy_changed(NOW).expect("another");
        controller.loaded(new, Vec::new());
        controller.loaded(old, targets());
        assert!(!controller.watches());

        let turn = controller.policy_changed(NOW).expect("a third");
        controller.set_snapshot(game(&json!({ "enabled": false })), NOW);
        controller.loaded(turn, targets());
        assert!(!controller.watches());
    }

    #[test]
    fn after_the_page_is_gone_only_a_new_snapshot_shows_anything() {
        let mut controller = running();
        assert!(!controller.clear().expect("hidden").snapshot.enabled);
        assert_eq!(controller.clear(), None);
        assert_eq!(controller.policy_changed(NOW), None);
        assert_eq!(controller.shown(NOW, Some((PATH, AREA))), None);
        controller.set_snapshot(snapshot(&json!({})), NOW);
        assert!(enabled(&controller, None));
    }
}
