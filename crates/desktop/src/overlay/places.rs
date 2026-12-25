//! Between the overlay's device-independent pixels and the screen's own.
use crate::bounds::{Rect, Screen};
use crate::foreground::Area;

fn overlap(a: Rect, b: Rect) -> Option<Rect> {
    let (x, y) = (a.x.max(b.x), a.y.max(b.y));
    let width = (a.x + a.width).min(b.x + b.width) - x;
    let height = (a.y + a.height).min(b.y + b.height) - y;
    (width > 0.0 && height > 0.0).then_some(Rect {
        x,
        y,
        width,
        height,
    })
}

/// How far apart two rectangles are, squared.
fn distance(a: Rect, b: Rect) -> f64 {
    let gap = |a: f64, a_len: f64, b: f64, b_len: f64| (b - (a + a_len)).max(a - (b + b_len));
    let x = gap(a.x, a.width, b.x, b.width).max(0.0);
    let y = gap(a.y, a.height, b.y, b.height).max(0.0);
    x * x + y * y
}

/// The screen with the most of the rectangle, or the nearest one.
fn screen_of(screens: &[Screen], rect: Rect, area: impl Fn(&Screen) -> Rect) -> Option<Screen> {
    let shared = |screen: &Screen| overlap(rect, area(screen)).map_or(0.0, |r| r.width * r.height);
    let key = |screen: &Screen| (shared(screen), -distance(rect, area(screen)));
    let better = |a: &&Screen, b: &&Screen| {
        let (a, b) = (key(a), key(b));
        a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1))
    };
    screens.iter().max_by(better).copied()
}

fn work_area(screen: &Screen) -> Rect {
    screen.to_saved(screen.work_area)
}

/// The screen a window with these bounds belongs to.
pub fn screen_for(screens: &[Screen], rect: Rect) -> Option<Screen> {
    screen_of(screens, rect, work_area)
}

/// A rectangle of the screen's own pixels.
pub fn logical(screens: &[Screen], rect: Rect) -> Option<Rect> {
    let screen = screen_of(screens, rect, |screen| screen.work_area)?;
    Some(screen.to_saved(rect))
}

/// The part of a game's window the overlay may use.
pub fn visible(screens: &[Screen], area: Area) -> Option<Rect> {
    let physical = Rect {
        x: area.x.into(),
        y: area.y.into(),
        width: area.width.into(),
        height: area.height.into(),
    };
    let screen = screen_of(screens, physical, |screen| screen.work_area)?;
    overlap(screen.to_saved(physical), work_area(&screen))
}

pub fn point(screens: &[Screen], (x, y): (f64, f64)) -> Option<(f64, f64)> {
    let at = Rect {
        x,
        y,
        width: 0.0,
        height: 0.0,
    };
    logical(screens, at).map(|at| (at.x, at.y))
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn rect(x: f64, y: f64, width: f64, height: f64) -> Rect {
        Rect {
            x,
            y,
            width,
            height,
        }
    }

    /// One ordinary screen, and one at 200 % to its right.
    fn screens() -> [Screen; 2] {
        [
            Screen {
                origin: (0.0, 0.0),
                work_area: rect(0.0, 0.0, 1920.0, 1040.0),
                scale: 1.0,
            },
            Screen {
                origin: (1920.0, 0.0),
                work_area: rect(1920.0, 0.0, 3840.0, 2080.0),
                scale: 2.0,
            },
        ]
    }

    fn game(x: i32, y: i32, width: i32, height: i32) -> Option<Rect> {
        let area = Area {
            x,
            y,
            width,
            height,
        };
        visible(&screens(), area)
    }

    #[test]
    fn a_game_counts_only_where_it_is_seen() {
        assert_eq!(game(0, 0, 1920, 1080), Some(rect(0.0, 0.0, 1920.0, 1040.0)));
        assert_eq!(
            game(-200, 100, 800, 600),
            Some(rect(0.0, 100.0, 600.0, 600.0))
        );
        assert_eq!(
            game(2020, 200, 1000, 800),
            Some(rect(1970.0, 100.0, 500.0, 400.0))
        );
        assert_eq!(game(-5000, -5000, 100, 100), None);
        let area = Area {
            x: 0,
            y: 0,
            width: 9,
            height: 9,
        };
        assert_eq!(visible(&[], area), None);
    }

    #[test]
    fn points_and_windows_find_their_screen() {
        let screens = screens();
        assert_eq!(point(&screens, (100.0, 50.0)), Some((100.0, 50.0)));
        assert_eq!(point(&screens, (2120.0, 50.0)), Some((2020.0, 25.0)));
        assert_eq!(point(&[], (0.0, 0.0)), None);
        let scale = |rect| screen_for(&screens, rect).map(|screen| screen.scale);
        assert_eq!(scale(rect(10.0, 10.0, 300.0, 400.0)), Some(1.0));
        assert_eq!(scale(rect(1900.0, 10.0, 300.0, 400.0)), Some(2.0));
        assert_eq!(scale(rect(-900.0, 10.0, 300.0, 400.0)), Some(1.0));
        assert_eq!(
            screen_for(&[], rect(0.0, 0.0, 1.0, 1.0)).map(|s| s.scale),
            None
        );
    }
}
