//! Test runs only: the pointer, the window in front and the shortcut come
//! from lines of a file next to the hooks file, so that no test depends on
//! what the person at this computer does, and none disturbs it.
//!
//! ```text
//! cursor 100 200                   the pointer, in device-independent pixels
//! front {"path":"C:\\a.exe","x":0,"y":0,"width":800,"height":600}
//! front null                       no game window in front
//! press                            the shortcut
//! drag 300 400                     the main overlay is dragged to this place
//! state                            writes down each window as Windows has it
//! ```
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde_json::Value;
use tauri::AppHandle;

use super::driver::on_main;
use super::panes;
use crate::foreground::{Area, GameWindow};

#[derive(Default)]
struct State {
    cursor: Option<(f64, f64)>,
    front: Option<GameWindow>,
}

pub struct Rehearsal {
    script: PathBuf,
    state: Arc<Mutex<State>>,
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

fn point(text: &str) -> Option<(f64, f64)> {
    let (x, y) = text.split_once(' ')?;
    Some((x.parse().ok()?, y.parse().ok()?))
}

fn game(text: &str) -> Option<GameWindow> {
    let value: Value = serde_json::from_str(text).ok()?;
    let side = |name: &str| i32::try_from(value[name].as_i64()?).ok();
    Some(GameWindow {
        executable: value["path"].as_str()?.into(),
        area: Area {
            x: side("x")?,
            y: side("y")?,
            width: side("width")?,
            height: side("height")?,
        },
    })
}

impl Rehearsal {
    pub fn new(hooks: PathBuf) -> Self {
        let mut script = hooks.into_os_string();
        script.push(".overlay");
        Self {
            script: script.into(),
            state: Arc::default(),
        }
    }

    pub fn cursor(&self) -> Option<(f64, f64)> {
        lock(&self.state).cursor
    }

    pub fn front(&self) -> Option<GameWindow> {
        lock(&self.state).front.clone()
    }

    pub fn follow(&self, app: &AppHandle) {
        let (script, state, app) = (self.script.clone(), Arc::clone(&self.state), app.clone());
        std::thread::spawn(move || {
            let mut done = 0;
            loop {
                let text = std::fs::read_to_string(&script).unwrap_or_default();
                // Only whole lines.
                let end = text.rfind('\n').map_or(0, |at| at + 1);
                for line in text.get(done..end).unwrap_or("").lines() {
                    play(&app, &state, line.trim());
                }
                done = done.max(end);
                std::thread::sleep(Duration::from_millis(20));
            }
        });
    }
}

fn play(app: &AppHandle, state: &Mutex<State>, line: &str) {
    let (what, rest) = line.split_once(' ').unwrap_or((line, ""));
    match what {
        "cursor" => lock(state).cursor = point(rest),
        "front" => {
            lock(state).front = game(rest);
            on_main(app, |overlay, _| overlay.front_changed());
        }
        "press" => on_main(app, |overlay, _| overlay.press()),
        "drag" => {
            if let Some((x, y)) = point(rest) {
                on_main(app, move |_, app| panes::drag(app, x, y));
            }
        }
        "state" => on_main(app, |_, app| panes::describe(app)),
        _ => {}
    }
}
