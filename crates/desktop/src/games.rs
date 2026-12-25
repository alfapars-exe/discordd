//! The games a person has registered, and which of them runs. Port of
//! electron/registered-games.ts; the file has the same form, so either shell
//! can read what the other wrote.
//!
//! Paths stay in this process: the page gets names and ids. Without the
//! person's consent nothing is looked for unless the settings page asks.
use std::fs::File;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use cookie::time::OffsetDateTime;
use cookie::time::format_description::well_known::Rfc3339;
use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::files;
use crate::processes::{self, Process};

const MAX_GAMES: usize = 32;
const MAX_REGISTRY_BYTES: u64 = 64 * 1024;
const MAX_PATH_UNITS: usize = 1024;
const MAX_NAME_UNITS: usize = 80;
const MAX_FILE_NAME_UNITS: usize = 255;
const SCAN_LIMIT: Duration = Duration::from_secs(3);
const LAST_SEEN_INTERVAL: Duration = Duration::from_secs(60);
const BACKGROUND_INTERVAL: Duration = Duration::from_secs(30);
const ACTIVITY_MAX_AGE: Duration = Duration::from_secs(90);

const UNREADABLE: &str = "Local game registry could not be read.";
const TOO_LARGE: &str = "Local game registry exceeds its size limit.";
const TOO_MANY: &str = "Local game registry exceeds its game limit.";
const INVALID: &str = "Local game registry is invalid; saved registrations were left untouched.";
const UNSAVED: &str = "Local game registry could not be saved.";
const STOPPED: &str = "Local game detection is stopped.";
const BAD_NAME: &str =
    "A game name of 1 to 80 characters without control characters or path separators is required.";

type Answer<T> = Result<T, String>;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub enum JoinAdapter {
    #[default]
    #[serde(rename = "none")]
    None,
    #[serde(rename = "cs2-steam")]
    Cs2Steam,
}

impl JoinAdapter {
    pub fn parse(value: &Value) -> Answer<Self> {
        match value.as_str() {
            Some("none") => Ok(Self::None),
            Some("cs2-steam") => Ok(Self::Cs2Steam),
            _ => Err("Unsupported game join adapter.".into()),
        }
    }
}

/// As it is in the file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    id: String,
    executable_path: String,
    display_name: String,
    share_allowed: bool,
    join_adapter: JoinAdapter,
    overlay_allowed: bool,
    last_seen_at: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Availability {
    Available,
    Missing,
    Unreadable,
}

/// What the page may know of a game.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PublicGame {
    pub id: String,
    pub display_name: String,
    pub executable_name: String,
    pub share_allowed: bool,
    pub join_adapter: JoinAdapter,
    pub overlay_allowed: bool,
    pub availability: Availability,
    /// None when it cannot be told.
    pub running: Option<bool>,
    pub last_seen_at: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    /// "available", or "unavailable" when the programs could not be listed.
    pub detection: &'static str,
    pub background_detection_enabled: bool,
    pub games: Vec<PublicGame>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Activity {
    pub enabled: bool,
    pub game: Option<ActiveGame>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActiveGame {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub canonical_game_id: Option<&'static str>,
}

/// What the registry asks of the machine.
pub trait Machine: Send + Sync + 'static {
    fn probe(&self, path: &Path) -> Availability;
    /// Names are in lower case. Errors are not passed on.
    fn scan(&self, names: &[String]) -> Result<Vec<Process>, String>;
    fn now(&self) -> OffsetDateTime;
}

pub struct ThisMachine;

impl Machine for ThisMachine {
    fn probe(&self, path: &Path) -> Availability {
        match std::fs::metadata(path) {
            Ok(file) if file.is_file() => Availability::Available,
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
                Availability::Missing
            }
            _ => Availability::Unreadable,
        }
    }

    fn scan(&self, names: &[String]) -> Result<Vec<Process>, String> {
        processes::running(names).map_err(|e| e.to_string())
    }

    fn now(&self) -> OffsetDateTime {
        OffsetDateTime::now_utc()
    }
}

fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

fn file_name(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or("")
}

fn is_exe(path: &str) -> bool {
    Path::new(path)
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
}

/// The same file under one spelling.
pub fn normalized(path: &str) -> String {
    let path = path.strip_prefix(r"\\?\").unwrap_or(path);
    path.replace('/', "\\").to_lowercase()
}

/// An absolute program path without `.` and `..`, or None.
fn program(path: &str) -> Option<String> {
    if units(path) > MAX_PATH_UNITS || !Path::new(path).is_absolute() || !is_exe(path) {
        return None;
    }
    let path = std::path::absolute(path).ok()?.to_str()?.to_owned();
    let fits = units(&path) <= MAX_PATH_UNITS && units(file_name(&path)) <= MAX_FILE_NAME_UNITS;
    (fits && is_exe(&path)).then_some(path)
}

fn default_name(path: &str) -> String {
    let name = file_name(path);
    let stem = &name[..name.len().saturating_sub(4)];
    let clean: String = stem.chars().filter(|c| !c.is_ascii_control()).collect();
    let mut left = MAX_NAME_UNITS;
    let short: String = clean
        .trim()
        .chars()
        .take_while(|c| {
            let fits = c.len_utf16() <= left;
            left = left.saturating_sub(c.len_utf16());
            fits
        })
        .collect();
    if short.is_empty() {
        "Game".into()
    } else {
        short
    }
}

/// A title only: a path is refused, and nothing is cut off silently.
pub fn check_name(value: &Value) -> Answer<String> {
    let name = value.as_str().ok_or(BAD_NAME)?;
    let bad = |c: char| c.is_ascii_control() || matches!(c, '/' | '\\');
    if units(name) > MAX_NAME_UNITS || name.contains(bad) || name.trim().is_empty() {
        return Err(BAD_NAME.into());
    }
    Ok(name.trim().into())
}

pub fn is_game_id(id: &str) -> bool {
    id.len() == 36 && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
}

fn parse_time(text: &str) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(text, &Rfc3339).ok()
}

/// As JavaScript's `toISOString`.
fn iso(time: OffsetDateTime) -> String {
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        time.year(),
        u8::from(time.month()),
        time.day(),
        time.hour(),
        time.minute(),
        time.second(),
        time.millisecond()
    )
}

impl Record {
    /// None when it does not name a program; lesser faults get the default.
    fn parse(row: &Value) -> Option<Self> {
        let id = row["id"].as_str().filter(|id| is_game_id(id))?;
        let path = program(row["executablePath"].as_str()?)?;
        let seen = row["lastSeenAt"]
            .as_str()
            .filter(|s| parse_time(s).is_some());
        Some(Self {
            id: id.into(),
            display_name: check_name(&row["displayName"]).unwrap_or_else(|_| default_name(&path)),
            executable_path: path,
            share_allowed: row["shareAllowed"] == true,
            join_adapter: JoinAdapter::parse(&row["joinAdapter"]).unwrap_or_default(),
            overlay_allowed: row["overlayAllowed"] == true,
            last_seen_at: seen.map(Into::into),
        })
    }

    fn public(&self, running: Option<bool>, availability: Availability) -> PublicGame {
        PublicGame {
            id: self.id.clone(),
            display_name: self.display_name.clone(),
            executable_name: file_name(&self.executable_path).into(),
            share_allowed: self.share_allowed,
            join_adapter: self.join_adapter,
            overlay_allowed: self.overlay_allowed,
            availability,
            running,
            last_seen_at: self.last_seen_at.clone(),
        }
    }
}

/// The consent to look in the background, and the games.
fn read(path: &Path) -> Answer<(bool, Vec<Record>)> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok((false, Vec::new())),
        Err(_) => return Err(UNREADABLE.into()),
    };
    let mut bytes = Vec::new();
    file.take(MAX_REGISTRY_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| UNREADABLE)?;
    if bytes.len() as u64 > MAX_REGISTRY_BYTES {
        return Err(TOO_LARGE.into());
    }
    let saved: Value = serde_json::from_slice(&bytes).map_err(|_| INVALID)?;
    let rows = saved["games"].as_array().ok_or(INVALID)?;
    let background = match saved.get("backgroundDetectionEnabled") {
        None => false,
        Some(Value::Bool(on)) => *on,
        Some(_) => return Err(INVALID.into()),
    };
    if saved["version"].as_f64() != Some(1.0) {
        return Err(INVALID.into());
    }
    if rows.len() > MAX_GAMES {
        return Err(TOO_MANY.into());
    }
    let games: Option<Vec<_>> = rows.iter().map(Record::parse).collect();
    Ok((background, games.ok_or(INVALID)?))
}

fn write(path: &Path, background: bool, games: &[Record]) -> Answer<()> {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Saved<'a> {
        version: u8,
        background_detection_enabled: bool,
        games: &'a [Record],
    }
    let bytes = serde_json::to_vec(&Saved {
        version: 1,
        background_detection_enabled: background,
        games,
    })
    .map_err(|_| UNSAVED)?;
    if bytes.len() as u64 > MAX_REGISTRY_BYTES {
        return Err(TOO_LARGE.into());
    }
    files::write_atomic(path, &bytes).map_err(|_| UNSAVED.into())
}

struct Cached {
    at: OffsetDateTime,
    /// Those that ran, by id.
    running: Vec<String>,
}

/// One look at the running programs that everyone who asks meanwhile shares.
struct Flight {
    /// The consent it needs; None once a person has asked for it.
    background: Option<u64>,
    /// Closed when the look is over.
    result: watch::Receiver<Option<Answer<Snapshot>>>,
}

#[derive(Default)]
struct State {
    loaded: bool,
    background: bool,
    games: Vec<Record>,
    /// Changes when background detection stops or starts, so that work begun
    /// under an earlier consent is dropped.
    generation: u64,
    ticking: Option<JoinHandle<()>>,
    flight: Option<Flight>,
    cached: Option<Cached>,
    disposed: bool,
}

impl State {
    fn stop_background(&mut self) {
        self.generation += 1;
        if let Some(ticking) = self.ticking.take() {
            ticking.abort();
        }
        self.cached = None;
    }

    fn consents(&self, generation: u64) -> bool {
        !self.disposed && self.background && self.generation == generation
    }

    fn flight_may_go_on(&self) -> bool {
        match self.flight.as_ref().and_then(|f| f.background) {
            Some(generation) => self.consents(generation),
            None => !self.disposed,
        }
    }
}

struct Inner {
    path: PathBuf,
    machine: Arc<dyn Machine>,
    /// One change or look at a time; `state` is never held while waiting.
    queue: tokio::sync::Mutex<()>,
    state: Mutex<State>,
}

#[derive(Clone)]
pub struct Games(Arc<Inner>);

impl Games {
    pub fn new(path: PathBuf, machine: impl Machine) -> Self {
        Self(Arc::new(Inner {
            path,
            machine: Arc::new(machine),
            queue: tokio::sync::Mutex::default(),
            state: Mutex::default(),
        }))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The state with the file read into it. Needs the queue. A file that
    /// cannot be used is an error each time, and is never written over.
    fn loaded(&self) -> Answer<MutexGuard<'_, State>> {
        let mut state = self.state();
        if !state.loaded {
            (state.background, state.games) = read(&self.0.path)?;
            state.loaded = true;
        }
        Ok(state)
    }

    /// Starts background detection if the person allowed it earlier.
    pub async fn initialize(&self) -> Answer<()> {
        let _turn = self.0.queue.lock().await;
        let mut state = self.loaded()?;
        self.start_background(&mut state);
        Ok(())
    }

    /// The id and the program of each game the overlay may cover.
    pub async fn overlay_targets(&self) -> Answer<Vec<(String, String)>> {
        let _turn = self.0.queue.lock().await;
        let state = self.loaded()?;
        let allowed = state.games.iter().filter(|game| game.overlay_allowed);
        let target = |game: &Record| (game.id.clone(), normalized(&game.executable_path));
        Ok(allowed.map(target).collect())
    }

    pub fn dispose(&self) {
        let mut state = self.state();
        state.disposed = true;
        state.stop_background();
    }

    fn start_background(&self, state: &mut State) {
        if state.disposed || !state.background || state.ticking.is_some() {
            return;
        }
        state.generation += 1;
        let (games, generation) = (self.clone(), state.generation);
        state.ticking = Some(tokio::spawn(async move {
            let mut ticks = tokio::time::interval(BACKGROUND_INTERVAL);
            ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                ticks.tick().await;
                if games.look(Some(generation)).await.is_err() {
                    let mut state = games.state();
                    if state.generation == generation {
                        state.cached = None;
                    }
                }
            }
        }));
    }

    /// The registered games and which of them run now.
    pub async fn snapshot(&self) -> Answer<Snapshot> {
        self.look(None).await
    }

    async fn look(&self, background: Option<u64>) -> Answer<Snapshot> {
        let mut result = {
            let mut state = self.state();
            if state.disposed {
                return Err(STOPPED.into());
            }
            match &mut state.flight {
                Some(flight) if flight.result.has_changed().is_ok() => {
                    // Once a person waits for it, it no longer depends on the
                    // consent, and is not kept for the background either.
                    if background.is_none() {
                        flight.background = None;
                    }
                    flight.result.clone()
                }
                _ => {
                    let (done, result) = watch::channel(None);
                    state.flight = Some(Flight {
                        background,
                        result: result.clone(),
                    });
                    let games = self.clone();
                    tokio::spawn(async move {
                        let snapshot = games.fly().await;
                        done.send_replace(Some(snapshot));
                    });
                    result
                }
            }
        };
        let answer = result.wait_for(Option::is_some).await;
        answer
            .ok()
            .and_then(|answer| answer.clone())
            .unwrap_or_else(|| Err(STOPPED.into()))
    }

    async fn fly(&self) -> Answer<Snapshot> {
        let _turn = self.0.queue.lock().await;
        // Not even the file is read for a look nobody wants any more.
        if !self.state().flight_may_go_on() {
            return Err(STOPPED.into());
        }
        let mut games = self.loaded()?.games.clone();
        let paths: Vec<_> = games.iter().map(|g| g.executable_path.clone()).collect();
        let machine = Arc::clone(&self.0.machine);
        let available = tokio::task::spawn_blocking(move || {
            let probe = |path: &String| machine.probe(Path::new(path));
            paths.iter().map(probe).collect::<Vec<_>>()
        })
        .await
        .map_err(|_| STOPPED)?;
        let mut names: Vec<String> = games
            .iter()
            .zip(&available)
            .filter(|(_, a)| **a == Availability::Available)
            .map(|(game, _)| file_name(&game.executable_path).to_lowercase())
            .collect();
        names.sort_unstable();
        names.dedup();
        if !self.state().flight_may_go_on() {
            return Err(STOPPED.into());
        }
        let found = if names.is_empty() {
            Some(Vec::new())
        } else {
            let machine = Arc::clone(&self.0.machine);
            let scan = tokio::task::spawn_blocking(move || machine.scan(&names));
            let found = tokio::time::timeout(SCAN_LIMIT, scan).await;
            found.ok().and_then(Result::ok).and_then(Result::ok)
        };
        if !self.state().flight_may_go_on() {
            return Err(STOPPED.into());
        }
        let now = self.0.machine.now();
        let mut seen = false;
        let public: Vec<_> = games
            .iter_mut()
            .zip(available)
            .map(|(game, available)| {
                let running = match &found {
                    Some(found) if available == Availability::Available => {
                        runs(&game.executable_path, found)
                    }
                    _ => None,
                };
                if running == Some(true) && due(game.last_seen_at.as_deref(), now) {
                    game.last_seen_at = Some(iso(now));
                    seen = true;
                }
                game.public(running, available)
            })
            .collect();
        let background = self.state().background;
        if seen {
            write(&self.0.path, background, &games)?;
            self.state().games = games;
        }
        let snapshot = Snapshot {
            detection: if found.is_some() {
                "available"
            } else {
                "unavailable"
            },
            background_detection_enabled: background,
            games: public,
        };
        self.remember(&snapshot, now);
        Ok(snapshot)
    }

    /// Only what background detection finds is shown to others.
    fn remember(&self, snapshot: &Snapshot, now: OffsetDateTime) {
        let mut state = self.state();
        let consented = state.flight.as_ref().and_then(|f| f.background);
        if !consented.is_some_and(|generation| state.consents(generation)) {
            return;
        }
        let running = snapshot.games.iter().filter(|g| g.running == Some(true));
        state.cached = (snapshot.detection == "available").then(|| Cached {
            at: now,
            running: running.map(|g| g.id.clone()).collect(),
        });
    }

    /// The game to show to others. Looks at nothing itself.
    pub async fn activity(&self) -> Activity {
        let mut answer = Activity {
            enabled: false,
            game: None,
        };
        if !self.state().loaded {
            let _turn = self.0.queue.lock().await;
            if self.loaded().is_err() {
                return answer;
            }
        }
        let mut state = self.state();
        if state.disposed || !state.background {
            return answer;
        }
        answer.enabled = true;
        let now = self.0.machine.now();
        if state
            .cached
            .as_ref()
            .is_some_and(|c| c.at > now || now - c.at > ACTIVITY_MAX_AGE)
        {
            state.cached = None;
        }
        let Some(cached) = &state.cached else {
            return answer;
        };
        answer.game = state
            .games
            .iter()
            .filter(|g| g.share_allowed && cached.running.contains(&g.id))
            .min_by(|a, b| a.id.cmp(&b.id))
            .map(|g| ActiveGame {
                id: g.id.clone(),
                name: g.display_name.clone(),
                canonical_game_id: (g.join_adapter == JoinAdapter::Cs2Steam).then_some("steam:730"),
            });
        answer
    }

    pub async fn set_background(&self, on: bool) -> Answer<bool> {
        {
            let mut state = self.state();
            if state.disposed {
                return Ok(false);
            }
            // At once, not when a look that is under way lets us.
            if !on {
                state.stop_background();
            }
        }
        let _turn = self.0.queue.lock().await;
        let games = {
            let mut state = self.loaded()?;
            if state.background == on {
                self.start_background(&mut state);
                return Ok(true);
            }
            state.games.clone()
        };
        let saved = write(&self.0.path, on, &games);
        let mut state = self.state();
        if saved.is_ok() {
            state.background = on;
        }
        state.cached = None;
        self.start_background(&mut state);
        saved.map(|()| true)
    }

    pub async fn add(&self, path: &str) -> Answer<PublicGame> {
        let path = program(path).ok_or("A selected Windows executable is required.")?;
        let (machine, file) = (Arc::clone(&self.0.machine), PathBuf::from(&path));
        let found = tokio::task::spawn_blocking(move || machine.probe(&file)).await;
        if !found.is_ok_and(|a| a == Availability::Available) {
            return Err("The selected executable is missing or cannot be verified.".into());
        }
        let _turn = self.0.queue.lock().await;
        let (background, mut games) = {
            let state = self.loaded()?;
            (state.background, state.games.clone())
        };
        let same = |g: &&Record| normalized(&g.executable_path) == normalized(&path);
        if let Some(game) = games.iter().find(same) {
            return Ok(game.public(None, Availability::Available));
        }
        if games.len() >= MAX_GAMES {
            return Err(format!("At most {MAX_GAMES} games can be registered."));
        }
        let game = Record {
            id: uuid::Uuid::new_v4().to_string(),
            display_name: default_name(&path),
            executable_path: path,
            share_allowed: false,
            join_adapter: JoinAdapter::None,
            overlay_allowed: false,
            last_seen_at: None,
        };
        let public = game.public(None, Availability::Available);
        games.push(game);
        self.save(background, games)?;
        Ok(public)
    }

    pub async fn remove(&self, id: &str) -> Answer<bool> {
        self.change(|games| {
            let before = games.len();
            games.retain(|g| g.id != id);
            games.len() < before
        })
        .await
    }

    pub async fn set_name(&self, id: &str, name: String) -> Answer<bool> {
        self.edit(id, |game| game.display_name = name).await
    }

    pub async fn set_sharing(&self, id: &str, allowed: bool) -> Answer<bool> {
        self.edit(id, |game| game.share_allowed = allowed).await
    }

    pub async fn set_overlay(&self, id: &str, allowed: bool) -> Answer<bool> {
        self.edit(id, |game| game.overlay_allowed = allowed).await
    }

    pub async fn set_join_adapter(&self, id: &str, adapter: JoinAdapter) -> Answer<bool> {
        self.edit(id, |game| game.join_adapter = adapter).await
    }

    /// False when there is no such game.
    async fn edit(&self, id: &str, edit: impl FnOnce(&mut Record)) -> Answer<bool> {
        self.change(|games| {
            let game = games.iter_mut().find(|g| g.id == id);
            game.map(edit).is_some()
        })
        .await
    }

    /// Changes a copy, which counts only once it is on the disk.
    async fn change(&self, change: impl FnOnce(&mut Vec<Record>) -> bool) -> Answer<bool> {
        if self.state().disposed {
            return Ok(false);
        }
        let _turn = self.0.queue.lock().await;
        let (background, games, same) = {
            let state = self.loaded()?;
            let mut games = state.games.clone();
            if !change(&mut games) {
                return Ok(false);
            }
            let same = games == state.games;
            (state.background, games, same)
        };
        if !same {
            self.save(background, games)?;
        }
        Ok(true)
    }

    fn save(&self, background: bool, games: Vec<Record>) -> Answer<()> {
        write(&self.0.path, background, &games)?;
        let mut state = self.state();
        let shown = |games: &[Record]| -> Vec<_> {
            let choices = |g: &Record| {
                let name = g.display_name.clone();
                (g.id.clone(), name, g.share_allowed, g.join_adapter)
            };
            games.iter().map(choices).collect()
        };
        // Found under other choices: nothing is shown until the next look.
        if shown(&state.games) != shown(&games) {
            state.cached = None;
        }
        state.games = games;
        Ok(())
    }
}

/// None when a program with the right name keeps its path to itself.
fn runs(path: &str, found: &[Process]) -> Option<bool> {
    let (path, name) = (normalized(path), file_name(path).to_lowercase());
    let mut hidden = false;
    for process in found.iter().filter(|p| p.name == name) {
        match &process.path {
            Some(other) if normalized(other) == path => return Some(true),
            Some(_) => {}
            None => hidden = true,
        }
    }
    (!hidden).then_some(false)
}

fn due(last: Option<&str>, now: OffsetDateTime) -> bool {
    last.and_then(parse_time)
        .is_none_or(|last| now - last >= LAST_SEEN_INTERVAL)
}

impl Snapshot {
    /// With what the overlay can do: this shell runs on Windows only.
    pub fn answer(self) -> Value {
        let mut answer = json!(self);
        answer["overlaySupport"] = json!("available");
        answer
    }
}

#[cfg(test)]
mod tests;
