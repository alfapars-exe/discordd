//! Passes the messages that set up the overlay's video between the main
//! window and the overlay. Port of electron/overlay-media-broker.ts.
//!
//! The video itself never comes here. A lease names which videos may be
//! shown; it ends when the overlay hides, reloads, or a setting is turned off.
use std::collections::VecDeque;

use serde_json::{Map, Value, json};

use super::hud::Id;
use super::media_contract::{Candidate, Envelope, Kind, Message, Reason, Scope, fair, only, token};

const MAX_OPENS: usize = 10;
const OPENS_WITHIN: i64 = 10_000;
const MAX_REVISIONS: usize = 256;
const MAX_CANDIDATES: usize = 128;
const MAX_EARLY: usize = 64;
const MAX_VIEWPORTS: usize = 120;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Main,
    Overlay,
}

/// How things are at the moment of a call.
#[derive(Debug, Clone, Copy)]
pub struct World {
    pub now: i64,
    /// The overlay's listening page, and whether it is seen.
    pub overlay: Option<(Id, bool)>,
    /// The settings, false while the overlay is off.
    pub cameras: bool,
    pub screens: bool,
    pub enabled: bool,
}

impl World {
    fn allows(&self, kind: Kind) -> bool {
        self.enabled
            && match kind {
                Kind::Camera => self.cameras,
                Kind::Screen => self.screens,
            }
    }
}

struct Tile {
    id: String,
    kind: Kind,
}

struct Offer {
    description: String,
    mids: Vec<String>,
}

struct Lease {
    scope: Scope,
    tiles: Vec<Tile>,
    overlay: Id,
    offer: Option<Offer>,
    answer: Option<String>,
    /// Candidates that came before the answer they belong to.
    early: Vec<(String, Value)>,
    candidates: [usize; 2],
    viewports: usize,
    viewports_since: i64,
}

pub struct Event {
    pub to: Side,
    pub channel: &'static str,
    pub value: Value,
}

#[derive(Default)]
pub struct Broker {
    events: Vec<Event>,
    lease: Option<Lease>,
    /// The page the generation was made for.
    seen: Option<Id>,
    ready: bool,
    generation: String,
    told: Option<Value>,
    revisions: VecDeque<(String, i64)>,
    opens: Vec<i64>,
}

fn generation() -> String {
    uuid::Uuid::new_v4().to_string()
}

fn tile(raw: &Value) -> Option<Tile> {
    let raw = raw.as_object()?;
    let label = raw.get("label").is_none_or(|label| {
        label.as_str().is_some_and(|label| {
            (1..=80).contains(&label.encode_utf16().count()) && !label.contains(char::is_control)
        })
    });
    let known = only(raw, &["tileId", "kind", "label"]) && label;
    let id = token(raw.get("tileId")?, 64).filter(|_| known)?;
    let kind = Kind::parse(raw.get("kind")?)?;
    Some(Tile { id, kind })
}

fn lease(raw: &Value) -> Option<(Scope, Vec<Tile>)> {
    let raw = raw
        .as_object()
        .filter(|raw| only(raw, &["session", "revision", "tiles"]))?;
    let list = raw.get("tiles")?.as_array()?;
    let tiles: Vec<_> = list.iter().map(tile).collect::<Option<_>>()?;
    let unique = |(at, tile): (usize, &Tile)| tiles[..at].iter().all(|old| old.id != tile.id);
    let fits = !tiles.is_empty()
        && tiles.iter().enumerate().all(unique)
        && fair(tiles.iter().map(|tile| tile.kind));
    fits.then_some((Scope::parse(raw)?, tiles))
}

/// The size a video is drawn at; nothing at all while it is not seen.
fn viewport(raw: &Map<String, Value>) -> Option<(Scope, String)> {
    let keys = [
        "session", "revision", "tileId", "visible", "width", "height", "fps",
    ];
    let visible = raw.get("visible")?.as_bool()?;
    let fits = [("width", 1920), ("height", 1080), ("fps", 60)]
        .into_iter()
        .all(|(key, most)| {
            let range = if visible { 1..=most } else { 0..=0 };
            raw.get(key)
                .and_then(Value::as_u64)
                .is_some_and(|n| range.contains(&n))
        });
    (only(raw, &keys) && fits).then_some((Scope::parse(raw)?, token(raw.get("tileId")?, 64)?))
}

impl Lease {
    /// False for a candidate of a video that was not offered.
    fn knows(offer: &Offer, candidate: &Candidate) -> bool {
        let named = candidate
            .mid
            .as_ref()
            .is_none_or(|mid| offer.mids.contains(mid));
        let placed = candidate.index.is_none_or(|index| {
            offer
                .mids
                .get(index)
                .is_some_and(|at| candidate.mid.as_ref().is_none_or(|mid| mid == at))
        });
        let last = candidate.text.is_empty();
        named && placed && (last || candidate.mid.is_some() || candidate.index.is_some())
    }

    /// Whether the message may pass, and what it lets pass with it.
    fn accept(&mut self, side: Side, envelope: &Envelope) -> Option<Vec<Value>> {
        let raw = || envelope.raw.clone();
        match &envelope.message {
            Message::Offer {
                description,
                mids,
                sources,
            } => {
                let leased =
                    |id: &str, kind| self.tiles.iter().any(|t| t.id == id && t.kind == kind);
                let fits = side == Side::Main
                    && self.offer.is_none()
                    && sources.len() == self.tiles.len()
                    && sources.iter().all(|s| leased(&s.tile, s.kind));
                fits.then_some(())?;
                self.offer = Some(Offer {
                    description: description.clone(),
                    mids: mids.clone(),
                });
                Some(vec![raw()])
            }
            Message::Answer {
                description,
                reply_to,
                mids,
            } => {
                let offer = self.offer.as_ref()?;
                let fits = side == Side::Overlay
                    && self.answer.is_none()
                    && *reply_to == offer.description
                    && mids.len() == offer.mids.len()
                    && mids.iter().all(|mid| offer.mids.contains(mid));
                fits.then_some(())?;
                self.answer = Some(description.clone());
                let early = std::mem::take(&mut self.early).into_iter();
                let early = early.filter(|(of, _)| of == description);
                Some(
                    [raw()]
                        .into_iter()
                        .chain(early.map(|(_, raw)| raw))
                        .collect(),
                )
            }
            Message::Candidate(candidate) => {
                let offer = self.offer.as_ref()?;
                (candidate.offer == offer.description).then_some(())?;
                let count = &mut self.candidates[side as usize];
                *count += 1;
                (*count <= MAX_CANDIDATES && Self::knows(offer, candidate)).then_some(())?;
                let of = match side {
                    Side::Main => &offer.description,
                    Side::Overlay => match &self.answer {
                        Some(answer) => answer,
                        None => {
                            (self.early.len() < MAX_EARLY).then_some(())?;
                            self.early.push((candidate.description.clone(), raw()));
                            return Some(Vec::new());
                        }
                    },
                };
                (candidate.description == *of).then(|| vec![raw()])
            }
            Message::End(_) => None,
        }
    }
}

impl Broker {
    pub fn take_events(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.events)
    }

    fn emit(&mut self, to: Side, channel: &'static str, value: Value) {
        self.events.push(Event { to, channel, value });
    }

    fn retire(&mut self, reason: Reason) {
        if let Some(old) = self.lease.take() {
            let end = old.scope.end(reason);
            self.emit(Side::Main, "overlay-media", end.clone());
            self.emit(Side::Overlay, "overlay-media", end);
        }
    }

    pub fn availability(&mut self, world: &World) -> Value {
        let page = world.overlay.map(|(id, _)| id);
        if page != self.seen || self.generation.is_empty() {
            self.seen = page;
            self.ready = false;
            self.generation = generation();
        }
        let visible = world.enabled && world.overlay.is_some_and(|(_, visible)| visible);
        let kinds: Vec<_> = [Kind::Camera, Kind::Screen]
            .into_iter()
            .filter(|kind| world.allows(*kind))
            .map(Kind::name)
            .collect();
        json!({
            "ready": visible && self.ready, "visible": visible,
            "allowedKinds": kinds, "windowGeneration": self.generation,
        })
    }

    /// Ends a lease that no longer holds, and tells the main window what the
    /// overlay can do now.
    pub fn refresh(&mut self, world: &World) {
        let now = self.availability(world);
        let ready = now["ready"] == true;
        if self.told.as_ref() != Some(&now) {
            self.told = Some(now.clone());
            self.emit(Side::Main, "overlay-media-availability", now);
        }
        let holds = |lease: &Lease| {
            ready
                && world.overlay.is_some_and(|(id, _)| id == lease.overlay)
                && lease.tiles.iter().all(|tile| world.allows(tile.kind))
        };
        if !self.lease.as_ref().is_none_or(holds) {
            self.retire(Reason::Scope);
        }
    }

    /// The overlay's page is another one, or gone.
    pub fn revoke(&mut self, world: &World) {
        self.generation = generation();
        self.ready = false;
        self.retire(Reason::Scope);
        self.refresh(world);
    }

    /// The overlay's video player is there, or not any more.
    pub fn set_ready(&mut self, world: &World, ready: bool) -> bool {
        if world.overlay.is_none() {
            return false;
        }
        // First: a new page starts without a player.
        self.availability(world);
        self.ready = ready;
        if !ready {
            self.generation = generation();
            self.retire(Reason::Scope);
        }
        self.refresh(world);
        true
    }

    pub fn open(&mut self, world: &World, raw: &Value) -> bool {
        self.refresh(world);
        let ready = self.availability(world)["ready"] == true;
        let Some((scope, tiles)) = lease(raw) else {
            return false;
        };
        let Some((overlay, _)) = world.overlay.filter(|_| ready) else {
            return false;
        };
        let used = self
            .revisions
            .iter()
            .position(|(session, _)| *session == scope.session);
        let newer = used.is_none_or(|at| self.revisions[at].1 < scope.revision);
        if !newer || !tiles.iter().all(|tile| world.allows(tile.kind)) {
            return false;
        }
        self.opens.retain(|at| world.now - at < OPENS_WITHIN);
        if self.opens.len() >= MAX_OPENS {
            return false;
        }
        self.opens.push(world.now);
        self.retire(Reason::Source);
        match used {
            Some(at) => self.revisions[at].1 = scope.revision,
            None => self
                .revisions
                .push_back((scope.session.clone(), scope.revision)),
        }
        if self.revisions.len() > MAX_REVISIONS {
            self.revisions.pop_front();
        }
        self.lease = Some(Lease {
            scope,
            tiles,
            overlay,
            offer: None,
            answer: None,
            early: Vec::new(),
            candidates: [0; 2],
            viewports: 0,
            viewports_since: world.now,
        });
        self.emit(Side::Overlay, "overlay-media-lease", raw.clone());
        true
    }

    pub fn send(&mut self, world: &World, side: Side, raw: &Value) -> bool {
        self.refresh(world);
        let Some(envelope) = Envelope::parse(raw) else {
            return false;
        };
        let current = self.lease.as_mut();
        let Some(lease) = current.filter(|lease| lease.scope == envelope.scope) else {
            return false;
        };
        if let Message::End(reason) = envelope.message {
            self.retire(reason);
            return true;
        }
        let Some(passed) = lease.accept(side, &envelope) else {
            return false;
        };
        let to = match side {
            Side::Main => Side::Overlay,
            Side::Overlay => Side::Main,
        };
        for value in passed {
            self.emit(to, "overlay-media", value);
        }
        true
    }

    /// Only from the overlay: how large each video is drawn.
    pub fn viewport(&mut self, world: &World, raw: &Value) -> bool {
        self.refresh(world);
        let (Some(lease), Some((scope, tile))) =
            (self.lease.as_mut(), raw.as_object().and_then(viewport))
        else {
            return false;
        };
        if scope != lease.scope || !lease.tiles.iter().any(|known| known.id == tile) {
            return false;
        }
        if world.now - lease.viewports_since >= 1000 {
            lease.viewports_since = world.now;
            lease.viewports = 0;
        }
        lease.viewports += 1;
        if lease.viewports > MAX_VIEWPORTS {
            return false;
        }
        self.emit(Side::Main, "overlay-media-viewport", raw.clone());
        true
    }
}

#[cfg(test)]
#[path = "media_broker_tests.rs"]
mod tests;
