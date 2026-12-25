//! The window the person is looking at: which program it is and where its
//! contents are on the screen. Port of electron/game-window-tracker.ts and
//! native/game-window.cpp, without the helper process. Reads only; it never
//! touches the window or the program.
//!
//! For the overlay: `Tracker::start` and `stop` while an overlay may show,
//! `current` for the newest frame, `subscribe` to be told of changes. The
//! path stays in this process.
#![allow(
    dead_code,
    reason = "the overlay, which starts the tracker, is not ported yet"
)]
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use tokio::sync::watch;
use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, GetForegroundWindow, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
};

use crate::processes;

const SAMPLE_INTERVAL: Duration = Duration::from_millis(500);
const MAX_AGE: Duration = Duration::from_secs(2);
const MAX_PATH_UNITS: usize = 1024;
const MAX_COORDINATE: i64 = 32_768;

/// In physical screen pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Area {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GameWindow {
    /// Never leaves this process.
    pub executable: String,
    pub area: Area,
}

/// None when a size or place is not one a real window has.
fn area(left: i32, top: i32, right: i32, bottom: i32) -> Option<Area> {
    let (width, height) = (
        i64::from(right) - i64::from(left),
        i64::from(bottom) - i64::from(top),
    );
    let near = |n: i32| i64::from(n).abs() <= MAX_COORDINATE;
    let sized = |n: i64| (1..=MAX_COORDINATE).contains(&n);
    if ![left, top, right, bottom].into_iter().all(near) || !sized(width) || !sized(height) {
        return None;
    }
    Some(Area {
        x: left,
        y: top,
        width: i32::try_from(width).ok()?,
        height: i32::try_from(height).ok()?,
    })
}

fn usable_path(path: &str) -> bool {
    path.encode_utf16().count() <= MAX_PATH_UNITS
        && !path.chars().any(char::is_control)
        && Path::new(path).is_absolute()
}

/// None as well when the window changed while it was looked at.
fn sample() -> Option<GameWindow> {
    // SAFETY: Windows checks the window handle in every call; the structures
    // are ours.
    unsafe {
        let window = GetForegroundWindow();
        if window.is_invalid() || !IsWindowVisible(window).as_bool() || IsIconic(window).as_bool() {
            return None;
        }
        let owner = || {
            let mut pid = 0;
            GetWindowThreadProcessId(window, Some(&mut pid));
            pid
        };
        let pid = owner();
        if pid == 0 {
            return None;
        }
        let executable = processes::image_path(pid).ok()?;
        let mut client = RECT::default();
        GetClientRect(window, &mut client).ok()?;
        let mut corners = [
            POINT {
                x: client.left,
                y: client.top,
            },
            POINT {
                x: client.right,
                y: client.bottom,
            },
        ];
        for corner in &mut corners {
            if !ClientToScreen(window, corner).as_bool() {
                return None;
            }
        }
        if GetForegroundWindow() != window || owner() != pid || !usable_path(&executable) {
            return None;
        }
        let [start, end] = corners;
        Some(GameWindow {
            executable,
            area: area(start.x, start.y, end.x, end.y)?,
        })
    }
}

type Sample = Box<dyn Fn() -> Option<GameWindow> + Send + Sync>;

#[derive(Default)]
struct State {
    /// Ends the thread when it is dropped.
    running: Option<std::sync::mpsc::Sender<()>>,
    /// Which start the thread belongs to; an old one publishes nothing.
    turn: u64,
    taken: Option<Instant>,
    disposed: bool,
}

struct Inner {
    sample: Sample,
    state: Mutex<State>,
    frame: watch::Sender<Option<GameWindow>>,
}

pub struct Tracker(Arc<Inner>);

impl Inner {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn publish(&self, frame: Option<GameWindow>) {
        self.frame.send_if_modified(|old| {
            let changed = *old != frame;
            *old = frame;
            changed
        });
    }

    fn run(&self, turn: u64, ended: &std::sync::mpsc::Receiver<()>) {
        loop {
            let frame = (self.sample)();
            {
                let mut state = self.state();
                if state.turn != turn {
                    return;
                }
                state.taken = Some(Instant::now());
                self.publish(frame);
            }
            if ended.recv_timeout(SAMPLE_INTERVAL)
                != Err(std::sync::mpsc::RecvTimeoutError::Timeout)
            {
                return;
            }
        }
    }
}

impl Tracker {
    pub fn new() -> Self {
        Self::with(Box::new(sample))
    }

    fn with(sample: Sample) -> Self {
        Self(Arc::new(Inner {
            sample,
            state: Mutex::default(),
            frame: watch::Sender::new(None),
        }))
    }

    /// Does nothing when it runs already, or after `dispose`.
    pub fn start(&self) {
        let mut state = self.0.state();
        if state.disposed || state.running.is_some() {
            return;
        }
        state.turn += 1;
        let turn = state.turn;
        let (stop, ended) = std::sync::mpsc::channel();
        let inner = Arc::clone(&self.0);
        let thread = std::thread::Builder::new().name("game window".into());
        match thread.spawn(move || inner.run(turn, &ended)) {
            Ok(_) => state.running = Some(stop),
            Err(error) => eprintln!("[game window] {error}"),
        }
    }

    /// The last frame is gone at once, whatever the thread still does.
    pub fn stop(&self) {
        let mut state = self.0.state();
        state.turn += 1;
        state.running = None;
        state.taken = None;
        self.0.publish(None);
    }

    /// Stops for good.
    pub fn dispose(&self) {
        self.stop();
        self.0.state().disposed = true;
    }

    /// The newest frame, unless it is too old to trust.
    pub fn current(&self) -> Option<GameWindow> {
        let state = self.0.state();
        if state.taken?.elapsed() >= MAX_AGE {
            return None;
        }
        self.0.frame.borrow().clone()
    }

    /// Wakes when the program, its place or its size changes.
    pub fn subscribe(&self) -> watch::Receiver<Option<GameWindow>> {
        self.0.frame.subscribe()
    }
}

impl Drop for Tracker {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn game(x: i32) -> GameWindow {
        GameWindow {
            executable: r"C:\Games\Example\game.exe".into(),
            area: area(x, 0, x + 1920, 1080).expect("area"),
        }
    }

    #[test]
    fn areas_are_bounded() {
        assert_eq!(
            area(-1920, 0, 0, 1080),
            Some(Area {
                x: -1920,
                y: 0,
                width: 1920,
                height: 1080
            })
        );
        for (left, top, right, bottom) in [
            (0, 0, 0, 1080),
            (0, 0, 1920, 0),
            (100, 0, 0, 1080),
            (0, 0, 32_769, 1080),
            (-20_000, 0, 20_000, 1080),
            (99_000, 0, 99_100, 100),
            (i32::MIN, 0, i32::MAX, 100),
        ] {
            assert_eq!(area(left, top, right, bottom), None, "{left} {right}");
        }
    }

    #[test]
    fn paths_are_absolute_and_short() {
        assert!(usable_path(r"C:\Games\Çağrı\game.exe"));
        assert!(usable_path(r"\\server\share\game.exe"));
        for bad in [
            "",
            r"relative\game.exe",
            r"C:game.exe",
            "C:\\Games\\a\nb.exe",
            &format!(r"C:\{}.exe", "x".repeat(1024)),
        ] {
            assert!(!usable_path(bad), "{bad:?}");
        }
    }

    #[tokio::test]
    async fn it_reports_changes_until_it_is_stopped() {
        let count = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&count);
        let tracker = Tracker::with(Box::new(move || {
            // The second look is the same as the first.
            let n = counter.fetch_add(1, Ordering::SeqCst);
            Some(game(if n < 2 { 0 } else { 100 }))
        }));
        let mut changes = tracker.subscribe();
        assert_eq!(tracker.current(), None);
        tracker.start();
        tracker.start();
        changes.changed().await.expect("frame");
        assert_eq!(changes.borrow_and_update().clone(), Some(game(0)));
        assert_eq!(tracker.current(), Some(game(0)));
        assert_eq!(count.load(Ordering::SeqCst), 1, "started once");
        changes.changed().await.expect("frame");
        assert_eq!(changes.borrow_and_update().clone(), Some(game(100)));
        assert_eq!(count.load(Ordering::SeqCst), 3);

        tracker.stop();
        assert_eq!(tracker.current(), None);
        changes.changed().await.expect("gone");
        assert_eq!(changes.borrow_and_update().clone(), None);

        tracker.start();
        changes.changed().await.expect("again");
        assert_eq!(tracker.current(), Some(game(100)));
        tracker.dispose();
        let looks = count.load(Ordering::SeqCst);
        tracker.start();
        assert_eq!(tracker.current(), None);
        assert_eq!(count.load(Ordering::SeqCst), looks);
    }

    #[test]
    fn a_look_that_ends_after_stop_is_dropped_and_an_old_frame_expires() {
        let (enter, entered) = std::sync::mpsc::channel();
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let wait = Mutex::new(wait);
        let tracker = Tracker::with(Box::new(move || {
            enter.send(()).expect("test");
            let _ = wait.lock().expect("lock").recv();
            Some(game(0))
        }));
        tracker.start();
        entered.recv().expect("looking");
        tracker.stop();
        go.send(()).expect("go");
        drop(go);
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(tracker.current(), None);
        assert_eq!(*tracker.subscribe().borrow(), None);

        tracker.0.publish(Some(game(0)));
        tracker.0.state().taken = Instant::now().checked_sub(Duration::from_millis(1_900));
        assert_eq!(tracker.current(), Some(game(0)));
        tracker.0.state().taken = Instant::now().checked_sub(MAX_AGE);
        assert_eq!(tracker.current(), None);
    }

    #[test]
    fn one_real_look_gives_a_usable_answer_or_none() {
        if let Some(window) = sample() {
            assert!(usable_path(&window.executable));
            assert!(window.area.width > 0 && window.area.height > 0);
        }
    }
}
