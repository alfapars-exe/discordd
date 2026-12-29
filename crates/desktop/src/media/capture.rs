//! The running video captures. Each has one thread that owns its graphics
//! objects, takes the newest frame when the next one is due, and drops the
//! rest: nothing in here can queue up.
use serde_json::json;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager};
use tokio::sync::oneshot;
use windows::Foundation::TypedEventHandler;
use windows_core::Result;

use super::convert::{Wanted, nv12_len};
use super::native::{Alive, Event, Mta};
use super::sources::{Source, Target};
use super::transport::Ring;
use super::video::{self, Converter, Device, Frame, Path, Session};
use crate::Shell;

/// A still picture is sent again this often: a viewer who joins needs one,
/// and an encoder that starves gives up.
const REPEAT: Duration = Duration::from_millis(250);
/// How often to look whether the source is still there.
const LOOK: Duration = Duration::from_millis(250);
/// Without a first picture by then the page gets its track anyway.
const FIRST_FRAME: Duration = Duration::from_secs(1);
const SLOTS: usize = 4;
const SLOTS_LARGE: usize = 2;
const LARGE: usize = 3840 * 2160 * 3 / 2;
/// Restarts after a lost graphics device, forgotten after a quiet while.
const RESTARTS: u32 = 3;
const QUIET: Duration = Duration::from_secs(30);

/// What the page and the thread share about one capture.
struct Control {
    stop: AtomicBool,
    wake: Event,
    /// With a number that goes up with every change.
    wanted: Mutex<(Wanted, u32)>,
}

#[derive(Default)]
struct All {
    /// Goes up when the page changes.
    epoch: u64,
    last: u32,
    running: HashMap<u32, Arc<Control>>,
}

#[derive(Default)]
pub struct Captures {
    all: Mutex<All>,
    threads: Arc<AtomicUsize>,
}

pub struct Started {
    pub id: u32,
    pub size: (u32, u32),
}

impl Captures {
    fn all(&self) -> MutexGuard<'_, All> {
        self.all.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Read before asking the person, and given back with the choice.
    pub fn epoch(&self) -> u64 {
        self.all().epoch
    }

    pub fn busy(&self) -> bool {
        self.threads.load(SeqCst) > 0
    }

    /// None when the page that asked is gone.
    pub async fn start(
        self: &Arc<Self>,
        app: &AppHandle,
        source: &Source,
        wanted: Wanted,
        path: Path,
        epoch: u64,
    ) -> std::result::Result<Option<Started>, String> {
        let control = Arc::new(Control {
            stop: AtomicBool::new(false),
            wake: Event::new().map_err(|e| e.to_string())?,
            wanted: Mutex::new((wanted, 0)),
        });
        let id = {
            let mut all = self.all();
            if all.epoch != epoch {
                return Ok(None);
            }
            all.last += 1;
            let id = all.last;
            all.running.insert(id, Arc::clone(&control));
            id
        };
        let (tx, rx) = oneshot::channel();
        let worker = Worker {
            app: app.clone(),
            id,
            target: source.target,
            path,
            control: Arc::clone(&control),
            first: Some(tx),
            began: Instant::now(),
            due: 0.0,
            last_at: 0,
            ring: None,
        };
        let (this, alive) = (Arc::clone(self), Alive::new(&self.threads));
        let spawned = std::thread::Builder::new()
            .name("screen-capture".into())
            .spawn(move || {
                let _alive = alive;
                worker.run();
                this.all().running.remove(&id);
            });
        if spawned.is_err() {
            self.stop(id);
            return Err("the capture thread could not be started".into());
        }
        let size = match rx.await {
            Ok(size) => size?,
            Err(_) => return Err("the source is gone".into()),
        };
        let current = self.all().epoch == epoch;
        Ok(current.then_some(Started { id, size }))
    }

    /// The number that the first picture made to the new wishes carries.
    pub fn update(&self, id: u32, wanted: Wanted) -> Option<u32> {
        let control = Arc::clone(self.all().running.get(&id)?);
        let mut now = control
            .wanted
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *now = (wanted, now.1 + 1);
        let _ = control.wake.set();
        Some(now.1)
    }

    pub fn stop(&self, id: u32) -> bool {
        let control = self.all().running.remove(&id);
        control.map(|control| control.end()).is_some()
    }

    pub fn retire(&self) {
        let mut all = self.all();
        all.epoch += 1;
        for (_, control) in all.running.drain() {
            control.end();
        }
    }
}

impl Control {
    fn end(&self) {
        self.stop.store(true, SeqCst);
        let _ = self.wake.set();
    }

    fn wanted(&self) -> (Wanted, u32) {
        *self.wanted.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The next time on the grid after `now`. A grid, and not "last time plus a
/// period": a 240 Hz screen would otherwise give 48 pictures for 60.
fn next_due(due: f64, now: f64, period: f64) -> f64 {
    if now < due {
        due
    } else {
        due + ((now - due) / period).floor().mul_add(period, period)
    }
}

struct Worker {
    app: AppHandle,
    id: u32,
    target: Target,
    path: Path,
    control: Arc<Control>,
    first: Option<oneshot::Sender<std::result::Result<(u32, u32), String>>>,
    began: Instant,
    /// Microseconds since `began`.
    due: f64,
    last_at: u64,
    ring: Option<Ring>,
}

/// Why the loop ended.
enum End {
    Asked,
    SourceGone,
}

impl Worker {
    fn run(mut self) {
        let result = self.run_with_restarts();
        self.app.state::<Shell>().identity.note("capture ended");
        if let Err(error) = &result {
            eprintln!("[capture] ended: {error}");
        }
        if let (Some(first), Err(error)) = (self.first.take(), &result) {
            let _ = first.send(Err(error.clone()));
        }
        if !matches!(result, Ok(End::Asked)) {
            super::tell(&self.app, "video-end", json!({ "capture": self.id }));
        }
    }

    fn run_with_restarts(&mut self) -> std::result::Result<End, String> {
        let _mta = Mta::enter().map_err(|e| e.to_string())?;
        let mut restarts = 0;
        loop {
            let began = Instant::now();
            let error = match self.capture() {
                Ok(end) => return Ok(end),
                Err(error) => error,
            };
            if self.control.stop.load(SeqCst) {
                return Ok(End::Asked);
            }
            if !self.target.exists() {
                return Ok(End::SourceGone);
            }
            if began.elapsed() > QUIET {
                restarts = 0;
            }
            restarts += 1;
            if restarts > RESTARTS || self.first.is_some() {
                return Err(error);
            }
            eprintln!("[capture] starting again after: {error}");
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    fn now(&self) -> f64 {
        self.began.elapsed().as_secs_f64() * 1_000_000.0
    }

    fn capture(&mut self) -> std::result::Result<End, String> {
        let text = |error: windows_core::Error| error.to_string();
        let device = Device::new(self.path).map_err(text)?;
        let item = video::item(self.target).map_err(text)?;
        let closed = Arc::new(AtomicBool::new(false));
        let (gone, control) = (Arc::clone(&closed), Arc::clone(&self.control));
        item.Closed(&TypedEventHandler::new(move |_, _| {
            gone.store(true, SeqCst);
            control.wake.set()
        }))
        .map_err(text)?;
        let control = Arc::clone(&self.control);
        let arrived = Box::new(move || drop(control.wake.set()));
        let (mut wanted, mut revision) = self.control.wanted();
        let mut session =
            Session::start(&device, &item, wanted.cursor, Some(arrived)).map_err(text)?;

        let started = Instant::now();
        let mut looked = started;
        let mut sent = started;
        // Kept after it was sent: new wishes need it again.
        let mut newest: Option<Frame> = None;
        let mut unsent = false;
        let mut converter: Option<Converter> = None;
        loop {
            let pause = if unsent {
                (self.due - self.now()).max(0.0) / 1_000.0
            } else {
                f64::from(REPEAT.subsec_millis()) / 2.0
            };
            self.control.wake.wait(pause.ceil() as u32).map_err(text)?;
            if self.control.stop.load(SeqCst) {
                return Ok(End::Asked);
            }
            if closed.load(SeqCst) {
                return Ok(End::SourceGone);
            }
            if looked.elapsed() > LOOK {
                looked = Instant::now();
                if !self.target.exists() {
                    return Ok(End::SourceGone);
                }
                if device.lost() {
                    return Err("the graphics device was lost".into());
                }
            }
            let now = self.control.wanted();
            if now.1 != revision {
                if now.0.cursor != wanted.cursor {
                    session.show_cursor(now.0.cursor);
                }
                (wanted, revision) = now;
                unsent = newest.is_some();
            }
            // A minimised window has no picture; its last one stays.
            let fresh = session.newest().map_err(text)?;
            if let Some(frame) = fresh
                && frame.content.0 > 0
                && frame.content.1 > 0
                && !self.target.minimised()
            {
                newest = Some(frame);
                unsent = true;
            }
            if self.first.is_some() && started.elapsed() > FIRST_FRAME {
                let size = item.Size().map_err(text)?;
                self.answer(wanted.fit((size.Width.max(1) as u32, size.Height.max(1) as u32)));
            }
            if self.now() < self.due {
                continue;
            }
            if unsent && let Some(frame) = &newest {
                let to = wanted.fit(frame.content);
                if !converter.as_ref().is_some_and(|c| c.fits(frame, to)) {
                    converter = Some(Converter::new(&device, self.path, frame, to));
                }
                let Some(converter) = &mut converter else {
                    continue;
                };
                let picture = |out: &mut [u8]| -> Result<()> {
                    converter.convert(&device, frame)?;
                    converter.read(&device, out)
                };
                // Without a free slot the frame waits for the next time, or
                // for a newer one to take its place.
                if self.send(to, (wanted, revision), picture)? {
                    sent = Instant::now();
                    let source = frame.source;
                    unsent = false;
                    session.follow(source).map_err(text)?;
                    self.answer(to);
                }
            } else if let Some(converter) = &converter
                && sent.elapsed() > REPEAT
                && self.send(converter.to, (wanted, revision), |out| {
                    converter.read(&device, out)
                })?
            {
                sent = Instant::now();
            }
        }
    }

    fn answer(&mut self, size: (u32, u32)) {
        if let Some(first) = self.first.take() {
            let _ = first.send(Ok(size));
        }
    }

    /// False when the page has not given a slot back yet.
    fn send(
        &mut self,
        size: (u32, u32),
        (wanted, revision): (Wanted, u32),
        picture: impl FnOnce(&mut [u8]) -> Result<()>,
    ) -> std::result::Result<bool, String> {
        let need = nv12_len(size);
        if self.ring.as_ref().is_none_or(|ring| ring.slot_len < need) {
            // Room for the whole box, or for some growth: a window that is
            // being pulled larger must not need new memory for every frame.
            let full = wanted.width.zip(wanted.height).map_or(0, nv12_len);
            let room = need.max(full.min(LARGE)).max(need + need / 4);
            let slots = if room > LARGE { SLOTS_LARGE } else { SLOTS };
            self.ring = None;
            self.ring = Some(Ring::new(&self.app, slots, room)?);
        }
        let now = self.now();
        self.due = next_due(self.due, now, wanted.period());
        let Some(ring) = &mut self.ring else {
            return Ok(false);
        };
        let Some(slot) = ring.write(picture).map_err(|e| e.to_string())? else {
            return Ok(false);
        };
        self.last_at = (now as u64).max(self.last_at + 1);
        super::tell(
            &self.app,
            "video",
            json!({
                "capture": self.id, "id": ring.id, "slot": slot,
                "width": size.0, "height": size.1, "at": self.last_at, "revision": revision,
            }),
        );
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pace_is_kept_on_fast_and_slow_screens() {
        for (screen, wanted, expected) in [
            (240.0, 60.0, 60),
            (240.0, 30.0, 30),
            (144.0, 60.0, 60),
            (60.0, 30.0, 30),
            (60.0, 60.0, 60),
            (60.0, 120.0, 60),
        ] {
            let (mut due, mut sent) = (0.0, 0);
            for frame in 0..(10.0 * screen) as u32 {
                // Half a millisecond late, every other time.
                let at = |frame| f64::from(frame) * 1e6 / screen + f64::from(frame % 2) * 500.0;
                // A frame waits until it is due or a newer one is there.
                let now = at(frame).max(due);
                if now < at(frame + 1) {
                    due = next_due(due, now, 1e6 / wanted);
                    sent += 1;
                }
            }
            let rate = f64::from(sent) / 10.0;
            assert!(
                (rate - f64::from(expected)).abs() < 2.0,
                "{screen} {wanted} {rate}"
            );
        }
        // After a long pause there is no burst to catch up.
        let due = next_due(0.0, 5_000_000.0, 16_666.0);
        assert!(due > 5_000_000.0 && due <= 5_016_666.0);
    }

    #[test]
    fn a_new_page_ends_the_captures_and_refuses_the_old_choice() {
        let captures = Captures::default();
        let control = Arc::new(Control {
            stop: AtomicBool::new(false),
            wake: Event::new().expect("event"),
            wanted: Mutex::new((Wanted::check(&json!({})).expect("wanted"), 0)),
        });
        captures.all().running.insert(7, Arc::clone(&control));
        let epoch = captures.epoch();
        let other = Wanted::check(&json!({ "frameRate": 5 })).expect("wanted");
        assert_eq!(captures.update(8, other), None);
        assert_eq!(captures.update(7, other), Some(1));
        assert_eq!(control.wanted(), (other, 1));
        captures.retire();
        assert!(control.stop.load(SeqCst));
        assert_ne!(captures.epoch(), epoch);
        assert!(!captures.stop(7));
    }
}
