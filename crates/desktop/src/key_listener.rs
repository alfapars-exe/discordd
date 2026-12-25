//! Hears the bound keys while any program has the focus, through Raw Input.
//!
//! Raw Input rather than a WH_KEYBOARD_LL hook, which Electron used: Windows
//! sends us a copy of each key, so we can neither delay nor swallow one, a
//! slow moment here cannot make Windows drop us without a word, and no hook
//! is there for an anti-cheat to object to. Both are deaf while an elevated
//! window has the focus (unless we are elevated too).
//!
//! Only the keyboard, never the mouse, and only while something is bound.
//! Windows keeps one registration per process and kind of device: ours
//! replaces the one tao makes at its start, for device events that Tauri
//! never passes on, and nothing needs it back.
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::time::Duration;
use windows::Win32::Foundation::{
    CloseHandle, E_ACCESSDENIED, HANDLE, HWND, LPARAM, LRESULT, WPARAM,
};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::System::RemoteDesktop::{
    NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification, WTSUnRegisterSessionNotification,
};
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, DESKTOP_CONTROL_FLAGS, DESKTOP_READOBJECTS, OpenInputDesktop,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, MAPVK_VK_TO_VSC_EX, MapVirtualKeyW,
};
use windows::Win32::UI::Input::{
    GetRawInputData, GetRegisteredRawInputDevices, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE,
    RAWINPUTDEVICE_FLAGS, RAWINPUTHEADER, RAWKEYBOARD, RID_INPUT, RIDEV_INPUTSINK, RIDEV_REMOVE,
    RIM_TYPEKEYBOARD, RegisterRawInputDevices,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetForegroundWindow,
    GetMessageW, GetWindowThreadProcessId, KillTimer, MSG, PBT_APMSUSPEND, PostMessageW,
    PostQuitMessage, RI_KEY_BREAK, RI_KEY_E0, RI_KEY_E1, RegisterClassW, SMTO_BLOCK,
    SendMessageTimeoutW, SetTimer, WM_APP, WM_CLOSE, WM_DESTROY, WM_INPUT, WM_POWERBROADCAST,
    WM_TIMER, WM_WTSSESSION_CHANGE, WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
    WTS_CONSOLE_DISCONNECT, WTS_REMOTE_DISCONNECT, WTS_SESSION_LOCK,
};
use windows_core::{Result, w};

use crate::hotkeys::{Bindings, Hotkeys, Key, Listener};
use crate::identity;

const START_LIMIT: Duration = Duration::from_secs(2);
const WM_SYNC: u32 = WM_APP + 1;
/// While a bound key is down, whether it still is gets asked this often.
const WATCH_TIMER: usize = 1;
const WATCH_MS: u32 = 100;

/// Where the key is. None for what no key of its own sends: overruns and the
/// Pause key's prefix, which would look like the left Ctrl key.
fn key_of(event: &RAWKEYBOARD, scan_of: impl Fn(u16) -> u16) -> Option<Key> {
    const OVERRUN: u16 = 0xFF;
    let flags = u32::from(event.Flags);
    if flags & RI_KEY_E1 != 0 || event.MakeCode == OVERRUN {
        return None;
    }
    // Programs that remap keys may send one without a place.
    let scan = match event.MakeCode {
        0 => scan_of(event.VKey),
        make if flags & RI_KEY_E0 != 0 => 0xE000 | make,
        make => make,
    };
    (scan != 0).then_some(scan)
}

/// The virtual keys that say whether a key is down. The number pad has two
/// for each key, and which one counts depends on Num Lock and Shift.
fn virtual_keys(key: Key, reported: u16) -> Vec<u16> {
    let side = match key {
        0x2A => 0xA0,
        0x36 => 0xA1,
        0x1D => 0xA2,
        0xE01D => 0xA3,
        0x38 => 0xA4,
        0xE038 => 0xA5,
        _ => 0,
    };
    if side != 0 {
        return vec![side];
    }
    match key {
        0x47 => vec![0x67, 0x24],
        0x48 => vec![0x68, 0x26],
        0x49 => vec![0x69, 0x21],
        0x4B => vec![0x64, 0x25],
        0x4C => vec![0x65, 0x0C],
        0x4D => vec![0x66, 0x27],
        0x4F => vec![0x61, 0x23],
        0x50 => vec![0x62, 0x28],
        0x51 => vec![0x63, 0x22],
        0x52 => vec![0x60, 0x2D],
        0x53 => vec![0x6E, 0x2E],
        _ => vec![reported],
    }
}

/// A bound key that is down.
struct Watch {
    key: Key,
    virtual_keys: Vec<u16>,
    /// Windows has said that it is down. Until then its "up" proves nothing:
    /// a game that takes raw input alone may keep that record from being made.
    seen: bool,
    ups: u8,
}

impl Watch {
    /// True when the release was missed. One "up" may be a moment too early.
    fn released(&mut self, down: bool) -> bool {
        if down {
            self.seen = true;
            self.ups = 0;
        } else if self.seen {
            self.ups += 1;
        }
        self.ups >= 2
    }
}

/// Closes a kernel handle.
struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: owned and closed once.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// None when Windows does not say.
fn elevated(process: HANDLE) -> Option<bool> {
    let mut token = HANDLE::default();
    let mut elevation = TOKEN_ELEVATION::default();
    let mut length = 0;
    // SAFETY: the buffer has the size given and outlives the call.
    unsafe {
        match OpenProcessToken(process, TOKEN_QUERY, &mut token) {
            Ok(()) => {}
            // The usual answer about an elevated process to one that is not.
            Err(error) if error.code() == E_ACCESSDENIED => return Some(true),
            Err(_) => return None,
        }
        let token = Handle(token);
        GetTokenInformation(
            token.0,
            TokenElevation,
            Some((&raw mut elevation).cast()),
            u32::try_from(size_of::<TOKEN_ELEVATION>()).unwrap_or(0),
            &mut length,
        )
        .ok()?;
    }
    Some(elevation.TokenIsElevated != 0)
}

/// Whether the process may keep its keys from us.
fn out_of_reach(pid: u32) -> bool {
    // SAFETY: the pseudo handle needs no closing; the other one is owned.
    unsafe {
        if elevated(GetCurrentProcess()) == Some(true) {
            return false;
        }
        OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)
            .ok()
            .and_then(|process| elevated(Handle(process).0))
            == Some(true)
    }
}

/// False on the lock screen and while Windows asks for consent.
fn on_our_desktop() -> bool {
    // SAFETY: the desktop is closed once.
    unsafe {
        OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS)
            .map(|desktop| {
                let _ = CloseDesktop(desktop);
            })
            .is_ok()
    }
}

/// What the window's thread works with.
struct Pump {
    window: HWND,
    bindings: Arc<Bindings>,
    listening: bool,
    watched: Vec<Watch>,
    foreground: u32,
}

const KEYBOARD: (u16, u16) = (1, 6);

fn register(flags: RAWINPUTDEVICE_FLAGS, window: HWND) -> Result<()> {
    let device = RAWINPUTDEVICE {
        usUsagePage: KEYBOARD.0,
        usUsage: KEYBOARD.1,
        dwFlags: flags,
        hwndTarget: window,
    };
    let size = u32::try_from(size_of::<RAWINPUTDEVICE>()).unwrap_or(0);
    // SAFETY: the size is that of one device.
    unsafe { RegisterRawInputDevices(&[device], size) }
}

impl Pump {
    /// Registers or lets go, whichever is wanted now.
    fn sync(&mut self) -> bool {
        let wanted = self.bindings.wanted();
        if wanted != self.listening {
            let result = if wanted {
                register(RIDEV_INPUTSINK, self.window)
            } else {
                register(RIDEV_REMOVE, HWND::default())
            };
            match result {
                Ok(()) => {
                    self.listening = wanted;
                    let now = if wanted { "started" } else { "stopped" };
                    eprintln!("[hotkeys] keyboard listener {now}");
                }
                Err(error) => eprintln!("[hotkeys] keyboard listener: {error}"),
            }
        }
        self.watch();
        self.listening || !wanted
    }

    /// Runs the timer only while a bound key is down.
    fn watch(&mut self) {
        let waiting = self.bindings.waiting();
        self.watched.retain(|watch| waiting.contains(&watch.key));
        // SAFETY: a timer of our own window.
        unsafe {
            if self.watched.is_empty() {
                let _ = KillTimer(Some(self.window), WATCH_TIMER);
            }
        }
    }

    fn input(&mut self, event: &RAWKEYBOARD) {
        // SAFETY: a lookup.
        let scan_of = |vk| unsafe {
            u16::try_from(MapVirtualKeyW(u32::from(vk), MAPVK_VK_TO_VSC_EX)).unwrap_or(0)
        };
        let Some(key) = key_of(event, scan_of) else {
            return;
        };
        if u32::from(event.Flags) & RI_KEY_BREAK != 0 {
            self.bindings.key_up(key);
            self.sync();
            return;
        }
        self.bindings.key_down(key);
        if self.watched.iter().any(|watch| watch.key == key)
            || !self.bindings.waiting().contains(&key)
        {
            return;
        }
        if self.watched.is_empty() {
            self.foreground = 0;
            // SAFETY: a timer of our own window.
            unsafe { SetTimer(Some(self.window), WATCH_TIMER, WATCH_MS, None) };
        }
        self.watched.push(Watch {
            key,
            virtual_keys: virtual_keys(key, event.VKey),
            seen: false,
            ups: 0,
        });
    }

    /// Looks for a release that was never told.
    fn check(&mut self) {
        let mut pid = 0;
        // SAFETY: only asks; a window that is gone leaves the number at 0.
        unsafe { GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut pid)) };
        let moved = pid != self.foreground;
        self.foreground = pid;
        if !on_our_desktop() || (moved && pid != 0 && out_of_reach(pid)) {
            self.lost();
            return;
        }
        for watch in &mut self.watched {
            // The top bit, which makes the number negative, is "down now".
            // SAFETY: only asks, and only about bound keys.
            let down = watch
                .virtual_keys
                .iter()
                .any(|vk| unsafe { GetAsyncKeyState(i32::from(*vk)) } < 0);
            if watch.released(down) {
                self.bindings.key_up(watch.key);
            }
        }
        self.sync();
    }

    fn lost(&mut self) {
        self.bindings.release_all();
        self.sync();
    }
}

thread_local! {
    static PUMP: RefCell<Option<Pump>> = const { RefCell::new(None) };
}

fn with_pump<T>(run: impl FnOnce(&mut Pump) -> T) -> Option<T> {
    PUMP.with(|pump| pump.try_borrow_mut().ok()?.as_mut().map(run))
}

fn read(handle: LPARAM) -> Option<RAWKEYBOARD> {
    let mut input = RAWINPUT::default();
    let mut size = u32::try_from(size_of::<RAWINPUT>()).ok()?;
    let header = u32::try_from(size_of::<RAWINPUTHEADER>()).ok()?;
    // SAFETY: the buffer has the size given; the union is read as what the
    // header says it is.
    unsafe {
        let copied = GetRawInputData(
            HRAWINPUT(handle.0 as *mut _),
            RID_INPUT,
            Some((&raw mut input).cast()),
            &mut size,
            header,
        );
        (copied != u32::MAX && copied != 0 && input.header.dwType == RIM_TYPEKEYBOARD.0)
            .then_some(input.data.keyboard)
    }
}

extern "system" fn procedure(window: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match message {
        WM_INPUT => {
            if let Some(event) = read(l) {
                with_pump(|pump| pump.input(&event));
            }
        }
        WM_TIMER => {
            with_pump(Pump::check);
        }
        WM_SYNC => {
            return LRESULT(isize::from(with_pump(Pump::sync) == Some(true)));
        }
        WM_WTSSESSION_CHANGE => {
            let what = u32::try_from(w.0).unwrap_or(0);
            if [
                WTS_SESSION_LOCK,
                WTS_CONSOLE_DISCONNECT,
                WTS_REMOTE_DISCONNECT,
            ]
            .contains(&what)
            {
                with_pump(Pump::lost);
            }
        }
        WM_POWERBROADCAST if w.0 == PBT_APMSUSPEND as usize => {
            with_pump(Pump::lost);
        }
        WM_CLOSE => {
            // SAFETY: our own window, on its own thread.
            unsafe {
                let _ = DestroyWindow(window);
            }
            return LRESULT(0);
        }
        WM_DESTROY => {
            // SAFETY: as above.
            unsafe {
                let _ = WTSUnRegisterSessionNotification(window);
                PostQuitMessage(0);
            }
            return LRESULT(0);
        }
        _ => {}
    }
    // SAFETY: the message as it came. WM_INPUT needs this too.
    unsafe { DefWindowProcW(window, message, w, l) }
}

/// A window that is never shown. An ordinary one: windows that are for
/// messages only are not told that the computer goes to sleep.
fn open_window() -> Result<HWND> {
    let class = w!("HiChatHotkeys");
    // SAFETY: the class lives as long as the process; registering it again
    // fails, which does not matter.
    unsafe {
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(procedure),
            lpszClassName: class,
            ..Default::default()
        });
        let window = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class,
            w!(""),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            None,
            None,
        )?;
        if let Err(error) = WTSRegisterSessionNotification(window, NOTIFY_FOR_THIS_SESSION) {
            // The watch still finds the lock screen.
            eprintln!("[hotkeys] no news of the lock screen: {error}");
        }
        Ok(window)
    }
}

fn run(bindings: Arc<Bindings>, started: &mpsc::Sender<Result<isize>>) {
    let window = match open_window() {
        Ok(window) => window,
        Err(error) => {
            let _ = started.send(Err(error));
            return;
        }
    };
    PUMP.set(Some(Pump {
        window,
        bindings,
        listening: false,
        watched: Vec::new(),
        foreground: 0,
    }));
    if started.send(Ok(window.0 as isize)).is_err() {
        // Nobody waited; without this the thread would stay for nothing.
        // SAFETY: our own window.
        unsafe {
            let _ = DestroyWindow(window);
        }
    }
    let mut message = MSG::default();
    // SAFETY: the usual loop, on the thread that owns the window.
    unsafe {
        while GetMessageW(&mut message, None, 0, 0).0 > 0 {
            DispatchMessageW(&message);
        }
    }
    PUMP.set(None);
}

pub struct RawInput {
    bindings: Arc<Bindings>,
    /// The window's handle, once the first key is bound. The thread then
    /// sleeps while nothing is.
    window: Mutex<Option<isize>>,
}

impl RawInput {
    pub fn new(bindings: Arc<Bindings>) -> Self {
        Self {
            bindings,
            window: Mutex::new(None),
        }
    }

    fn start(&self) -> Option<isize> {
        let (tx, rx) = mpsc::channel();
        let bindings = Arc::clone(&self.bindings);
        std::thread::Builder::new()
            .name("hotkeys".into())
            .spawn(move || run(bindings, &tx))
            .ok()?;
        match rx.recv_timeout(START_LIMIT) {
            Ok(Ok(window)) => Some(window),
            Ok(Err(error)) => {
                eprintln!("[hotkeys] no window: {error}");
                None
            }
            Err(_) => None,
        }
    }
}

impl Listener for RawInput {
    fn sync(&self) -> bool {
        let mut window = self.window.lock().unwrap_or_else(PoisonError::into_inner);
        if window.is_none() {
            if !self.bindings.wanted() {
                return true;
            }
            *window = self.start();
        }
        let Some(target) = *window else { return false };
        let limit = u32::try_from(START_LIMIT.as_millis()).unwrap_or(0);
        let mut synced = 0;
        // SAFETY: a number for a window; a dead one is an error.
        let answered = unsafe {
            SendMessageTimeoutW(
                HWND(target as *mut _),
                WM_SYNC,
                WPARAM(0),
                LPARAM(0),
                SMTO_BLOCK,
                limit,
                Some(&mut synced),
            )
        };
        answered.0 != 0 && synced == 1
    }
}

impl Drop for RawInput {
    fn drop(&mut self) {
        let window = self
            .window
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(window) = window.take() {
            // SAFETY: as above.
            unsafe {
                let _ = PostMessageW(Some(HWND(window as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
    }
}

/// How this process is registered for the keyboard: whether it hears keys
/// that go to other programs. None when it is not registered.
fn registration() -> Option<bool> {
    let size = u32::try_from(size_of::<RAWINPUTDEVICE>()).ok()?;
    let mut devices = [RAWINPUTDEVICE::default(); 16];
    let mut count = 16;
    // SAFETY: the buffer holds `count` devices.
    let found =
        unsafe { GetRegisteredRawInputDevices(Some(devices.as_mut_ptr()), &mut count, size) };
    devices
        .get(..found as usize)?
        .iter()
        .find(|device| (device.usUsagePage, device.usUsage) == KEYBOARD)
        .map(|device| device.dwFlags.contains(RIDEV_INPUTSINK) && !device.hwndTarget.is_invalid())
}

/// Binds a key for real for a moment and reports what Windows says before,
/// during and after.
fn probe() -> [Option<bool>; 3] {
    let hotkeys = Hotkeys::new(|bindings| Box::new(RawInput::new(bindings)));
    let before = registration();
    let bound = hotkeys.register_mute("F12");
    let during = registration().filter(|_| bound);
    hotkeys.unregister_mute();
    [before, during, registration()]
}

/// Test runs: nothing is heard from the real keyboard. Keys come as lines
/// "down KeyV", "up KeyV" or "lost" from a file next to the hooks file.
struct Rehearsal {
    bindings: Arc<Bindings>,
    hooks: PathBuf,
    on: AtomicBool,
}

impl Listener for Rehearsal {
    fn sync(&self) -> bool {
        let on = self.bindings.wanted();
        if self.on.swap(on, Ordering::Relaxed) != on {
            let now = if on { "on" } else { "off" };
            identity::note(&self.hooks, &format!("hotkey-listener {now}"));
        }
        true
    }
}

impl Listener for Arc<Rehearsal> {
    fn sync(&self) -> bool {
        self.as_ref().sync()
    }
}

impl Rehearsal {
    fn play(&self, line: &str) {
        let (what, code) = line.split_once(' ').unwrap_or((line, ""));
        match (what, crate::hotkeys::key(code)) {
            ("down", Some(key)) if self.bindings.wanted() => self.bindings.key_down(key),
            ("up", Some(key)) if self.bindings.wanted() => self.bindings.key_up(key),
            ("lost", _) => self.bindings.release_all(),
            ("probe", _) => {
                identity::note(&self.hooks, &format!("raw-input {:?}", probe()));
            }
            _ => {}
        }
        self.sync();
    }

    fn follow(&self, script: &Path) {
        let mut done = 0;
        loop {
            let text = std::fs::read_to_string(script).unwrap_or_default();
            // Only whole lines.
            let end = text.rfind('\n').map_or(0, |at| at + 1);
            for line in text.get(done..end).unwrap_or("").lines() {
                self.play(line.trim());
            }
            done = done.max(end);
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

pub fn create(bindings: Arc<Bindings>, hooks: Option<PathBuf>) -> Box<dyn Listener> {
    let Some(hooks) = hooks else {
        return Box::new(RawInput::new(bindings));
    };
    let mut script = hooks.clone().into_os_string();
    script.push(".keys");
    let rehearsal = Arc::new(Rehearsal {
        bindings,
        hooks,
        on: AtomicBool::new(false),
    });
    let player = Arc::clone(&rehearsal);
    std::thread::spawn(move || player.follow(Path::new(&script)));
    Box::new(rehearsal)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(make: u16, flags: u32, vk: u16) -> RAWKEYBOARD {
        RAWKEYBOARD {
            MakeCode: make,
            Flags: u16::try_from(flags).expect("small"),
            VKey: vk,
            ..Default::default()
        }
    }

    #[test]
    fn keys_are_told_apart_by_place() {
        let none = |_| panic!("not needed");
        assert_eq!(key_of(&raw(0x2F, 0, 0x56), none), Some(0x2F));
        assert_eq!(key_of(&raw(0x1D, RI_KEY_E0, 0x11), none), Some(0xE01D));
        assert_eq!(key_of(&raw(0x1D, RI_KEY_BREAK, 0x11), none), Some(0x1D));
        // Pause, an overrun, and the Shift that some arrow keys pretend.
        assert_eq!(key_of(&raw(0x1D, RI_KEY_E1, 0x13), none), None);
        assert_eq!(key_of(&raw(0xFF, 0, 0xFF), none), None);
        assert_ne!(key_of(&raw(0x2A, RI_KEY_E0, 0x10), none), Some(0x2A));
        // Without a place, the virtual key decides.
        assert_eq!(key_of(&raw(0, 0, 0x56), |_| 0x2F), Some(0x2F));
        assert_eq!(key_of(&raw(0, 0, 0), |_| 0), None);
    }

    #[test]
    fn the_watch_knows_left_from_right_and_both_number_pads() {
        assert_eq!(virtual_keys(0xE01D, 0x11), [0xA3]);
        assert_eq!(virtual_keys(0x4F, 0x23), [0x61, 0x23]);
        assert_eq!(virtual_keys(0x2F, 0x56), [0x56]);
    }

    #[test]
    fn a_missed_release_needs_two_answers_and_a_first_down() {
        let watch = || Watch {
            key: 1,
            virtual_keys: vec![],
            seen: false,
            ups: 0,
        };
        let mut unseen = watch();
        assert!((0..50).all(|_| !unseen.released(false)));
        let mut seen = watch();
        assert!(!seen.released(true));
        assert!(!seen.released(false));
        assert!(!seen.released(true));
        assert!(!seen.released(false));
        assert!(seen.released(false));
    }

    /// The only test that registers for real, and only for a moment: Windows
    /// keeps one registration for the whole process.
    #[test]
    fn the_keyboard_is_registered_only_while_a_key_is_bound() {
        assert_eq!(probe(), [None, Some(true), None]);
        // Again with a new thread and window.
        assert_eq!(probe(), [None, Some(true), None]);
    }

    #[test]
    fn we_are_on_our_desktop_and_know_ourselves() {
        assert!(on_our_desktop());
        assert!(!out_of_reach(std::process::id()));
    }
}
