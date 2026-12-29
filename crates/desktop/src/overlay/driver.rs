//! Joins the overlay's parts to each other, to Windows and to the pages.
//!
//! The parts only say what should happen. Each call changes them under one
//! lock, and what follows waits in a queue for the main thread, which works
//! it off without the lock: making a window lets other calls in.
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::Value;
use tauri::ipc::Channel;
use tauri::{AppHandle, Manager};
use tokio::sync::oneshot;
use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Environment;

use super::contract::{Snapshot, on};
use super::controller::{Controller, Target};
use super::hud::{Effect, Env, Hud, Id};
use super::layout::Layout;
use super::media_broker::{Broker, Side, World};
use super::rehearsal::Rehearsal;
use super::shortcut::{Shortcut, System};
use super::{panes, places};
use crate::bounds::{Rect, Screen};
use crate::foreground::{GameWindow, Tracker};
use crate::identity::Identity;
use crate::{Shell, games, window};

/// One event for a page. The adapter hands it to the channel's listeners.
#[derive(Clone, Serialize)]
pub struct Message {
    channel: &'static str,
    value: Value,
}

pub type Page = Channel<Message>;

enum Step {
    Window(Effect),
    Page(Id, Message),
    Main(Message),
}

struct Core {
    hud: Hud,
    broker: Broker,
    controller: Controller,
    shortcut: Shortcut<System>,
    /// What the main window's page published last.
    policy: Option<Snapshot>,
    main: Option<Page>,
    pages: HashMap<Id, Page>,
    steps: VecDeque<Step>,
    /// The game that was in front before the message field took its place.
    game: Option<GameWindow>,
    /// The moment `tick` is planned for.
    alarm: Option<i64>,
    disposed: bool,
}

pub struct Overlay {
    core: Mutex<Core>,
    layout: Arc<Layout>,
    tracker: Tracker,
    /// Test runs: what stands for the pointer and the window in front.
    rehearsal: Option<Rehearsal>,
    own_program: String,
    app: OnceLock<AppHandle>,
    busy: AtomicBool,
}

/// For a page: a member of the pair the video goes between.
#[derive(Clone, Copy)]
pub enum Caller {
    Main,
    Overlay(Id),
}

fn world(core: &Core, now: i64) -> World {
    let policy = core.policy.as_ref();
    World {
        now,
        overlay: core.hud.media_window(),
        cameras: policy.is_some_and(|p| on(p.voice_overlay_video)),
        screens: policy.is_some_and(|p| on(p.voice_overlay_streams)),
        enabled: policy.is_some_and(|p| p.enabled),
    }
}

fn now() -> i64 {
    let time = SystemTime::now().duration_since(UNIX_EPOCH);
    time.map_or(0, |time| {
        i64::try_from(time.as_millis()).unwrap_or(i64::MAX)
    })
}

impl Overlay {
    pub fn new(identity: &Identity) -> Self {
        let layout = Arc::new(Layout::new(identity.overlay.clone()));
        let own_program = std::env::current_exe()
            .ok()
            .and_then(|path| path.to_str().map(games::normalized))
            .unwrap_or_default();
        let system = identity
            .hooks
            .clone()
            .map_or(System::Windows, System::Rehearsal);
        Self {
            core: Mutex::new(Core {
                hud: Hud::new(Arc::clone(&layout)),
                broker: Broker::default(),
                controller: Controller::default(),
                shortcut: Shortcut::new(system),
                policy: None,
                main: None,
                pages: HashMap::new(),
                steps: VecDeque::new(),
                game: None,
                alarm: None,
                disposed: false,
            }),
            layout,
            tracker: Tracker::new(),
            rehearsal: identity.hooks.clone().map(Rehearsal::new),
            own_program,
            app: OnceLock::new(),
            busy: AtomicBool::new(false),
        }
    }

    /// Before the first window: from here on the overlay can work. Runs on
    /// the main thread.
    pub fn connect(&self, app: &AppHandle, env: ICoreWebView2Environment) {
        panes::connect(app, env);
        if self.app.set(app.clone()).is_err() {
            return;
        }
        if let Some(rehearsal) = &self.rehearsal {
            rehearsal.follow(app);
        }
        let (app, mut front) = (app.clone(), self.tracker.subscribe());
        tauri::async_runtime::spawn(async move {
            while front.changed().await.is_ok() {
                on_main(&app, |overlay, _| overlay.front_changed());
            }
        });
    }

    fn core(&self) -> MutexGuard<'_, Core> {
        self.core.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Runs `work`, then sends on their way the things it caused. None before
    /// the shell is up and after it began to end.
    fn with<T>(&self, work: impl FnOnce(&mut Core, &Env) -> T) -> Option<T> {
        let app = self.app.get()?;
        let env = self.env(app)?;
        let mut core = self.core();
        if core.disposed {
            return None;
        }
        let result = work(&mut core, &env);
        self.settle(app, &mut core, &env);
        Some(result)
    }

    fn yes(&self, work: impl FnOnce(&mut Core, &Env) -> bool) -> bool {
        self.with(work).unwrap_or(false)
    }

    fn env(&self, app: &AppHandle) -> Option<Env> {
        let primary = app.primary_monitor().ok().flatten();
        let primary = window::screen(&primary.or_else(|| {
            let all = app.available_monitors().ok()?;
            all.into_iter().next()
        })?);
        let cursor = match &self.rehearsal {
            Some(rehearsal) => rehearsal.cursor(),
            None => panes::cursor().and_then(|at| places::point(&window::screens(app), at)),
        };
        Some(Env {
            now: now(),
            work_area: primary.to_saved(primary.work_area),
            cursor,
        })
    }

    fn settle(&self, app: &AppHandle, core: &mut Core, env: &Env) {
        let mut media = None;
        for effect in core.hud.take_effects() {
            match effect {
                Effect::Media { revoke } => media = Some(revoke || media == Some(true)),
                effect => {
                    if let Effect::Close(id) = effect {
                        core.pages.remove(&id);
                    }
                    core.steps.push_back(Step::Window(effect));
                }
            }
        }
        if let Some(revoke) = media {
            let world = world(core, env.now);
            if revoke {
                core.broker.revoke(&world);
            } else {
                core.broker.refresh(&world);
            }
        }
        let player = core.hud.media_window().map(|(id, _)| id);
        for event in core.broker.take_events() {
            let message = Message {
                channel: event.channel,
                value: event.value,
            };
            match (event.to, player) {
                (Side::Main, _) => core.steps.push_back(Step::Main(message)),
                (Side::Overlay, Some(id)) => core.steps.push_back(Step::Page(id, message)),
                (Side::Overlay, None) => {}
            }
        }
        if !core.controller.watches() {
            self.tracker.stop();
        } else if self.rehearsal.is_none() {
            self.tracker.start();
        }
        self.set_alarm(app, core, env.now);
        if !core.steps.is_empty() {
            on_main(app, |overlay, app| overlay.carry_out(app));
        }
    }

    fn set_alarm(&self, app: &AppHandle, core: &mut Core, now: i64) {
        let next = core.hud.next_deadline();
        if core.alarm == next {
            return;
        }
        core.alarm = next;
        let Some(at) = next else { return };
        let wait = Duration::from_millis(u64::try_from(at - now).unwrap_or(0));
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(wait).await;
            on_main(&app, move |overlay, _| {
                if overlay.core().alarm != Some(at) {
                    return;
                }
                overlay.with(|core, env| {
                    core.alarm = None;
                    core.hud.tick(env);
                });
            });
        });
    }

    // --- What the queue holds ---

    fn carry_out(&self, app: &AppHandle) {
        if self.busy.swap(true, Ordering::SeqCst) {
            // Called from within a step; the loop below goes on with it.
            return;
        }
        loop {
            let Some(step) = self.core().steps.pop_front() else {
                break;
            };
            self.step(app, step);
        }
        self.busy.store(false, Ordering::SeqCst);
    }

    fn step(&self, app: &AppHandle, step: Step) {
        let to_page = |id: Id, message: Message| {
            let page = self.core().pages.get(&id).cloned();
            // An error means that the window is gone.
            let _ = page.map(|page| page.send(message));
        };
        let to_main = |message: Message| {
            let page = self.core().main.clone();
            let _ = page.map(|page| page.send(message));
        };
        match step {
            Step::Page(id, message) => to_page(id, message),
            Step::Main(message) => to_main(message),
            Step::Window(effect) => match effect {
                Effect::Page(id, value) => to_page(
                    id,
                    Message {
                        channel: "voice-overlay-update",
                        value,
                    },
                ),
                Effect::Main(channel, value) => to_main(Message { channel, value }),
                Effect::FocusMain => window::show(app),
                Effect::Open { id, rect, regions } => {
                    if let Err(error) = panes::open(app, id, rect, regions) {
                        eprintln!("[overlay] no window: {error}");
                        self.failed(id);
                    }
                }
                Effect::Close(id) => panes::close(app, id),
                Effect::Place(id, rect) => panes::place(app, id, rect),
                Effect::Shape(id, regions) => panes::shape(app, id, regions),
                Effect::Show(id) => panes::show(app, id),
                Effect::ShowFocused(id) => panes::show_focused(app, id),
                Effect::Hide(id) => panes::hide(app, id),
                Effect::ClickThrough(id, on) => panes::click_through(app, id, on),
                // Taken out in `settle`.
                Effect::Media { .. } => {}
            },
        }
    }

    // --- Over which game ---

    /// Our own message field in front of the game hides nothing: the game it
    /// was opened over still counts.
    fn front(&self, core: &mut Core) -> Option<GameWindow> {
        let front = match &self.rehearsal {
            Some(rehearsal) => rehearsal.front(),
            None => self.tracker.current(),
        };
        let own = |front: &GameWindow| games::normalized(&front.executable) == self.own_program;
        if core.hud.composer().is_none() || !front.as_ref().is_some_and(own) {
            core.game = front;
        }
        core.game.clone()
    }

    fn render(&self, core: &mut Core, env: &Env) {
        let screens: Vec<Screen> = self.app.get().map(window::screens).unwrap_or_default();
        let front = self.front(core).filter(|_| core.controller.watches());
        let front = front.and_then(|front| {
            let area = places::visible(&screens, front.area)?;
            Some((games::normalized(&front.executable), area))
        });
        let front = front.as_ref().map(|(path, area)| (path.as_str(), *area));
        if let Some(shown) = core.controller.shown(env.now, front) {
            core.hud
                .update(env, shown.snapshot, shown.area, shown.context.as_deref());
        }
    }

    /// Reads which games the person allows, for the controller's `turn`.
    fn load_targets(&self, turn: Option<u64>) {
        let (Some(turn), Some(app)) = (turn, self.app.get().cloned()) else {
            return;
        };
        tauri::async_runtime::spawn(async move {
            let games = app.state::<Shell>().games.clone();
            let found = games.overlay_targets().await.unwrap_or_else(|error| {
                eprintln!("[overlay] no games: {error}");
                Vec::new()
            });
            let targets = found.into_iter().map(|(id, path)| Target { id, path });
            let targets = targets.collect();
            on_main(&app, move |overlay, _| {
                overlay.with(|core, env| {
                    core.controller.loaded(turn, targets);
                    overlay.render(core, env);
                });
            });
        });
    }

    pub fn front_changed(&self) {
        self.with(|core, env| self.render(core, env));
    }

    /// The person allowed or removed a game, or took a permission back.
    /// From any thread.
    pub fn games_changed(&self) {
        if let Some(app) = self.app.get() {
            on_main(app, |overlay, _| overlay.read_games());
        }
    }

    fn read_games(&self) {
        let turn = self.with(|core, env| {
            let turn = core.controller.policy_changed(env.now);
            self.render(core, env);
            turn
        });
        self.load_targets(turn.flatten());
    }

    pub fn game_removed(&self, id: &str) {
        self.layout.remove(&format!("game:{id}"));
        self.games_changed();
    }

    // --- The main window's page ---

    /// A new page starts with new windows: one that failed under the page
    /// before it, perhaps in the same crash, is not held against it.
    pub fn subscribe_main(&self, page: Page) {
        self.with(|core, env| core.hud.close(env));
        // Also when there is no screen just now.
        self.core().main = Some(page);
    }

    /// The page is gone, and with it everything it asked for.
    pub fn main_gone(&self) {
        self.with(|core, env| {
            core.main = None;
            core.policy = None;
            core.broker.revoke(&world(core, env.now));
            if let Some(shown) = core.controller.clear() {
                core.hud.update(env, shown.snapshot, None, None);
            }
            core.shortcut.set(&Value::Null);
        });
    }

    /// False when it is no snapshot, or the shortcut could not be let go.
    /// Nothing opens before the client itself is there: the data of the
    /// Electron version may still be on its way in.
    pub fn snapshot(&self, raw: &Value) -> bool {
        let moving = |app: &AppHandle| app.state::<Shell>().old_data.moving();
        if self.app.get().is_none_or(moving) {
            return false;
        }
        let result = self.with(|core, env| {
            let snapshot = Snapshot::parse(raw, env.now)?;
            let passive = snapshot.voice_overlay_compatibility;
            let accepted = passive.is_none_or(|on| core.shortcut.set_suspended(on));
            Some((accepted, self.publish(core, env, snapshot)))
        });
        let Some((accepted, turn)) = result.flatten() else {
            return false;
        };
        self.load_targets(turn);
        accepted
    }

    fn publish(&self, core: &mut Core, env: &Env, snapshot: Snapshot) -> Option<u64> {
        core.policy = Some(snapshot.clone());
        core.broker.refresh(&world(core, env.now));
        let turn = core.controller.set_snapshot(snapshot, env.now);
        self.render(core, env);
        turn
    }

    pub fn clear_notices(&self) {
        let turn = self.with(|core, env| {
            let policy = core.policy.clone();
            let notices = policy
                .as_ref()
                .and_then(|p| p.game_activity_notices.clone());
            core.hud.clear_notices(env, &notices.unwrap_or_default());
            let mut policy = policy?;
            policy.game_activity_notices = Some(Vec::new());
            self.publish(core, env, policy)
        });
        self.load_targets(turn.flatten());
    }

    pub fn set_shortcut(&self, binding: &Value) -> bool {
        self.yes(|core, env| {
            let accepted = core.shortcut.set(binding);
            if binding.is_null() {
                core.hud.lock(env);
            }
            accepted
        })
    }

    pub fn reset_layout(&self) -> bool {
        self.yes(|core, env| core.hud.reset_layout(env))
    }

    pub fn confirm_inbox(&self, session: &Value) -> bool {
        self.yes(|core, env| core.hud.confirm_inbox(env, session))
    }

    pub fn confirm_reply(&self, request: &Value) -> bool {
        self.yes(|core, env| core.hud.confirm_reply(env, request))
    }

    pub fn confirm_chat(&self, session: &Value) -> bool {
        self.yes(|core, env| core.hud.confirm_chat(env, session))
    }

    pub fn resolve_chat(&self, request: &Value) -> bool {
        self.yes(|core, env| core.hud.resolve_chat(env, request))
    }

    pub fn open_lease(&self, lease: &Value) -> bool {
        self.yes(|core, env| core.broker.open(&world(core, env.now), lease))
    }

    pub fn availability(&self) -> Value {
        self.with(|core, env| core.broker.availability(&world(core, env.now)))
            .unwrap_or_default()
    }

    // --- The overlay's pages ---

    /// The page listens now, and gets what it has to show.
    pub fn subscribe(&self, id: Id, page: Page) {
        self.with(|core, env| {
            core.pages.insert(id, page);
            core.hud.ready(env, id);
        });
    }

    pub fn reloaded(&self, id: Id) {
        self.with(|core, env| {
            core.pages.remove(&id);
            core.hud.reloaded(env, id);
        });
    }

    pub fn failed(&self, id: Id) {
        self.with(|core, env| {
            core.pages.remove(&id);
            core.hud.failed(env, id);
        });
    }

    pub fn moved(&self, id: Id, to: (f64, f64)) {
        self.with(|core, env| core.hud.moved(env, id, to));
    }

    /// Where a window that is being dragged has to stay. Asked within a
    /// message of Windows, so it never waits.
    pub fn drag_area(&self) -> Option<Rect> {
        self.core.try_lock().ok()?.hud.drag_area()
    }

    pub fn voice_action(&self, id: Id, action: &Value, session: &Value) -> bool {
        self.yes(|core, env| core.hud.voice_action(env, id, action, session))
    }

    pub fn open_inbox(&self, id: Id, session: &Value) -> bool {
        self.yes(|core, env| core.hud.open_inbox(env, id, session))
    }

    pub fn prepare_reply(&self, id: Id, request: &Value) -> bool {
        self.yes(|core, env| core.hud.prepare_reply(env, id, request))
    }

    pub fn open_chat(&self, id: Id, session: &Value) -> bool {
        self.yes(|core, env| core.hud.open_chat(env, id, session))
    }

    pub fn open_composer(&self, id: Id, session: &Value) -> bool {
        self.yes(|core, env| core.hud.open_composer(env, id, session))
    }

    pub fn close_composer(&self, id: Id, session: &Value) -> bool {
        self.yes(|core, _| core.hud.close_chat(id, session))
    }

    pub fn send_chat(&self, id: Id, request: &Value) -> Option<oneshot::Receiver<&'static str>> {
        self.with(|core, env| core.hud.send_chat(env, id, request))
    }

    /// None when the caller has no part in the video.
    fn side(core: &Core, caller: Caller) -> Option<Side> {
        match caller {
            Caller::Main => Some(Side::Main),
            Caller::Overlay(id) => {
                let (player, _) = core.hud.media_window()?;
                (player == id).then_some(Side::Overlay)
            }
        }
    }

    pub fn send_media(&self, caller: Caller, envelope: &Value) -> bool {
        self.yes(|core, env| {
            let world = world(core, env.now);
            Self::side(core, caller).is_some_and(|side| core.broker.send(&world, side, envelope))
        })
    }

    pub fn viewport(&self, id: Id, viewport: &Value) -> bool {
        self.yes(|core, env| {
            let world = world(core, env.now);
            Self::side(core, Caller::Overlay(id)).is_some()
                && core.broker.viewport(&world, viewport)
        })
    }

    pub fn set_player_ready(&self, id: Id, ready: bool) -> bool {
        self.yes(|core, env| {
            let world = world(core, env.now);
            Self::side(core, Caller::Overlay(id)).is_some() && core.broker.set_ready(&world, ready)
        })
    }

    // --- The rest ---

    fn pressed(&self, id: i32) {
        self.with(|core, env| {
            if core.shortcut.is_current(id) {
                core.hud.toggle_lock(env);
            }
        });
    }

    /// Test runs: the keys were pressed, whatever they are.
    pub fn press(&self) {
        let held = self.core().shortcut.held();
        if let Some(id) = held {
            self.pressed(id);
        }
    }

    /// The shell ends: the windows go, the keys are free again.
    pub fn dispose(&self) {
        self.main_gone();
        self.with(|core, env| {
            core.hud.close(env);
            core.disposed = true;
        });
        self.tracker.dispose();
    }
}

/// The keys were pressed. Runs on the main thread, within a message.
pub fn pressed(id: i32) {
    if let Some(app) = panes::app() {
        app.state::<Shell>().overlay.pressed(id);
    }
}

/// Later, and outside every callback of WebView2, which could not bear a new
/// window. Fails only when the event loop has ended.
pub fn on_main(app: &AppHandle, work: impl FnOnce(&Overlay, &AppHandle) + Send + 'static) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let target = app.clone();
        let _ = app.run_on_main_thread(move || work(&target.state::<Shell>().overlay, &target));
    });
}
