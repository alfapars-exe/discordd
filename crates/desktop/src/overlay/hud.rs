//! What the overlay's windows do. Port of electron/voice-overlay.ts with its
//! action and composer windows.
//!
//! Nothing here touches Windows: each call gets the time, the pointer and the
//! screen, changes this state and leaves a list of effects, which
//! driver.rs carries out in the same order. All sizes are
//! device-independent pixels.
use std::collections::HashSet;
use std::sync::Arc;

use serde_json::{Value, json};
use tokio::sync::oneshot;

use super::contract::{Category, GameNotice, Snapshot, Status, blank, on};
use super::geometry::{self, Geometry};
use super::layout::{DESKTOP, Layout, Point};
use super::notices::{Cleared, Greeter};
use super::payload::{self, HudState, ReplyButton};
use super::regions::{self, BUTTON, VoiceAction};
use crate::bounds::Rect;

/// Two clicks closer together than this are one.
const CLICK_GAP: i64 = 250;
/// How long the main window has to agree to a click.
const CLICK_LIFE: i64 = 5000;
const SEND_LIMIT: i64 = 5000;
const MAX_SENDS: usize = 64;
const MAX_MESSAGE: usize = 2000;
const LONG_AGO: i64 = i64::MIN / 2;
/// Room between the overlay's edge and its buttons.
const INSET: f64 = 8.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Surface {
    Hud,
    Actions,
    Notifications,
    Chat,
    Composer,
}

impl Surface {
    /// The page's `surface` parameter; the main overlay has none.
    pub fn name(self) -> &'static str {
        match self {
            Self::Hud => "hud",
            Self::Actions => "actions",
            Self::Notifications => "notification-actions",
            Self::Chat => "chat-actions",
            Self::Composer => "chat-composer",
        }
    }
}

/// One window. A number is used once, so news of a closed window never meets
/// the one that took its place.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Id {
    pub surface: Surface,
    pub generation: u32,
}

/// The window's label, which the capability for the overlay matches.
impl std::fmt::Display for Id {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "overlay-{}-{}", self.surface.name(), self.generation)
    }
}

impl Id {
    pub fn parse(label: &str) -> Option<Self> {
        let (name, generation) = label.strip_prefix("overlay-")?.rsplit_once('-')?;
        let surface = [
            Surface::Hud,
            Surface::Actions,
            Surface::Notifications,
            Surface::Chat,
            Surface::Composer,
        ]
        .into_iter()
        .find(|surface| surface.name() == name)?;
        let id = Self {
            surface,
            generation: generation.parse().ok()?,
        };
        (id.to_string() == label).then_some(id)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Env {
    /// Milliseconds since 1970.
    pub now: i64,
    /// The primary screen without the taskbar.
    pub work_area: Rect,
    pub cursor: Option<(f64, f64)>,
}

#[derive(Debug, PartialEq)]
pub enum Effect {
    /// Hidden at first. Without regions the whole window is there.
    Open {
        id: Id,
        rect: Rect,
        regions: Vec<Rect>,
    },
    Close(Id),
    Place(Id, Rect),
    Shape(Id, Vec<Rect>),
    /// Without taking the focus.
    Show(Id),
    ShowFocused(Id),
    Hide(Id),
    /// Whether the main overlay lets every click through.
    ClickThrough(Id, bool),
    /// The page's voice-overlay-update.
    Page(Id, Value),
    /// An event for the main window.
    Main(&'static str, Value),
    FocusMain,
    /// The overlay's video has another audience now, or none.
    Media {
        revoke: bool,
    },
}

struct Window {
    id: Id,
    /// Its page listens.
    ready: bool,
    visible: bool,
    rect: Rect,
    regions: Vec<Rect>,
}

struct Pending {
    session: String,
    expires_at: i64,
}

struct ChatSend {
    session: String,
    request: String,
    answer: oneshot::Sender<&'static str>,
    expires_at: i64,
}

#[derive(Clone, PartialEq)]
struct ReplyRequest {
    session: String,
    notification: String,
}

/// The windows' slots; see `slot`.
type Slots<T> = [T; 5];

fn slot(surface: Surface) -> usize {
    surface as usize
}

#[allow(clippy::struct_excessive_bools)]
pub struct Hud {
    layout: Arc<Layout>,
    effects: Vec<Effect>,
    generation: u32,
    windows: Slots<Option<Window>>,
    /// Not opened again until its feature is off and on.
    failed: Slots<bool>,

    latest: Option<Snapshot>,
    area: Option<Rect>,
    context: String,
    point: Option<Point>,
    layout_save_failed: bool,
    unlocked: bool,
    click_through: bool,

    welcome: Greeter,
    welcome_at: Option<i64>,
    go_live: Greeter,
    go_live_at: Option<i64>,
    go_live_session: Option<String>,
    cleared: Cleared,
    notices_at: Option<i64>,

    inbox: Option<Pending>,
    chat: Option<Pending>,
    reply: Option<(ReplyRequest, i64)>,
    clicked_voice: i64,
    clicked_inbox: i64,
    clicked_reply: i64,
    clicked_chat: i64,
    clicked_compose: i64,

    composing: Option<String>,
    blocked_session: Option<String>,
    used_requests: HashSet<String>,
    sending: Option<ChatSend>,
}

const fn region(x: f64, y: f64, (width, height): (f64, f64)) -> Rect {
    Rect {
        x,
        y,
        width,
        height,
    }
}

fn chat_regions(expanded: bool) -> Vec<Rect> {
    let mut regions = vec![region(0.0, 0.0, BUTTON)];
    if expanded {
        regions.push(region(96.0, 0.0, BUTTON));
    }
    regions
}

/// Short text that names a session or a request.
fn token(value: &Value, limit: usize) -> Option<&str> {
    let text = value.as_str()?;
    let fits = !text.is_empty() && text.encode_utf16().count() <= limit;
    (fits && !text.contains(char::is_control)).then_some(text)
}

/// The object's fields when it has exactly these.
fn exact<'a, const N: usize>(raw: &'a Value, keys: [&str; N]) -> Option<[&'a Value; N]> {
    let fields = raw.as_object().filter(|fields| fields.len() == N)?;
    let mut found = [&Value::Null; N];
    for (place, key) in found.iter_mut().zip(keys) {
        *place = fields.get(key)?;
    }
    Some(found)
}

impl ReplyRequest {
    fn parse(raw: &Value) -> Option<Self> {
        let [session, notification] = exact(raw, ["session", "notificationId"])?;
        Some(Self {
            session: token(session, 256)?.into(),
            notification: token(notification, 128)?.into(),
        })
    }

    fn page(&self) -> Value {
        json!({ "session": self.session, "notificationId": self.notification })
    }
}

fn compatible(snapshot: &Snapshot) -> bool {
    on(snapshot.voice_overlay_compatibility)
}

fn grants_composer(snapshot: &Snapshot, session: &str) -> bool {
    snapshot.enabled
        && on(snapshot.voice_overlay_chat)
        && on(snapshot.voice_overlay_chat_actions)
        && on(snapshot.voice_overlay_chat_compose)
        && snapshot.chat_status == Some(Status::Ready)
        && snapshot.chat_compose_session.as_deref() == Some(session)
}

impl Hud {
    pub fn new(layout: Arc<Layout>) -> Self {
        let point = layout.get(DESKTOP);
        Self {
            layout,
            effects: Vec::new(),
            generation: 0,
            windows: Default::default(),
            failed: Slots::default(),
            latest: None,
            area: None,
            context: DESKTOP.into(),
            point,
            layout_save_failed: false,
            unlocked: false,
            click_through: true,
            welcome: Greeter::default(),
            welcome_at: None,
            go_live: Greeter::default(),
            go_live_at: None,
            go_live_session: None,
            cleared: Cleared::default(),
            notices_at: None,
            inbox: None,
            chat: None,
            reply: None,
            clicked_voice: LONG_AGO,
            clicked_inbox: LONG_AGO,
            clicked_reply: LONG_AGO,
            clicked_chat: LONG_AGO,
            clicked_compose: LONG_AGO,
            composing: None,
            blocked_session: None,
            used_requests: HashSet::new(),
            sending: None,
        }
    }

    pub fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }

    /// The window whose page may receive video, and whether it is seen.
    pub fn media_window(&self) -> Option<(Id, bool)> {
        self.window(Surface::Hud)
            .filter(|window| window.ready)
            .map(|window| (window.id, window.visible))
    }

    /// Where a dragged overlay has to stay.
    pub fn drag_area(&self) -> Option<Rect> {
        self.latest
            .as_ref()
            .filter(|s| s.is_game())
            .and(self.area)
            .filter(|_| self.unlocked)
    }

    pub fn composer(&self) -> Option<Id> {
        self.window(Surface::Composer).map(|window| window.id)
    }

    /// The next moment `tick` has something to do.
    pub fn next_deadline(&self) -> Option<i64> {
        let sending = self.sending.as_ref().map(|send| send.expires_at);
        [self.welcome_at, self.go_live_at, self.notices_at, sending]
            .into_iter()
            .flatten()
            .min()
    }

    pub fn tick(&mut self, env: &Env) {
        let due = |at: &mut Option<i64>| at.take_if(|at| *at <= env.now).is_some();
        let over = due(&mut self.welcome_at) | due(&mut self.go_live_at);
        let notices = due(&mut self.notices_at);
        if let Some(send) = self.sending.take_if(|send| send.expires_at <= env.now) {
            let _ = send.answer.send("failed");
        }
        if over && self.visible(Surface::Hud) {
            self.send_hud(env);
        }
        if notices && let Some(latest) = self.latest.clone() {
            // `update` leaves out the ones that are over.
            let context = self.context.clone();
            self.update(env, latest, self.area, Some(&context));
        }
    }

    // --- The windows ---

    fn window(&self, surface: Surface) -> Option<&Window> {
        self.windows[slot(surface)].as_ref()
    }

    fn window_mut(&mut self, surface: Surface) -> Option<&mut Window> {
        self.windows[slot(surface)].as_mut()
    }

    fn is_current(&self, id: Id) -> bool {
        self.window(id.surface).is_some_and(|w| w.id == id)
    }

    fn visible(&self, surface: Surface) -> bool {
        self.window(surface).is_some_and(|window| window.visible)
    }

    fn is_ready(&self, surface: Surface) -> bool {
        self.window(surface).is_some_and(|window| window.ready)
    }

    fn open(&mut self, surface: Surface, rect: Rect, regions: Vec<Rect>) {
        self.generation += 1;
        let id = Id {
            surface,
            generation: self.generation,
        };
        self.windows[slot(surface)] = Some(Window {
            id,
            ready: false,
            visible: false,
            rect,
            regions: regions.clone(),
        });
        self.effects.push(Effect::Open { id, rect, regions });
    }

    fn drop_window(&mut self, surface: Surface) {
        if let Some(window) = self.windows[slot(surface)].take() {
            self.effects.push(Effect::Close(window.id));
        }
    }

    fn place(&mut self, surface: Surface, rect: Rect) {
        if let Some(window) = self.window_mut(surface)
            && window.rect != rect
        {
            window.rect = rect;
            let effect = Effect::Place(window.id, rect);
            self.effects.push(effect);
        }
    }

    fn shape(&mut self, surface: Surface, regions: Vec<Rect>) {
        if let Some(window) = self.window_mut(surface)
            && window.regions != regions
        {
            window.regions.clone_from(&regions);
            let effect = Effect::Shape(window.id, regions);
            self.effects.push(effect);
        }
    }

    fn page(&mut self, surface: Surface, page: Value) {
        if let Some(id) = self.window(surface).filter(|w| w.ready).map(|w| w.id) {
            self.effects.push(Effect::Page(id, page));
        }
    }

    fn show(&mut self, surface: Surface) {
        if let Some(window) = self.window_mut(surface)
            && !window.visible
        {
            window.visible = true;
            let effect = Effect::Show(window.id);
            self.effects.push(effect);
        }
    }

    fn hide(&mut self, surface: Surface) {
        if let Some(window) = self.window_mut(surface)
            && window.visible
        {
            window.visible = false;
            let effect = Effect::Hide(window.id);
            self.effects.push(effect);
        }
    }

    // --- What may be used now ---

    fn bounds(&self, env: &Env) -> Rect {
        self.area.unwrap_or(env.work_area)
    }

    fn geometry(&self, env: &Env) -> Option<Geometry> {
        geometry::calculate(self.latest.as_ref()?, self.bounds(env), env.now)
    }

    /// The snapshot, while the overlay is seen and may be clicked at all.
    fn live(&self) -> Option<&Snapshot> {
        self.latest
            .as_ref()
            .filter(|s| s.enabled && !compatible(s) && self.visible(Surface::Hud))
    }

    fn actions_available(&self) -> bool {
        self.live()
            .is_some_and(|s| on(s.voice_overlay_quick_actions) && s.voice_action_session.is_some())
    }

    fn may_click(&self) -> bool {
        let clickable = |s: &Snapshot| on(s.voice_overlay_clickable_actions);
        self.unlocked || self.latest.as_ref().is_some_and(clickable)
    }

    fn notifications_available(&self, env: &Env) -> bool {
        !self.failed[slot(Surface::Notifications)]
            && self.live().is_some_and(|s| {
                on(s.voice_overlay_notifications)
                    && on(s.voice_overlay_notification_actions)
                    && s.notification_status == Some(Status::Ready)
                    && s.notifications.as_ref().is_some_and(|n| !n.is_empty())
                    && s.notification_action_session.is_some()
            })
            && self.geometry(env).is_some_and(|g| g.notification_rows > 0)
    }

    fn chat_available(&self, env: &Env) -> bool {
        !self.failed[slot(Surface::Chat)]
            && self.live().is_some_and(|s| {
                on(s.voice_overlay_chat)
                    && on(s.voice_overlay_chat_actions)
                    && s.chat_status == Some(Status::Ready)
                    && s.chat_action_session.is_some()
            })
            && self.geometry(env).is_some_and(|g| g.chat_rows > 0)
    }

    fn compose_session(&self, env: &Env) -> Option<&str> {
        let latest = self.latest.as_ref()?;
        latest
            .chat_compose_session
            .as_deref()
            .filter(|_| on(latest.voice_overlay_chat_compose) && self.chat_available(env))
    }

    // --- The main overlay ---

    fn hud_page(&mut self, env: &Env) -> Option<Value> {
        let geometry = self.geometry(env);
        let latest = self.latest.as_ref()?;
        let room = |of: fn(&Geometry) -> f64| geometry.as_ref().is_some_and(|g| of(g) > 0.0);
        let go_live = room(|g| g.go_live_height)
            && on(latest.voice_overlay_go_live)
            && on(latest.go_live_eligible)
            && latest.go_live_session == self.go_live_session;
        let welcome = room(|g| g.welcome_height) && on(latest.voice_overlay_welcome);
        let state = HudState {
            notices: self.cleared.current(latest, env.now),
            go_live: self.go_live.current(env.now).filter(|_| go_live),
            welcome: self.welcome.current(env.now).filter(|_| welcome),
            notification_actions_failed: self.failed[slot(Surface::Notifications)],
            unlocked: self.unlocked,
            layout_save_failed: self.layout_save_failed,
            quick_actions_failed: self.failed[slot(Surface::Actions)],
        };
        Some(payload::hud(latest, geometry.as_ref(), &state))
    }

    fn send_hud(&mut self, env: &Env) {
        if self.is_ready(Surface::Hud)
            && let Some(page) = self.hud_page(env)
        {
            self.page(Surface::Hud, page);
        }
    }

    fn set_click_through(&mut self, through: bool) {
        if let Some(id) = self.window(Surface::Hud).map(|window| window.id)
            && self.click_through != through
        {
            self.click_through = through;
            self.effects.push(Effect::ClickThrough(id, through));
        }
    }

    fn clear_greetings(&mut self) {
        self.go_live.hide();
        self.go_live_session = None;
        self.go_live_at = None;
        self.welcome.hide();
        self.welcome_at = None;
    }

    fn hide_hud(&mut self) {
        if self.visible(Surface::Hud) {
            self.hide(Surface::Hud);
            self.effects.push(Effect::Media { revoke: false });
            self.clear_greetings();
            self.hide(Surface::Actions);
            self.hide_notifications();
            self.hide_chat();
        }
    }

    /// Keeps where the person put it, as fractions of the free room.
    fn remember_position(&mut self, env: &Env) {
        let Some(rect) = self.window(Surface::Hud).map(|window| window.rect) else {
            return;
        };
        let Some(geometry) = self
            .geometry(env)
            .filter(|g| self.unlocked && g.should_show)
        else {
            return;
        };
        let (x, y) = geometry::normalize((rect.x, rect.y), geometry.rect, self.bounds(env));
        let point = Point { x, y };
        self.point = Some(point);
        self.layout_save_failed = !self.layout.set(&self.context, point);
    }

    pub fn lock(&mut self, env: &Env) {
        self.remember_position(env);
        self.unlocked = false;
        self.update_actions();
        self.send_hud(env);
    }

    /// The shortcut. Only an overlay that is seen can be unlocked, and it
    /// never takes the focus.
    pub fn toggle_lock(&mut self, env: &Env) {
        let movable = self
            .live()
            .is_some_and(|latest| !on(latest.voice_overlay_pinned));
        if !movable {
        } else if self.unlocked {
            self.lock(env);
        } else {
            self.unlocked = true;
            self.update_actions();
            self.send_hud(env);
        }
    }

    pub fn reset_layout(&mut self, env: &Env) -> bool {
        if !self.layout.reset() {
            return false;
        }
        // First, or locking would save the place that was just removed.
        self.unlocked = false;
        self.point = None;
        self.layout_save_failed = false;
        self.lock(env);
        if let Some(mut latest) = self.latest.clone() {
            latest.position = super::contract::Position::CenterLeft;
            latest.scale = 100.0;
            let context = self.context.clone();
            self.update(env, latest, self.area, Some(&context));
        }
        true
    }

    /// The person moved the unlocked overlay.
    pub fn moved(&mut self, env: &Env, id: Id, (x, y): (f64, f64)) {
        if !self.is_current(id) || id.surface != Surface::Hud || !self.unlocked {
            return;
        }
        if let Some(window) = self.window_mut(Surface::Hud) {
            window.rect = Rect {
                x,
                y,
                ..window.rect
            };
        }
        self.update_actions();
        self.update_notifications(env);
        self.update_chat(env);
    }

    /// Only takes notices away; everything else stays as it is.
    pub fn clear_notices(&mut self, env: &Env, additional: &[GameNotice]) {
        let shown = self.latest.as_ref().map(|s| &s.game_activity_notices);
        let shown = shown.into_iter().flatten().flatten();
        self.cleared.revoke(shown.chain(additional), env.now);
        if let Some(mut latest) = self.latest.clone() {
            latest.game_activity_notices = Some(Vec::new());
            let context = self.context.clone();
            self.update(env, latest, self.area, Some(&context));
        }
    }

    /// `area` is the visible part of the game; without one the overlay is on
    /// the primary screen. `context` is "desktop" or "game:" with its id.
    pub fn update(
        &mut self,
        env: &Env,
        mut next: Snapshot,
        area: Option<Rect>,
        context: Option<&str>,
    ) {
        next.game_activity_notices = Some(self.cleared.current(&next, env.now));
        // A policy of the windows themselves, not only of their pages.
        let passive = compatible(&next);
        if passive != self.latest.as_ref().is_some_and(compatible) {
            self.remember_position(env);
            self.unlocked = false;
            self.close_composer();
            self.hide(Surface::Actions);
            self.hide_notifications();
            self.hide_chat();
            self.set_click_through(true);
        }
        if passive {
            next.voice_overlay_clickable_actions = Some(false);
            next.voice_overlay_notification_actions = Some(false);
            next.voice_overlay_chat_actions = Some(false);
            next.voice_overlay_chat_compose = Some(false);
        }
        self.drop_stale_state(&next);

        let game = next.is_game();
        let context = context.map(str::to_owned).unwrap_or_else(|| {
            let same = if game { &self.context } else { DESKTOP };
            same.to_owned()
        });
        let context_changed = context != self.context;
        let corner_changed = self
            .latest
            .as_ref()
            .is_some_and(|latest| latest.position != next.position);
        let geometry = geometry::calculate(&next, area.unwrap_or(env.work_area), env.now);
        let shows = geometry.as_ref().is_some_and(|g| g.should_show);
        if context_changed {
            self.clear_greetings();
        }
        if context_changed || corner_changed || on(next.voice_overlay_pinned) || !shows {
            self.lock(env);
        }
        if context_changed || self.latest.is_none() {
            self.point = self.layout.get(&context);
            self.context = context;
        }
        if corner_changed && !context_changed {
            // Another corner in the settings takes the dragged place back.
            let removed = self.layout.remove(&self.context);
            self.layout_save_failed = !removed;
            if removed {
                self.point = None;
            }
        }
        if self.unlocked && area.is_some() && area != self.area {
            self.lock(env);
        }
        self.drop_stale_clicks(&next);

        self.latest = Some(next);
        self.schedule_notices(env);
        self.effects.push(Effect::Media {
            revoke: context_changed,
        });
        self.area = area;
        self.refresh_composer(env);
        if !shows {
            self.lock(env);
            self.hide(Surface::Actions);
            self.hide_notifications();
            self.hide_chat();
            self.set_click_through(true);
            self.hide_hud();
            return;
        }
        if self.failed[slot(Surface::Hud)] {
            return;
        }
        if self.window(Surface::Hud).is_none()
            && let Some(rect) = self.default_place(env)
        {
            self.click_through = true;
            self.open(Surface::Hud, rect, Vec::new());
        }
        self.deliver_hud(env);
    }

    /// What the last snapshot started and this one no longer allows.
    fn drop_stale_state(&mut self, next: &Snapshot) {
        let latest = self.latest.as_ref();
        let other_room = latest.is_some_and(|l| l.go_live_session != next.go_live_session);
        if !on(next.voice_overlay_go_live)
            || !on(next.go_live_eligible)
            || next.go_live_session.is_none()
            || other_room
        {
            self.go_live.dismiss();
            self.go_live_at = None;
        }
        if !next.enabled {
            self.clear_greetings();
            self.failed[slot(Surface::Hud)] = false;
        }
        // Turning a feature off and on is how a failed window is tried again.
        let wanted = next.enabled && on(next.voice_overlay_quick_actions);
        self.failed[slot(Surface::Actions)] &= wanted;
        let wanted = next.enabled
            && on(next.voice_overlay_notifications)
            && on(next.voice_overlay_notification_actions)
            && next.notification_action_session.is_some();
        self.failed[slot(Surface::Notifications)] &= wanted;
        let wanted = next.enabled
            && on(next.voice_overlay_chat)
            && on(next.voice_overlay_chat_actions)
            && next.chat_action_session.is_some();
        self.failed[slot(Surface::Chat)] &= wanted;
    }

    fn drop_stale_clicks(&mut self, next: &Snapshot) {
        let ids = next.notification_reply_ids.as_deref().unwrap_or_default();
        self.reply.take_if(|(request, _)| {
            next.notification_reply_session.as_ref() != Some(&request.session)
                || !ids.contains(&request.notification)
        });
        self.inbox
            .take_if(|click| next.notification_action_session.as_ref() != Some(&click.session));
        self.chat
            .take_if(|click| next.chat_action_session.as_ref() != Some(&click.session));
        self.blocked_session
            .take_if(|blocked| next.chat_compose_session.as_ref() != Some(blocked));
        let granted = |session: &String| grants_composer(next, session);
        if !self.composing.as_ref().is_none_or(granted) {
            self.close_composer();
        }
    }

    fn schedule_notices(&mut self, env: &Env) {
        let notices = self.latest.as_ref();
        let notices = notices.map(|latest| self.cleared.current(latest, env.now));
        self.notices_at = notices
            .into_iter()
            .flatten()
            .map(|notice| notice.expires_at)
            .min();
    }

    fn default_place(&self, env: &Env) -> Option<Rect> {
        let size = self.geometry(env)?.rect;
        let bounds = self.bounds(env);
        let (x, y) = match self.point {
            Some(point) => geometry::restore((point.x, point.y), size, bounds),
            None => geometry::constrain((size.x, size.y), size, bounds),
        };
        Some(Rect { x, y, ..size })
    }

    fn deliver_hud(&mut self, env: &Env) {
        let content = |latest: &Snapshot| latest.has_content(env.now);
        if !self.latest.as_ref().is_some_and(content) {
            self.hide_hud();
            return;
        }
        if !self.is_ready(Surface::Hud) {
            return;
        }
        let shows = self.geometry(env).is_some_and(|g| g.should_show);
        let place = self.default_place(env).filter(|_| shows);
        let Some((mut rect, before)) = place.zip(self.window(Surface::Hud).map(|w| w.rect)) else {
            self.set_click_through(true);
            self.hide_hud();
            return;
        };
        if self.unlocked {
            (rect.x, rect.y) = (before.x, before.y);
        }
        self.place(Surface::Hud, rect);
        // Drawn before it is seen again.
        let first = self.hud_page(env);
        if let Some(page) = first.clone() {
            self.page(Surface::Hud, page);
        }
        self.show(Surface::Hud);
        self.effects.push(Effect::Media { revoke: false });
        self.greet(env);
        let second = self.hud_page(env);
        if second != first {
            self.send_hud(env);
        }
        self.update_actions();
        self.update_notifications(env);
        self.update_chat(env);
    }

    fn greet(&mut self, env: &Env) {
        let Some(latest) = &self.latest else { return };
        let duration = latest.overlay_notification_duration_ms;
        let welcome = on(latest.voice_overlay_welcome);
        let shown = self
            .welcome
            .shown(&self.context, welcome, env.now, duration);
        if let Some(greeting) = shown {
            self.welcome_at.get_or_insert(greeting.expires_at);
        }
        let eligible = latest.is_game()
            && self.context.starts_with("game:")
            && on(latest.voice_overlay_go_live)
            && on(latest.go_live_eligible)
            && latest.go_live_session.is_some();
        let shown = self
            .go_live
            .shown(&self.context, eligible, env.now, duration);
        if let Some(greeting) = shown
            && self.go_live_at.is_none()
        {
            self.go_live_session.clone_from(&latest.go_live_session);
            self.go_live_at = Some(greeting.expires_at);
        }
    }

    // --- The buttons, each in a small window of its own ---

    fn update_actions(&mut self) {
        let passive = self.latest.as_ref().is_some_and(compatible);
        self.set_click_through(passive || !self.unlocked);
        let usable = self.actions_available() && self.may_click();
        let hud = self.window(Surface::Hud).map(|window| window.rect);
        let Some(hud) = hud.filter(|_| usable && !self.failed[slot(Surface::Actions)]) else {
            self.hide(Surface::Actions);
            return;
        };
        let rect = Rect {
            x: hud.x + hud.width - 96.0,
            y: hud.y + hud.height - 48.0,
            width: 88.0,
            height: 40.0,
        };
        if self.window(Surface::Actions).is_none() {
            let round = (40.0, 40.0);
            let regions = vec![region(0.0, 0.0, round), region(48.0, 0.0, round)];
            self.open(Surface::Actions, rect, regions);
        }
        if let Some(latest) = self
            .latest
            .as_ref()
            .filter(|_| self.is_ready(Surface::Actions))
        {
            let page = payload::voice_actions(latest, self.unlocked);
            self.place(Surface::Actions, rect);
            self.page(Surface::Actions, page);
            self.show(Surface::Actions);
        }
    }

    fn hide_notifications(&mut self) {
        self.reply = None;
        self.inbox = None;
        self.hide(Surface::Notifications);
    }

    fn update_notifications(&mut self, env: &Env) {
        let usable = self.notifications_available(env);
        let geometry = self.geometry(env).filter(|_| usable);
        let hud = self.window(Surface::Hud).map(|window| window.rect);
        let (Some(geometry), Some(hud), Some(latest)) = (geometry, hud, &self.latest) else {
            self.hide_notifications();
            return;
        };
        #[allow(clippy::cast_precision_loss)]
        let height = BUTTON.1 + geometry.notification_rows as f64 * 32.0;
        let rect = Rect {
            x: hud.x + hud.width - INSET - BUTTON.0,
            y: hud.y + hud.height - INSET - geometry.actions_height - height,
            width: BUTTON.0,
            height,
        };
        let allowed = latest.notification_reply_ids.as_deref().unwrap_or_default();
        let rows = latest.notifications.iter().flatten();
        let buttons: Vec<_> = rows
            .take(geometry.notification_rows)
            .enumerate()
            .filter(|(_, item)| allowed.contains(&item.id))
            .map(|(row, item)| ReplyButton {
                id: item.id.clone(),
                row,
            })
            .collect();
        let page = payload::notification_actions(latest, &buttons);
        let replies = buttons
            .iter()
            .map(|button| region(0.0, regions::reply_top(button.row), BUTTON));
        let regions: Vec<_> = std::iter::once(region(0.0, 0.0, BUTTON))
            .chain(replies)
            .collect();
        if self.window(Surface::Notifications).is_none() {
            self.open(Surface::Notifications, rect, regions.clone());
        }
        if self.is_ready(Surface::Notifications) {
            self.place(Surface::Notifications, rect);
            self.shape(Surface::Notifications, regions);
            self.page(Surface::Notifications, page);
            self.show(Surface::Notifications);
        }
    }

    fn hide_chat(&mut self) {
        self.chat = None;
        self.close_composer();
        if self.visible(Surface::Chat) {
            self.page(Surface::Chat, payload::chat_actions_off());
            self.hide(Surface::Chat);
        }
    }

    fn update_chat(&mut self, env: &Env) {
        let usable = self.chat_available(env);
        let expanded = self.compose_session(env).is_some();
        let hud = self.window(Surface::Hud).map(|window| window.rect);
        let (Some(hud), Some(latest)) = (hud.filter(|_| usable), &self.latest) else {
            self.hide_chat();
            return;
        };
        let page = payload::chat_actions(latest, expanded);
        let width = if expanded { 184.0 } else { BUTTON.0 };
        // In the header of the upper panel.
        let rect = Rect {
            x: hud.x + hud.width - INSET - width,
            y: hud.y + INSET,
            width,
            height: BUTTON.1,
        };
        if self.window(Surface::Chat).is_none() {
            self.open(Surface::Chat, rect, chat_regions(expanded));
        }
        if self.is_ready(Surface::Chat) {
            if self.composing.is_some()
                && self.compose_session(env).map(str::to_owned) != self.composing
            {
                self.close_composer();
            }
            self.place(Surface::Chat, rect);
            self.shape(Surface::Chat, chat_regions(expanded));
            self.page(Surface::Chat, page);
            self.show(Surface::Chat);
        }
    }

    // --- News of the windows ---

    /// The window's page listens to its updates.
    pub fn ready(&mut self, env: &Env, id: Id) {
        if !self.is_current(id) {
            return;
        }
        if let Some(window) = self.window_mut(id.surface) {
            window.ready = true;
        }
        match id.surface {
            Surface::Hud => {
                self.effects.push(Effect::Media { revoke: false });
                self.deliver_hud(env);
            }
            Surface::Actions => self.update_actions(),
            Surface::Notifications => self.update_notifications(env),
            Surface::Chat => self.update_chat(env),
            Surface::Composer => self.show_composer(env),
        }
    }

    /// Another document is in the window. The first one is no news.
    pub fn reloaded(&mut self, env: &Env, id: Id) {
        let listened = self.is_current(id) && self.is_ready(id.surface);
        if !listened {
            return;
        }
        if id.surface == Surface::Hud {
            if let Some(window) = self.window_mut(Surface::Hud) {
                window.ready = false;
            }
            self.effects.push(Effect::Media { revoke: true });
        } else {
            self.failed(env, id);
        }
    }

    /// The window could not be made, shaped or loaded, its page crashed, or
    /// it was closed from outside.
    pub fn failed(&mut self, env: &Env, id: Id) {
        if !self.is_current(id) {
            return;
        }
        match id.surface {
            Surface::Hud => {
                self.close(env);
                self.failed[slot(Surface::Hud)] = true;
                return;
            }
            Surface::Composer => {
                self.close_composer();
                return;
            }
            Surface::Actions => {}
            Surface::Notifications => {
                self.inbox = None;
                self.reply = None;
            }
            Surface::Chat => {
                self.chat = None;
                self.close_composer();
            }
        }
        self.failed[slot(id.surface)] = true;
        self.drop_window(id.surface);
        self.send_hud(env);
    }

    pub fn close(&mut self, env: &Env) {
        self.failed[slot(Surface::Hud)] = false;
        self.effects.push(Effect::Media { revoke: true });
        self.lock(env);
        self.hide_notifications();
        self.hide_chat();
        for surface in [Surface::Actions, Surface::Notifications, Surface::Chat] {
            self.drop_window(surface);
        }
        self.point = None;
        self.clear_greetings();
        self.latest = None;
        self.notices_at = None;
        self.area = None;
        self.click_through = true;
        self.drop_window(Surface::Hud);
    }

    // --- Clicks. Each one names the session it was drawn for. ---

    /// The latest snapshot, when `id` is a window that is seen.
    fn from(&self, id: Id) -> Option<&Snapshot> {
        self.latest
            .as_ref()
            .filter(|_| self.is_current(id) && self.visible(id.surface))
    }

    fn first_button_hit(&self, env: &Env, surface: Surface) -> bool {
        self.window(surface)
            .zip(env.cursor)
            .is_some_and(|(window, cursor)| regions::first_button(cursor, window.rect))
    }

    pub fn voice_action(&mut self, env: &Env, id: Id, action: &Value, session: &Value) -> bool {
        let may_ask = match id.surface {
            Surface::Actions => true,
            Surface::Hud => self.unlocked,
            _ => false,
        };
        let granted = self.from(id).filter(|_| may_ask);
        let granted = granted.and_then(|s| s.voice_action_session.clone());
        let Some(granted) = granted.filter(|granted| session.as_str() == Some(granted)) else {
            return false;
        };
        let hud = self.window(Surface::Hud).map(|window| window.rect);
        let hit = env.cursor.zip(hud).and_then(|(cursor, hud)| {
            regions::voice_action(cursor, hud)
                .map(VoiceAction::name)
                .filter(|hit| action.as_str() == Some(hit))
        });
        let Some(hit) = hit.filter(|_| {
            self.actions_available()
                && self.may_click()
                && env.now - self.clicked_voice >= CLICK_GAP
        }) else {
            return false;
        };
        self.clicked_voice = env.now;
        self.effects.push(Effect::Main(
            "overlay-voice-action",
            json!({ "action": hit, "session": granted }),
        ));
        true
    }

    pub fn open_inbox(&mut self, env: &Env, id: Id, session: &Value) -> bool {
        let granted = self
            .from(id)
            .filter(|_| id.surface == Surface::Notifications);
        let granted = granted.and_then(|s| s.notification_action_session.clone());
        let Some(session) = granted.filter(|granted| session.as_str() == Some(granted)) else {
            return false;
        };
        if !self.notifications_available(env)
            || !self.first_button_hit(env, Surface::Notifications)
            || env.now - self.clicked_inbox < CLICK_GAP
        {
            return false;
        }
        self.clicked_inbox = env.now;
        self.effects.push(Effect::Main(
            "overlay-open-inbox",
            json!({ "session": session }),
        ));
        self.inbox = Some(Pending {
            session,
            expires_at: env.now + CLICK_LIFE,
        });
        true
    }

    /// The main window has checked the account again. One answer per click.
    pub fn confirm_inbox(&mut self, env: &Env, session: &Value) -> bool {
        let accepted = self.inbox.take().is_some_and(|click| {
            let granted = self
                .latest
                .as_ref()
                .and_then(|s| s.notification_action_session.as_ref());
            click.expires_at >= env.now
                && session.as_str() == Some(&click.session)
                && granted == Some(&click.session)
                && self.visible(Surface::Notifications)
                && self.notifications_available(env)
        });
        self.focus_main_if(accepted)
    }

    fn focus_main_if(&mut self, accepted: bool) -> bool {
        if accepted {
            self.effects.push(Effect::FocusMain);
        }
        accepted
    }

    fn reply_available(&self, env: &Env, request: &ReplyRequest) -> bool {
        let Some(latest) = &self.latest else {
            return false;
        };
        let rows = self.geometry(env).map_or(0, |g| g.notification_rows);
        let allowed = latest.notification_reply_ids.as_ref();
        self.notifications_available(env)
            && latest.notification_reply_session.as_ref() == Some(&request.session)
            && allowed.is_some_and(|ids| ids.contains(&request.notification))
            && latest
                .notifications
                .iter()
                .flatten()
                .take(rows)
                .any(|item| {
                    item.id == request.notification
                        && matches!(item.category, Category::Mention | Category::Reply)
                })
    }

    pub fn prepare_reply(&mut self, env: &Env, id: Id, raw: &Value) -> bool {
        let Some(request) = ReplyRequest::parse(raw) else {
            return false;
        };
        let Some(latest) = self
            .from(id)
            .filter(|_| id.surface == Surface::Notifications)
        else {
            return false;
        };
        let rows = self.geometry(env).map_or(0, |g| g.notification_rows);
        let window = self.window(Surface::Notifications).map(|w| w.rect);
        let row = env
            .cursor
            .zip(window)
            .and_then(|(cursor, window)| regions::reply_row(cursor, window, rows));
        let hit = row.and_then(|row| latest.notifications.as_ref()?.get(row));
        if hit.is_none_or(|item| item.id != request.notification)
            || !self.reply_available(env, &request)
            || env.now - self.clicked_reply < CLICK_GAP
        {
            return false;
        }
        self.clicked_reply = env.now;
        self.effects.push(Effect::Main(
            "overlay-prepare-notification-reply",
            request.page(),
        ));
        self.reply = Some((request, env.now + CLICK_LIFE));
        true
    }

    pub fn confirm_reply(&mut self, env: &Env, raw: &Value) -> bool {
        let pending = self.reply.take();
        let accepted = pending.is_some_and(|(request, expires_at)| {
            expires_at >= env.now
                && ReplyRequest::parse(raw).as_ref() == Some(&request)
                && self.visible(Surface::Notifications)
                && self.reply_available(env, &request)
        });
        self.focus_main_if(accepted)
    }

    pub fn open_chat(&mut self, env: &Env, id: Id, session: &Value) -> bool {
        let granted = self.from(id).filter(|_| id.surface == Surface::Chat);
        let granted = granted.and_then(|s| s.chat_action_session.clone());
        let Some(session) = granted.filter(|granted| session.as_str() == Some(granted)) else {
            return false;
        };
        if !self.chat_available(env)
            || !self.first_button_hit(env, Surface::Chat)
            || env.now - self.clicked_chat < CLICK_GAP
        {
            return false;
        }
        self.clicked_chat = env.now;
        self.effects.push(Effect::Main(
            "overlay-open-chat",
            json!({ "session": session }),
        ));
        self.chat = Some(Pending {
            session,
            expires_at: env.now + CLICK_LIFE,
        });
        true
    }

    pub fn confirm_chat(&mut self, env: &Env, session: &Value) -> bool {
        let accepted = self.chat.take().is_some_and(|click| {
            let granted = self
                .latest
                .as_ref()
                .and_then(|s| s.chat_action_session.as_ref());
            click.expires_at >= env.now
                && session.as_str() == Some(&click.session)
                && granted == Some(&click.session)
                && self.visible(Surface::Chat)
                && self.chat_available(env)
        });
        self.focus_main_if(accepted)
    }

    // --- The composer: the one window that takes the keyboard ---

    pub fn open_composer(&mut self, env: &Env, id: Id, session: &Value) -> bool {
        let asked = self.from(id).is_some() && id.surface == Surface::Chat;
        let granted = self.compose_session(env).filter(|_| asked);
        let Some(session) = granted
            .filter(|granted| session.as_str() == Some(granted))
            .map(str::to_owned)
        else {
            return false;
        };
        if !self.first_button_hit(env, Surface::Chat) || env.now - self.clicked_compose < CLICK_GAP
        {
            return false;
        }
        self.clicked_compose = env.now;
        let hud = self.window(Surface::Hud).map(|window| window.rect);
        let Some(hud) = hud.filter(|_| self.blocked_session.as_ref() != Some(&session)) else {
            return false;
        };
        if let Some(open) = &self.composing {
            if *open != session {
                self.close_composer();
                return false;
            }
            if self.is_ready(Surface::Composer) {
                self.focus_composer();
            }
            return true;
        }
        let area = self.bounds(env);
        let (width, height) = (area.width.clamp(1.0, 360.0), area.height.clamp(1.0, 280.0));
        let size = region(0.0, 0.0, (width, height));
        let corner = (hud.x + hud.width - width, hud.y + hud.height - height);
        let (x, y) = geometry::constrain(corner, size, area);
        self.used_requests.clear();
        self.composing = Some(session);
        self.open(Surface::Composer, Rect { x, y, ..size }, Vec::new());
        true
    }

    fn focus_composer(&mut self) {
        if let Some(window) = self.window_mut(Surface::Composer) {
            window.visible = true;
            let effect = Effect::ShowFocused(window.id);
            self.effects.push(effect);
        }
    }

    /// False when the composer's session is over, and it with it.
    fn refresh_composer(&mut self, env: &Env) -> bool {
        let Some(session) = self.composing.clone() else {
            return false;
        };
        let granted = self.compose_session(env) == Some(session.as_str());
        let Some(latest) = self.latest.as_ref().filter(|_| granted) else {
            self.close_composer();
            return false;
        };
        let page = payload::composer(latest, &session);
        self.page(Surface::Composer, page);
        true
    }

    fn show_composer(&mut self, env: &Env) {
        if self.refresh_composer(env) {
            self.focus_composer();
        }
    }

    /// A closed composer's session does not open another one.
    fn close_composer(&mut self) {
        self.used_requests.clear();
        if let Some(send) = self.sending.take() {
            let _ = send.answer.send("unavailable");
        }
        self.drop_window(Surface::Composer);
        if let Some(session) = self.composing.take() {
            self.effects.push(Effect::Main(
                "overlay-chat-composer-closed",
                json!({ "session": session }),
            ));
            self.blocked_session = Some(session);
        }
    }

    /// Hands the text to the main window, which has five seconds to say what
    /// became of it.
    pub fn send_chat(&mut self, env: &Env, id: Id, raw: &Value) -> oneshot::Receiver<&'static str> {
        let (answer, receiver) = oneshot::channel();
        match self.check_chat(env, id, raw) {
            Err(refused) => {
                let _ = answer.send(refused);
            }
            Ok((session, request, text)) => {
                self.used_requests.insert(request.clone());
                self.effects.push(Effect::Main(
                    "overlay-chat-send",
                    json!({ "session": session, "requestId": request, "text": text }),
                ));
                self.sending = Some(ChatSend {
                    session,
                    request,
                    answer,
                    expires_at: env.now + SEND_LIMIT,
                });
            }
        }
        receiver
    }

    fn check_chat(
        &self,
        env: &Env,
        id: Id,
        raw: &Value,
    ) -> Result<(String, String, String), &'static str> {
        let current = self.from(id).is_some() && id.surface == Surface::Composer;
        let granted = self.compose_session(env).filter(|_| current);
        let granted = granted.ok_or("unavailable")?;
        let [session, request, text] =
            exact(raw, ["session", "requestId", "text"]).ok_or("failed")?;
        let request = token(request, 128).ok_or("failed")?;
        let writable = |c: char| !c.is_control() || c == '\t' || c == '\n';
        let text = text
            .as_str()
            .filter(|text| !blank(text) && text.encode_utf16().count() <= MAX_MESSAGE)
            .filter(|text| text.chars().all(writable))
            .ok_or("failed")?;
        let session = session
            .as_str()
            .filter(|session| *session == granted && self.composing.as_deref() == Some(session))
            .ok_or("failed")?;
        if self.used_requests.contains(request)
            || self.used_requests.len() >= MAX_SENDS
            || self.sending.is_some()
        {
            return Err("unavailable");
        }
        Ok((session.into(), request.into(), text.into()))
    }

    pub fn resolve_chat(&mut self, env: &Env, raw: &Value) -> bool {
        let Some([session, request, result]) = exact(raw, ["session", "requestId", "result"])
        else {
            return false;
        };
        let known = ["sent", "failed", "unavailable"];
        let result = known.into_iter().find(|r| result.as_str() == Some(r));
        let granted = self.compose_session(env);
        let matches = |send: &ChatSend| {
            session.as_str() == Some(&send.session)
                && request.as_str() == Some(&send.request)
                && granted == Some(&send.session)
                && self.composing.as_ref() == Some(&send.session)
        };
        let Some(result) = result.filter(|_| self.sending.as_ref().is_some_and(matches)) else {
            return false;
        };
        self.sending
            .take()
            .is_some_and(|send| send.answer.send(result).is_ok())
    }

    /// The composer closes itself, and only for its own session.
    pub fn close_chat(&mut self, id: Id, session: &Value) -> bool {
        let latest = self.latest.as_ref();
        let granted = latest.and_then(|s| s.chat_compose_session.as_deref());
        let own = self.is_current(id)
            && id.surface == Surface::Composer
            && session.as_str().is_some()
            && session.as_str() == self.composing.as_deref()
            && session.as_str() == granted;
        if own {
            self.close_composer();
        }
        own
    }
}

#[cfg(test)]
#[path = "hud_tests.rs"]
mod tests;
