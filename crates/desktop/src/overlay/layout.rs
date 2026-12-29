//! Where the person dragged the overlay, for the desktop and for each game.
//! Port of electron/overlay-layout-store.ts and its file. No path or title of
//! a game is in it.
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use serde::{Deserialize, Serialize};

use super::contract::is_uuid;
use crate::files::write_atomic;

const MAX_CONTEXTS: usize = 33;
const MAX_BYTES: u64 = 16 * 1024;
pub const DESKTOP: &str = "desktop";

/// Fractions of the free room, 0 to 1.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

type Layouts = BTreeMap<String, Point>;

#[derive(Serialize, Deserialize)]
struct Document {
    version: f64,
    layouts: Layouts,
}

/// The file and what was last read from it.
pub struct Layout {
    path: PathBuf,
    cache: Mutex<Option<Layouts>>,
}

fn known(context: &str) -> bool {
    context == DESKTOP || context.strip_prefix("game:").is_some_and(is_uuid)
}

fn usable(point: Point) -> bool {
    [point.x, point.y].iter().all(|n| (0.0..=1.0).contains(n))
}

/// Whatever is not exactly such a file counts as no layout at all.
fn read(path: &Path) -> Option<Layouts> {
    // Not `metadata`, which would follow a link.
    let found = fs::symlink_metadata(path).ok()?;
    if !found.is_file() || found.len() > MAX_BYTES {
        return None;
    }
    let mut text = Vec::new();
    let file = File::open(path).ok()?;
    file.take(MAX_BYTES + 1).read_to_end(&mut text).ok()?;
    if text.len() as u64 > MAX_BYTES {
        return None;
    }
    let document: Document = serde_json::from_slice(&text).ok()?;
    let layouts = document.layouts;
    #[allow(clippy::float_cmp)]
    let valid = document.version == 1.0
        && layouts.len() <= MAX_CONTEXTS
        && layouts
            .iter()
            .all(|(key, point)| known(key) && usable(*point));
    valid.then_some(layouts)
}

fn write(path: &Path, layouts: &Layouts) -> bool {
    let replaceable = match fs::symlink_metadata(path) {
        Ok(found) => found.is_file(),
        Err(error) => error.kind() == io::ErrorKind::NotFound,
    };
    let text = serde_json::json!({ "version": 1, "layouts": layouts }).to_string();
    replaceable && text.len() as u64 <= MAX_BYTES && write_atomic(path, text.as_bytes()).is_ok()
}

impl Layout {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            cache: Mutex::new(None),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Option<Layouts>> {
        self.cache.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A change that cannot be written does not happen.
    fn change(&self, edit: impl FnOnce(&mut Layouts) -> bool) -> bool {
        let mut cache = self.lock();
        let current = cache.get_or_insert_with(|| read(&self.path).unwrap_or_default());
        let mut next = current.clone();
        if !edit(&mut next) {
            return false;
        }
        let written = write(&self.path, &next);
        if written {
            *current = next;
        }
        written
    }

    pub fn get(&self, context: &str) -> Option<Point> {
        let mut cache = self.lock();
        let layouts = cache.get_or_insert_with(|| read(&self.path).unwrap_or_default());
        layouts.get(context).copied()
    }

    pub fn set(&self, context: &str, point: Point) -> bool {
        known(context)
            && usable(point)
            && self.change(|layouts| {
                let room = layouts.contains_key(context) || layouts.len() < MAX_CONTEXTS;
                if room {
                    layouts.insert(context.to_owned(), point);
                }
                room
            })
    }

    /// Whether the place is gone, also when there was none.
    pub fn remove(&self, context: &str) -> bool {
        known(context)
            && (self.get(context).is_none()
                || self.change(|layouts| layouts.remove(context).is_some()))
    }

    pub fn reset(&self) -> bool {
        self.change(|layouts| {
            layouts.clear();
            true
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::test_dir;

    fn game(number: u32) -> String {
        format!("game:00000000-0000-4000-8000-{number:012}")
    }

    const fn at(x: f64, y: f64) -> Point {
        Point { x, y }
    }

    fn store(name: &str) -> (PathBuf, Layout) {
        let path = test_dir(name).join("layout.json");
        (path.clone(), Layout::new(path))
    }

    #[test]
    fn places_are_kept_for_the_desktop_and_each_game() {
        let (path, layout) = store("layout-keep");
        assert!(layout.set(DESKTOP, at(0.25, 1.0)));
        assert!(layout.set(&game(1), at(1.0, 0.0)));
        assert!(layout.set(&game(2), at(0.5, 0.5)));
        assert_eq!(layout.get(DESKTOP), Some(at(0.25, 1.0)));
        let again = Layout::new(path.clone());
        assert_eq!(again.get(&game(1)), Some(at(1.0, 0.0)));
        assert!(again.remove(&game(1)) && again.remove(&game(1)));
        assert_eq!(
            (again.get(&game(1)), again.get(&game(2))),
            (None, Some(at(0.5, 0.5)))
        );
        assert!(again.reset());
        assert_eq!(Layout::new(path.clone()).get(DESKTOP), None);
        // Electron reads the same file.
        assert_eq!(
            fs::read_to_string(path).unwrap(),
            r#"{"layouts":{},"version":1}"#
        );
    }

    #[test]
    fn a_file_of_the_electron_version_is_read() {
        let (path, layout) = store("layout-electron");
        fs::write(
            &path,
            r#"{"version":1,"layouts":{"desktop":{"x":0,"y":0.75}}}"#,
        )
        .unwrap();
        assert_eq!(layout.get(DESKTOP), Some(at(0.0, 0.75)));
    }

    #[test]
    fn wrong_contexts_and_places_are_refused_and_so_is_the_34th() {
        let (_, layout) = store("layout-refuse");
        assert!(!layout.set("game:C:\\Games\\title.exe", at(0.5, 0.5)));
        for point in [at(f64::NAN, 0.5), at(1.01, 0.5), at(0.5, -0.01)] {
            assert!(!layout.set(DESKTOP, point));
        }
        assert!(layout.set(DESKTOP, at(0.5, 0.5)));
        assert!((0..32).all(|n| layout.set(&game(n), at(0.5, 0.5))));
        assert!(!layout.set(&game(32), at(0.5, 0.5)));
        assert!(layout.set(&game(31), at(0.1, 0.5)));
    }

    #[test]
    fn a_file_that_is_not_exactly_a_layout_counts_as_none() {
        let long = "x".repeat(16 * 1024 + 1);
        for text in [
            r#"{"version":2,"layouts":{"desktop":{"x":0.5,"y":0.5}}}"#,
            r#"{"version":1,"layouts":{"desktop":{"x":0.5,"y":0.5,"z":1}}}"#,
            r#"{"version":1,"layouts":{"desktop":{"x":0.5,"y":2}}}"#,
            r#"{"version":1,"layouts":{"other":{"x":0.5,"y":0.5}}}"#,
            "{",
            &long,
        ] {
            let (path, layout) = store("layout-broken");
            fs::write(&path, text).unwrap();
            assert_eq!(layout.get(DESKTOP), None);
            assert!(layout.set(DESKTOP, at(0.5, 0.5)));
        }
    }

    #[test]
    fn a_failed_write_changes_nothing() {
        let (path, layout) = store("layout-fail");
        assert!(layout.set(DESKTOP, at(0.2, 0.3)));
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        assert!(!layout.set(DESKTOP, at(0.9, 0.8)));
        assert!(!layout.reset());
        assert_eq!(layout.get(DESKTOP), Some(at(0.2, 0.3)));
        assert_eq!(Layout::new(path).get(DESKTOP), None);
    }

    #[test]
    fn a_link_is_neither_read_nor_replaced() {
        let (path, layout) = store("layout-link");
        let victim = path.with_file_name("victim.json");
        let text = r#"{"version":1,"layouts":{"desktop":{"x":0.5,"y":0.5}}}"#;
        fs::write(&victim, text).unwrap();
        // Needs a right that not every account has.
        if std::os::windows::fs::symlink_file(&victim, &path).is_err() {
            return;
        }
        assert_eq!(layout.get(DESKTOP), None);
        assert!(!layout.set(DESKTOP, at(0.1, 0.2)));
        assert_eq!(fs::read_to_string(&victim).unwrap(), text);
    }
}
