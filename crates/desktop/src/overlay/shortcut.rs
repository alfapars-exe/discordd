//! The keys that lock and unlock the overlay. Port of
//! electron/overlay-shortcut.ts.
//!
//! RegisterHotKey, as Electron's globalShortcut: Windows keeps the keys from
//! the game, and tells only the window that asked.
use std::cell::Cell;
use std::path::PathBuf;

use serde_json::Value;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, RegisterHotKey,
    UnregisterHotKey,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, HWND_MESSAGE, RegisterClassW, WINDOW_EX_STYLE, WINDOW_STYLE,
    WM_HOTKEY, WNDCLASSW,
};
use windows_core::w;

use crate::identity;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Binding {
    code: String,
    key: u32,
    modifiers: u32,
}

fn virtual_key(code: &str) -> Option<u32> {
    let one = |text: &str, range: std::ops::RangeInclusive<u8>| match text.as_bytes() {
        [byte] if range.contains(byte) => Some(u32::from(*byte)),
        _ => None,
    };
    if let Some(letter) = code.strip_prefix("Key") {
        return one(letter, b'A'..=b'Z');
    }
    if let Some(digit) = code.strip_prefix("Digit") {
        return one(digit, b'0'..=b'9');
    }
    let named = [
        ("PageUp", 0x21),
        ("PageDown", 0x22),
        ("End", 0x23),
        ("Home", 0x24),
        ("ArrowLeft", 0x25),
        ("ArrowUp", 0x26),
        ("ArrowRight", 0x27),
        ("ArrowDown", 0x28),
        ("Insert", 0x2D),
        ("Delete", 0x2E),
    ];
    let named = named.into_iter().find(|(name, _)| *name == code);
    named.map(|(_, key)| key).or_else(|| {
        let number = code.strip_prefix('F')?;
        (1..=24)
            .find(|n: &u32| n.to_string() == number)
            .map(|n| 0x6F + n)
    })
}

impl Binding {
    /// A key with at least one modifier, and nothing else in the object.
    pub fn parse(raw: &Value) -> Option<Self> {
        let raw = raw.as_object().filter(|raw| raw.len() == 5)?;
        let code = raw.get("code")?.as_str()?;
        let mut modifiers = 0;
        for (name, flag) in [
            ("ctrl", MOD_CONTROL),
            ("shift", MOD_SHIFT),
            ("alt", MOD_ALT),
            ("meta", MOD_WIN),
        ] {
            if raw.get(name)?.as_bool()? {
                modifiers |= flag.0;
            }
        }
        (modifiers != 0).then_some(Self {
            code: code.into(),
            key: virtual_key(code)?,
            modifiers,
        })
    }
}

/// Windows, or what stands for it.
pub trait Keys {
    fn register(&mut self, id: i32, binding: &Binding) -> bool;
    fn unregister(&mut self, id: i32) -> bool;
}

pub struct Shortcut<K> {
    keys: K,
    held: Option<(i32, Binding)>,
    last: i32,
    suspended: bool,
}

impl<K: Keys> Shortcut<K> {
    pub fn new(keys: K) -> Self {
        Self {
            keys,
            held: None,
            last: 0,
            suspended: false,
        }
    }

    /// `null` takes the keys away. False leaves the old ones as they were.
    pub fn set(&mut self, raw: &Value) -> bool {
        if raw.is_null() {
            return self.release();
        }
        let Some(binding) = Binding::parse(raw).filter(|_| !self.suspended) else {
            return false;
        };
        if self.held.as_ref().is_some_and(|(_, held)| *held == binding) {
            return true;
        }
        // Hotkey numbers of a program end at 0xBFFF.
        let id = self.last % 0xBFFF + 1;
        self.last = id;
        if !self.keys.register(id, &binding) {
            return false;
        }
        if !self.release() {
            self.keys.unregister(id);
            return false;
        }
        self.held = Some((id, binding));
        true
    }

    fn release(&mut self) -> bool {
        let Some((id, _)) = &self.held else {
            return true;
        };
        let released = self.keys.unregister(*id);
        if released {
            self.held = None;
        }
        released
    }

    /// While the overlay lets every click through there is nothing to unlock.
    pub fn set_suspended(&mut self, on: bool) -> bool {
        self.suspended = on;
        !on || self.release()
    }

    /// The number of the keys that are taken now.
    pub fn held(&self) -> Option<i32> {
        self.held.as_ref().map(|(id, _)| *id)
    }

    pub fn is_current(&self, id: i32) -> bool {
        !self.suspended && self.held.as_ref().is_some_and(|(held, _)| *held == id)
    }
}

/// Used on the main thread only: Windows wants the keys released where they
/// were registered.
pub enum System {
    Windows,
    /// Test runs: only written down.
    Rehearsal(PathBuf),
}

thread_local! {
    static WINDOW: Cell<Option<HWND>> = const { Cell::new(None) };
}

extern "system" fn procedure(window: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if message == WM_HOTKEY {
        if let Ok(id) = i32::try_from(w.0) {
            super::driver::pressed(id);
        }
        return LRESULT(0);
    }
    // SAFETY: the message as it came.
    unsafe { DefWindowProcW(window, message, w, l) }
}

/// A window for messages only, made once and kept.
fn window() -> windows_core::Result<HWND> {
    if let Some(window) = WINDOW.get() {
        return Ok(window);
    }
    let class = w!("HiChatOverlayShortcut");
    // SAFETY: on the main thread; the class lives as long as the process.
    let window = unsafe {
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(procedure),
            lpszClassName: class,
            ..Default::default()
        });
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            w!(""),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            None,
            None,
        )?
    };
    WINDOW.set(Some(window));
    Ok(window)
}

impl Keys for System {
    fn register(&mut self, id: i32, binding: &Binding) -> bool {
        match self {
            Self::Rehearsal(hooks) => {
                let line = format!("overlay-shortcut on {} {}", binding.modifiers, binding.code);
                identity::note(hooks, &line);
                true
            }
            Self::Windows => {
                let modifiers = HOT_KEY_MODIFIERS(binding.modifiers) | MOD_NOREPEAT;
                // SAFETY: a window of this thread. An error is the usual
                // answer when another program has the keys.
                window()
                    .and_then(|w| unsafe { RegisterHotKey(Some(w), id, modifiers, binding.key) })
                    .is_ok()
            }
        }
    }

    fn unregister(&mut self, id: i32) -> bool {
        match self {
            Self::Rehearsal(hooks) => {
                identity::note(hooks, "overlay-shortcut off");
                true
            }
            // SAFETY: as above.
            Self::Windows => window()
                .and_then(|w| unsafe { UnregisterHotKey(Some(w), id) })
                .is_ok(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[derive(Default)]
    struct Fake {
        taken: Vec<(i32, String)>,
        refuse: bool,
        stuck: bool,
    }

    impl Keys for Fake {
        fn register(&mut self, id: i32, binding: &Binding) -> bool {
            if !self.refuse {
                self.taken.push((id, binding.code.clone()));
            }
            !self.refuse
        }

        fn unregister(&mut self, id: i32) -> bool {
            if self.stuck && self.taken.first().is_some_and(|(held, _)| *held == id) {
                return false;
            }
            self.taken.retain(|(held, _)| *held != id);
            true
        }
    }

    fn keys(code: &str) -> Value {
        json!({ "code": code, "ctrl": true, "shift": true, "alt": false, "meta": false })
    }

    fn held(shortcut: &Shortcut<Fake>) -> Vec<&str> {
        let taken = shortcut.keys.taken.iter();
        taken.map(|(_, code)| code.as_str()).collect()
    }

    #[test]
    fn a_binding_is_one_known_key_with_a_modifier() {
        let binding = Binding::parse(&keys("KeyO")).expect("valid");
        assert_eq!((binding.key, binding.modifiers), (0x4F, 2 | 4));
        for (code, key) in [
            ("Digit0", 0x30),
            ("F1", 0x70),
            ("F24", 0x87),
            ("ArrowUp", 0x26),
            ("Delete", 0x2E),
        ] {
            assert_eq!(virtual_key(code), Some(key), "{code}");
        }
        for code in [
            "F0", "F25", "F01", "Keya", "KeyAB", "Digit", "Space", "Escape", "Mouse4", "",
        ] {
            assert_eq!(Binding::parse(&keys(code)), None, "{code}");
        }
        let mut bare = keys("KeyO");
        bare["ctrl"] = json!(false);
        bare["shift"] = json!(false);
        let mut more = keys("KeyO");
        more["command"] = json!("x");
        let mut wrong = keys("KeyO");
        wrong["alt"] = json!(1);
        for bad in [bare, more, wrong, json!("Ctrl+O"), json!([]), json!({})] {
            assert_eq!(Binding::parse(&bad), None, "{bad}");
        }
    }

    #[test]
    fn new_keys_are_taken_before_the_old_ones_are_let_go() {
        let mut shortcut = Shortcut::new(Fake::default());
        assert!(shortcut.set(&Value::Null));
        assert!(shortcut.set(&keys("KeyA")) && shortcut.set(&keys("KeyA")));
        let first = shortcut.last;
        assert!(shortcut.is_current(first));
        shortcut.keys.refuse = true;
        assert!(!shortcut.set(&keys("KeyB")));
        assert_eq!(held(&shortcut), ["KeyA"]);
        shortcut.keys.refuse = false;
        shortcut.keys.stuck = true;
        assert!(!shortcut.set(&keys("KeyB")));
        assert_eq!(held(&shortcut), ["KeyA"]);
        assert!(shortcut.is_current(first) && !shortcut.set(&Value::Null));
        shortcut.keys.stuck = false;
        assert!(shortcut.set(&keys("KeyB")));
        assert_eq!(held(&shortcut), ["KeyB"]);
        assert!(!shortcut.is_current(first), "a late press of the old keys");
        assert!(shortcut.set(&Value::Null));
        assert!(held(&shortcut).is_empty());
    }

    #[test]
    fn a_passive_overlay_has_no_keys() {
        let mut shortcut = Shortcut::new(Fake::default());
        assert!(shortcut.set(&keys("KeyA")));
        assert!(shortcut.set_suspended(true));
        assert!(held(&shortcut).is_empty() && !shortcut.set(&keys("KeyA")));
        assert!(shortcut.set_suspended(false));
        assert!(shortcut.set(&keys("KeyA")));
        shortcut.keys.stuck = true;
        assert!(!shortcut.set_suspended(true), "Windows did not let go");
    }
}
