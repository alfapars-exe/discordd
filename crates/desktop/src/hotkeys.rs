//! Push-to-talk and the mute hotkey: which keys are bound, who owns them and
//! what the page hears. Port of electron/hotkey-router.ts, ptt-leases.ts and
//! the state in push-to-talk.ts. Keys are told apart by where they are on the
//! keyboard (scan code), like KeyboardEvent.code.
//!
//! Privacy: a key that is not bound is compared and forgotten. The page gets
//! signals, never a key; nothing here logs one.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use tauri::ipc::Channel;

/// A scan code, with 0xE000 for the keys that have the E0 prefix.
pub type Key = u16;

/// What Electron's table allows. No mouse buttons there either.
pub fn key(code: &str) -> Option<Key> {
    Some(match code {
        "Digit1" => 0x02,
        "Digit2" => 0x03,
        "Digit3" => 0x04,
        "Digit4" => 0x05,
        "Digit5" => 0x06,
        "Digit6" => 0x07,
        "Digit7" => 0x08,
        "Digit8" => 0x09,
        "Digit9" => 0x0A,
        "Digit0" => 0x0B,
        "Minus" => 0x0C,
        "Equal" => 0x0D,
        "Backspace" => 0x0E,
        "Tab" => 0x0F,
        "KeyQ" => 0x10,
        "KeyW" => 0x11,
        "KeyE" => 0x12,
        "KeyR" => 0x13,
        "KeyT" => 0x14,
        "KeyY" => 0x15,
        "KeyU" => 0x16,
        "KeyI" => 0x17,
        "KeyO" => 0x18,
        "KeyP" => 0x19,
        "BracketLeft" => 0x1A,
        "BracketRight" => 0x1B,
        "Enter" => 0x1C,
        "NumpadEnter" => 0xE01C,
        "ControlLeft" => 0x1D,
        "ControlRight" => 0xE01D,
        "KeyA" => 0x1E,
        "KeyS" => 0x1F,
        "KeyD" => 0x20,
        "KeyF" => 0x21,
        "KeyG" => 0x22,
        "KeyH" => 0x23,
        "KeyJ" => 0x24,
        "KeyK" => 0x25,
        "KeyL" => 0x26,
        "Semicolon" => 0x27,
        "Quote" => 0x28,
        "Backquote" => 0x29,
        "ShiftLeft" => 0x2A,
        "Backslash" => 0x2B,
        "KeyZ" => 0x2C,
        "KeyX" => 0x2D,
        "KeyC" => 0x2E,
        "KeyV" => 0x2F,
        "KeyB" => 0x30,
        "KeyN" => 0x31,
        "KeyM" => 0x32,
        "Comma" => 0x33,
        "Period" => 0x34,
        "Slash" => 0x35,
        "NumpadDivide" => 0xE035,
        "ShiftRight" => 0x36,
        "NumpadMultiply" => 0x37,
        "AltLeft" => 0x38,
        "AltRight" => 0xE038,
        "Space" => 0x39,
        "CapsLock" => 0x3A,
        "F1" => 0x3B,
        "F2" => 0x3C,
        "F3" => 0x3D,
        "F4" => 0x3E,
        "F5" => 0x3F,
        "F6" => 0x40,
        "F7" => 0x41,
        "F8" => 0x42,
        "F9" => 0x43,
        "F10" => 0x44,
        "Numpad7" => 0x47,
        "Numpad8" => 0x48,
        "Numpad9" => 0x49,
        "NumpadSubtract" => 0x4A,
        "Numpad4" => 0x4B,
        "Numpad5" => 0x4C,
        "Numpad6" => 0x4D,
        "NumpadAdd" => 0x4E,
        "Numpad1" => 0x4F,
        "Numpad2" => 0x50,
        "Numpad3" => 0x51,
        "Numpad0" => 0x52,
        "NumpadDecimal" => 0x53,
        "F11" => 0x57,
        "F12" => 0x58,
        "MetaLeft" => 0xE05B,
        "MetaRight" => 0xE05C,
        _ => return None,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Signal {
    PttDown,
    PttUp,
    MuteToggle,
}

/// Two independent slots. Push-to-talk follows the key; mute fires once for
/// each press, however long the key repeats.
#[derive(Default)]
struct Router {
    ptt: Option<Key>,
    mute: Option<Key>,
    held: bool,
    /// The bound key went down while an older one still had to come up.
    blocked: bool,
    /// The bound key was down when its owner changed. Until it comes up, no
    /// new owner may speak.
    release: Option<Key>,
    mute_latched: bool,
}

impl Router {
    fn set_ptt(&mut self, key: Option<Key>, new_owner: bool) {
        if new_owner || key != self.ptt {
            if self.held || self.blocked {
                self.release = self.ptt;
            }
            self.held = false;
            self.blocked = false;
        }
        self.ptt = key;
    }

    fn set_mute(&mut self, key: Option<Key>) {
        if key != self.mute {
            self.mute_latched = false;
        }
        self.mute = key;
    }

    fn is_active(&self) -> bool {
        self.ptt.is_some() || self.mute.is_some() || self.release.is_some()
    }

    fn key_down(&mut self, key: Key) -> Vec<Signal> {
        let mut signals = Vec::new();
        if self.ptt == Some(key) {
            if self.release.is_some() {
                self.blocked = true;
            } else if !self.held && !self.blocked {
                self.held = true;
                signals.push(Signal::PttDown);
            }
        }
        if self.mute == Some(key) && !self.mute_latched {
            self.mute_latched = true;
            signals.push(Signal::MuteToggle);
        }
        signals
    }

    fn key_up(&mut self, key: Key) -> Vec<Signal> {
        let mut signals = Vec::new();
        if self.release == Some(key) {
            self.release = None;
        }
        if self.ptt == Some(key) {
            self.blocked = false;
            if self.held {
                self.held = false;
                signals.push(Signal::PttUp);
            }
        }
        if self.mute == Some(key) {
            self.mute_latched = false;
        }
        signals
    }

    /// The bound keys that are down, as far as is known.
    fn waiting(&self) -> Vec<Key> {
        let ptt = self.ptt.filter(|_| self.held || self.blocked);
        let mute = self.mute.filter(|_| self.mute_latched);
        let mut keys: Vec<Key> = [ptt, self.release, mute].into_iter().flatten().collect();
        keys.sort_unstable();
        keys.dedup();
        keys
    }
}

/// In order of importance: a later one may take the key from an earlier one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Group,
    P2p,
    Guild,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LeaseRequest {
    kind: Kind,
    source: String,
    key_code: String,
}

pub const INVALID_LEASE: &str = "Invalid PTT lease.";

impl LeaseRequest {
    pub fn parse(value: Value) -> Result<Self, String> {
        let request: Self = serde_json::from_value(value).map_err(|_| INVALID_LEASE)?;
        let source = request.source.encode_utf16().count();
        let code = &request.key_code;
        let valid = (1..=160).contains(&source)
            && (1..=40).contains(&code.len())
            && code.bytes().all(|b| b.is_ascii_alphanumeric());
        if valid {
            Ok(request)
        } else {
            Err(INVALID_LEASE.into())
        }
    }
}

/// What the page is told.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(
    tag = "type",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
pub enum Event {
    Lease { lease_id: String, pressed: bool },
    PttDown,
    PttUp,
    MuteToggle,
}

struct Lease {
    id: String,
    kind: Kind,
}

#[derive(Default)]
struct State {
    router: Router,
    lease: Option<Lease>,
    page: Option<Channel<Event>>,
    /// A binding is about to be made and the listener must run for it.
    opening: bool,
    disposed: bool,
}

impl State {
    fn send(&self, event: Event) {
        if let Some(page) = &self.page
            && let Err(error) = page.send(event)
        {
            eprintln!("[hotkeys] the page was not told: {error}");
        }
    }

    fn deliver(&self, signals: Vec<Signal>) {
        for signal in signals {
            let pressed = match signal {
                Signal::MuteToggle => {
                    self.send(Event::MuteToggle);
                    continue;
                }
                Signal::PttDown => true,
                Signal::PttUp => false,
            };
            self.send(match &self.lease {
                Some(lease) => Event::Lease {
                    lease_id: lease.id.clone(),
                    pressed,
                },
                None if pressed => Event::PttDown,
                None => Event::PttUp,
            });
        }
    }

    fn end_lease(&mut self) {
        if let Some(lease) = self.lease.take() {
            self.send(Event::Lease {
                lease_id: lease.id,
                pressed: false,
            });
        }
    }
}

/// The half that the listener's thread sees. Signals are sent while the lock
/// is held, so the page hears them in the order they happened; sending only
/// queues a message.
#[derive(Default)]
pub struct Bindings(Mutex<State>);

impl Bindings {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn key_down(&self, key: Key) {
        let mut state = self.lock();
        let signals = state.router.key_down(key);
        state.deliver(signals);
    }

    pub fn key_up(&self, key: Key) {
        let mut state = self.lock();
        let signals = state.router.key_up(key);
        state.deliver(signals);
    }

    /// Whether the keyboard has to be listened to.
    pub fn wanted(&self) -> bool {
        let state = self.lock();
        !state.disposed && (state.opening || state.router.is_active())
    }

    /// The bound keys whose release is still to come.
    pub fn waiting(&self) -> Vec<Key> {
        self.lock().router.waiting()
    }

    /// The keyboard can no longer be heard: every key counts as released.
    pub fn release_all(&self) {
        let mut state = self.lock();
        for key in state.router.waiting() {
            let signals = state.router.key_up(key);
            state.deliver(signals);
        }
    }
}

/// The source of key events.
pub trait Listener: Send + Sync {
    /// Starts or stops listening, as `Bindings::wanted` says now. False if it
    /// should listen and cannot.
    fn sync(&self) -> bool;
}

/// The half that the page's commands use. Commands and page changes come on
/// the main thread, one at a time.
#[derive(Default)]
pub struct Hotkeys {
    bindings: Arc<Bindings>,
    listener: OnceLock<Box<dyn Listener>>,
}

impl Hotkeys {
    pub fn new(listener: impl FnOnce(Arc<Bindings>) -> Box<dyn Listener>) -> Self {
        let hotkeys = Self::default();
        let _ = hotkeys
            .listener
            .set(listener(Arc::clone(&hotkeys.bindings)));
        hotkeys
    }

    /// Never called with the state locked: the listener's thread needs it.
    fn sync(&self) -> bool {
        self.listener.get().is_some_and(|listener| listener.sync())
    }

    /// Makes a binding only if the keyboard can be heard. A failure leaves
    /// everything as it was, so it cannot take the key from its owner.
    fn bind(&self, change: impl FnOnce(&mut State)) -> bool {
        self.bindings.lock().opening = true;
        let heard = self.sync();
        {
            let mut state = self.bindings.lock();
            state.opening = false;
            if heard {
                change(&mut state);
            }
        }
        if !heard {
            self.sync();
            eprintln!("[hotkeys] the keyboard could not be listened to");
        }
        heard
    }

    pub fn subscribe(&self, page: Channel<Event>) {
        self.bindings.lock().page = Some(page);
    }

    /// None if the key is unknown or a more important owner has it.
    pub fn acquire(&self, request: &LeaseRequest) -> Option<String> {
        let key = key(&request.key_code)?;
        if matches!(&self.bindings.lock().lease, Some(lease) if lease.kind > request.kind) {
            return None;
        }
        let id = uuid::Uuid::new_v4().to_string();
        let lease = Lease {
            id: id.clone(),
            kind: request.kind,
        };
        self.bind(|state| {
            state.router.set_ptt(Some(key), true);
            state.end_lease();
            state.lease = Some(lease);
        })
        .then_some(id)
    }

    pub fn release(&self, id: &str) {
        {
            let mut state = self.bindings.lock();
            if state.lease.as_ref().is_none_or(|lease| lease.id != id) {
                return;
            }
            state.end_lease();
            state.router.set_ptt(None, true);
        }
        self.sync();
    }

    pub fn register_ptt(&self, code: &str) -> bool {
        if self.bindings.lock().lease.is_some() {
            return false;
        }
        let Some(key) = key(code) else { return false };
        self.bind(|state| state.router.set_ptt(Some(key), false))
    }

    pub fn unregister_ptt(&self) {
        {
            let mut state = self.bindings.lock();
            if state.lease.is_some() {
                return;
            }
            state.router.set_ptt(None, false);
        }
        self.sync();
    }

    pub fn register_mute(&self, code: &str) -> bool {
        let Some(key) = key(code) else { return false };
        self.bind(|state| state.router.set_mute(Some(key)))
    }

    pub fn unregister_mute(&self) {
        self.bindings.lock().router.set_mute(None);
        self.sync();
    }

    /// The page is gone and so is everything it asked for. A key that is
    /// still down is waited for, so that the next page cannot start to speak
    /// from it; then the listener stops too.
    pub fn retire(&self) {
        {
            let mut state = self.bindings.lock();
            state.end_lease();
            state.router.set_ptt(None, true);
            state.router.set_mute(None);
            state.page = None;
        }
        self.sync();
    }

    pub fn dispose(&self) {
        self.bindings.lock().disposed = true;
        self.retire();
    }
}

#[cfg(test)]
mod tests {
    use super::Signal::{MuteToggle, PttDown, PttUp};
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicBool, Ordering};
    use tauri::ipc::InvokeResponseBody;

    fn router(ptt: Option<Key>, mute: Option<Key>) -> Router {
        let mut router = Router::default();
        router.set_ptt(ptt, false);
        router.set_mute(mute);
        router
    }

    #[test]
    fn active_until_both_slots_are_clear() {
        let mut r = router(None, None);
        assert!(!r.is_active());
        r.set_ptt(Some(10), false);
        r.set_mute(Some(20));
        r.set_ptt(None, false);
        assert!(r.is_active());
        r.set_mute(None);
        assert!(!r.is_active());
    }

    #[test]
    fn one_down_for_each_press() {
        let mut r = router(Some(10), None);
        assert_eq!(r.key_down(10), [PttDown]);
        assert_eq!(r.key_down(10), []);
        assert_eq!(r.key_down(99), []);
        assert_eq!(r.key_up(99), []);
        assert_eq!(r.waiting(), [10]);
        assert_eq!(r.key_up(10), [PttUp]);
        assert_eq!(r.waiting(), [0; 0]);
    }

    #[test]
    fn mute_fires_once_for_each_press() {
        let mut r = router(None, Some(20));
        assert_eq!(r.key_down(20), [MuteToggle]);
        assert_eq!(r.key_down(20), []);
        assert_eq!(r.waiting(), [20]);
        assert_eq!(r.key_up(20), []);
        assert_eq!(r.key_down(20), [MuteToggle]);
    }

    #[test]
    fn a_changed_mute_key_forgets_the_press_the_same_one_does_not() {
        let mut r = router(None, Some(20));
        r.key_down(20);
        r.set_mute(Some(20));
        assert_eq!(r.key_down(20), []);
        r.set_mute(None);
        r.set_mute(Some(20));
        assert_eq!(r.key_down(20), [MuteToggle]);
        r.set_mute(Some(30));
        assert_eq!(r.key_down(30), [MuteToggle]);
    }

    #[test]
    fn one_key_in_both_slots_does_both() {
        let mut r = router(Some(30), Some(30));
        assert_eq!(r.key_down(30), [PttDown, MuteToggle]);
        assert_eq!(r.waiting(), [30]);
        assert_eq!(r.key_up(30), [PttUp]);
        assert_eq!(r.key_down(99), []);
    }

    #[test]
    fn a_new_owner_waits_for_the_held_key() {
        let mut r = router(Some(10), None);
        r.key_down(10);
        r.set_ptt(None, true);
        assert!(r.is_active());
        assert_eq!(r.waiting(), [10]);
        r.set_ptt(Some(10), true);
        assert_eq!(r.key_down(10), []);
        assert_eq!(r.key_up(10), []);
        assert_eq!(r.key_down(10), [PttDown]);
        assert_eq!(r.key_up(10), [PttUp]);
    }

    #[test]
    fn another_key_waits_for_the_held_one_too() {
        let mut r = router(Some(10), None);
        r.key_down(10);
        r.set_ptt(Some(20), true);
        assert_eq!(r.key_down(20), []);
        assert_eq!(r.key_up(10), []);
        assert_eq!(r.key_down(20), []);
        assert_eq!(r.waiting(), [20]);
        assert_eq!(r.key_up(20), []);
        assert_eq!(r.key_down(20), [PttDown]);
    }

    /// Listens whenever it is asked to, unless told to fail.
    #[derive(Default)]
    struct Fake {
        on: AtomicBool,
        broken: AtomicBool,
    }

    struct FakeListener(Arc<Bindings>, Arc<Fake>);

    impl Listener for FakeListener {
        fn sync(&self) -> bool {
            let on = self.0.wanted() && !self.1.broken.load(Ordering::Relaxed);
            self.1.on.store(on, Ordering::Relaxed);
            on || !self.0.wanted()
        }
    }

    struct Bench {
        hotkeys: Hotkeys,
        fake: Arc<Fake>,
        heard: Arc<Mutex<Vec<Value>>>,
    }

    fn bench() -> Bench {
        let fake = Arc::new(Fake::default());
        let given = Arc::clone(&fake);
        let hotkeys = Hotkeys::new(|bindings| Box::new(FakeListener(bindings, given)));
        let heard = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&heard);
        hotkeys.subscribe(Channel::new(move |body| {
            let InvokeResponseBody::Json(text) = body else {
                panic!("not JSON")
            };
            let event = serde_json::from_str(&text).expect("JSON");
            sink.lock().expect("sink").push(event);
            Ok(())
        }));
        Bench {
            hotkeys,
            fake,
            heard,
        }
    }

    impl Bench {
        fn heard(&self) -> Vec<Value> {
            std::mem::take(&mut *self.heard.lock().expect("sink"))
        }
        fn on(&self) -> bool {
            self.fake.on.load(Ordering::Relaxed)
        }
        fn acquire(&self, kind: &str, code: &str) -> Option<String> {
            let request = json!({ "kind": kind, "source": "s", "keyCode": code });
            self.hotkeys
                .acquire(&LeaseRequest::parse(request).expect("valid"))
        }
        fn press(&self, code: &str) {
            self.hotkeys.bindings.key_down(key(code).expect("known"));
        }
        fn lift(&self, code: &str) {
            self.hotkeys.bindings.key_up(key(code).expect("known"));
        }
    }

    fn lease(id: &str, pressed: bool) -> Value {
        json!({ "type": "lease", "leaseId": id, "pressed": pressed })
    }

    #[test]
    fn a_transfer_ends_the_old_lease_before_the_new_one_speaks() {
        let b = bench();
        let old = b.acquire("group", "Space").expect("lease");
        b.press("Space");
        let next = b.acquire("p2p", "Space").expect("lease");
        assert_eq!(b.heard(), [lease(&old, true), lease(&old, false)]);
        b.hotkeys.release(&old);
        assert!(b.on());
        b.press("Space");
        assert!(b.heard().is_empty());
        b.lift("Space");
        b.press("Space");
        assert_eq!(b.heard(), [lease(&next, true)]);
        b.hotkeys.release(&next);
        assert_eq!(b.heard(), [lease(&next, false)]);
        // Still down, so still waited for.
        assert!(b.on());
        b.lift("Space");
        assert!(!b.hotkeys.bindings.wanted());
    }

    #[test]
    fn a_weaker_request_or_an_unknown_key_changes_nothing() {
        let b = bench();
        let id = b.acquire("guild", "Space").expect("lease");
        assert_eq!(b.acquire("group", "Space"), None);
        assert_eq!(b.acquire("guild", "Nonsense"), None);
        b.press("Space");
        assert_eq!(b.heard(), [lease(&id, true)]);
        assert!(b.acquire("guild", "KeyV").is_some());
    }

    #[test]
    fn a_listener_that_fails_leaves_the_owner_alone() {
        let b = bench();
        let id = b.acquire("group", "Space").expect("lease");
        b.fake.broken.store(true, Ordering::Relaxed);
        assert_eq!(b.acquire("guild", "KeyV"), None);
        assert!(!b.hotkeys.register_mute("KeyM"));
        b.press("Space");
        assert_eq!(b.heard(), [lease(&id, true)]);
        b.lift("Space");
        b.hotkeys.release(&id);
        assert!(!b.hotkeys.register_ptt("KeyV"));
        assert!(!b.hotkeys.bindings.wanted());
    }

    #[test]
    fn shortcuts_without_a_lease() {
        let b = bench();
        assert!(!b.hotkeys.register_ptt("ArrowUp"));
        assert!(!b.hotkeys.register_mute("Mouse4"));
        assert!(!b.on());
        assert!(b.hotkeys.register_ptt("KeyV"));
        assert!(b.hotkeys.register_mute("KeyM"));
        for code in ["KeyV", "KeyM", "KeyA"] {
            b.press(code);
            b.lift(code);
        }
        let kinds: Vec<_> = b.heard().iter().map(|e| e["type"].clone()).collect();
        assert_eq!(kinds, ["ptt-down", "ptt-up", "mute-toggle"]);
        b.hotkeys.unregister_ptt();
        assert!(b.on());
        b.hotkeys.unregister_mute();
        assert!(!b.on());
    }

    #[test]
    fn a_lease_keeps_the_old_interface_out() {
        let b = bench();
        let id = b.acquire("p2p", "KeyV").expect("lease");
        assert!(!b.hotkeys.register_ptt("KeyB"));
        b.hotkeys.unregister_ptt();
        b.press("KeyV");
        assert_eq!(b.heard(), [lease(&id, true)]);
    }

    #[test]
    fn a_lost_release_silences_every_waiting_key() {
        let b = bench();
        let id = b.acquire("guild", "KeyV").expect("lease");
        assert!(b.hotkeys.register_mute("KeyM"));
        b.press("KeyV");
        b.press("KeyM");
        b.heard();
        b.hotkeys.bindings.release_all();
        assert_eq!(b.heard(), [lease(&id, false)]);
        assert!(b.hotkeys.bindings.waiting().is_empty());
        // The next press works at once.
        b.press("KeyV");
        b.press("KeyM");
        assert_eq!(b.heard().len(), 2);
    }

    #[test]
    fn a_page_that_goes_takes_its_bindings_along() {
        let b = bench();
        b.acquire("guild", "KeyV").expect("lease");
        b.hotkeys.register_mute("KeyM");
        b.press("KeyV");
        b.heard();
        b.hotkeys.retire();
        assert_eq!(b.heard().len(), 1);
        b.press("KeyM");
        b.lift("KeyV");
        assert!(b.heard().is_empty());
        assert!(!b.hotkeys.bindings.wanted());
    }

    #[test]
    fn nothing_is_bound_after_the_end() {
        let b = bench();
        b.acquire("guild", "KeyV").expect("lease");
        b.press("KeyV");
        b.hotkeys.dispose();
        assert!(!b.on());
        b.hotkeys.register_mute("KeyM");
        assert!(!b.on());
    }

    #[test]
    fn lease_requests_are_bounded() {
        let request = |kind: &str, source: &str, code: &str| {
            LeaseRequest::parse(json!({ "kind": kind, "source": source, "keyCode": code }))
        };
        assert!(request("group", "nonce", "Space").is_ok());
        assert!(request("p2p", &"x".repeat(160), &"K".repeat(40)).is_ok());
        for bad in [
            LeaseRequest::parse(json!(null)),
            LeaseRequest::parse(json!({})),
            request("admin", "x", "Space"),
            request("guild", "", "Space"),
            request("guild", &"x".repeat(161), "Space"),
            request("group", "x", "Ctrl+X"),
            request("group", "x", ""),
            request("group", "x", &"K".repeat(41)),
        ] {
            assert_eq!(bad.unwrap_err(), INVALID_LEASE);
        }
    }

    #[test]
    fn no_two_names_mean_one_key() {
        let source = include_str!("hotkeys.rs");
        let table = source
            .split("match code {")
            .nth(1)
            .and_then(|rest| rest.split("_ => return None").next())
            .expect("table");
        let names: Vec<&str> = table.split('"').skip(1).step_by(2).collect();
        let mut keys: Vec<Key> = names.iter().filter_map(|name| key(name)).collect();
        assert_eq!(keys.len(), 88);
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), 88);
    }
}
