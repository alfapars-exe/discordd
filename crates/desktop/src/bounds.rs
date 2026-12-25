//! Saved window bounds and the screens they may be restored on.
//!
//! The file holds device-independent pixels, as Electron's does. Each
//! monitor's area is scaled about its own top-left corner, so the areas of two
//! monitors never overlap and a saved position names one monitor.
use crate::settings::WindowBounds;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// Physical pixels, as Windows reports them.
#[derive(Debug, Clone, Copy)]
pub struct Screen {
    pub origin: (f64, f64),
    pub work_area: Rect,
    pub scale: f64,
}

impl Screen {
    pub fn to_saved(self, rect: Rect) -> Rect {
        Rect {
            x: self.origin.0 + (rect.x - self.origin.0) / self.scale,
            y: self.origin.1 + (rect.y - self.origin.1) / self.scale,
            width: rect.width / self.scale,
            height: rect.height / self.scale,
        }
    }

    pub fn to_physical(self, rect: Rect) -> Rect {
        Rect {
            x: self.origin.0 + (rect.x - self.origin.0) * self.scale,
            y: self.origin.1 + (rect.y - self.origin.1) * self.scale,
            width: rect.width * self.scale,
            height: rect.height * self.scale,
        }
    }
}

/// Physical bounds to restore, or None when too little of the window would be
/// on any screen (more than 100 by 50 must be).
pub fn restore(saved: WindowBounds, screens: &[Screen]) -> Option<Rect> {
    let rect = Rect {
        x: saved.x,
        y: saved.y,
        width: saved.width,
        height: saved.height,
    };
    screens
        .iter()
        .filter_map(|screen| {
            let area = screen.to_saved(screen.work_area);
            let overlap = |a: f64, a_len: f64, b: f64, b_len: f64| {
                ((a + a_len).min(b + b_len) - a.max(b)).max(0.0)
            };
            let x = overlap(rect.x, rect.width, area.x, area.width);
            let y = overlap(rect.y, rect.height, area.y, area.height);
            (x > 100.0 && y > 50.0).then_some((x * y, screen))
        })
        .max_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, screen)| screen.to_physical(rect))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen(x: f64, y: f64, width: f64, height: f64, scale: f64) -> Screen {
        let work_area = Rect {
            x,
            y,
            width,
            height: height - 40.0,
        };
        Screen {
            origin: (x, y),
            work_area,
            scale,
        }
    }

    fn saved(x: f64, y: f64, width: f64, height: f64) -> WindowBounds {
        WindowBounds {
            x,
            y,
            width,
            height,
            is_maximized: false,
        }
    }

    #[test]
    fn restored_only_when_visible() {
        let one = [screen(0.0, 0.0, 1920.0, 1080.0, 1.0)];
        let visible = |x, y| restore(saved(x, y, 1280.0, 800.0), &one).is_some();
        assert!(visible(100.0, 100.0));
        // Exactly 100 columns, then 101; exactly 50 rows, then 51.
        assert!(!visible(1820.0, 0.0));
        assert!(visible(1819.0, 0.0));
        assert!(!visible(0.0, 990.0));
        assert!(visible(0.0, 989.0));
        assert!(!visible(-3000.0, 0.0));
        assert!(restore(saved(0.0, 0.0, 1280.0, 800.0), &[]).is_none());
    }

    #[test]
    fn mixed_scales_round_trip_to_the_same_monitor() {
        let screens = [
            screen(0.0, 0.0, 1920.0, 1080.0, 1.0),
            screen(1920.0, 0.0, 3840.0, 2160.0, 2.0),
            screen(-2560.0, -200.0, 2560.0, 1440.0, 1.5),
        ];
        for (at, x, y) in [(0, 50.0, 60.0), (1, 2400.0, 300.0), (2, -2300.0, 10.0)] {
            let physical = Rect {
                x,
                y,
                width: 1410.0,
                height: 900.0,
            };
            let kept = screens[at].to_saved(physical);
            let back = restore(saved(kept.x, kept.y, kept.width, kept.height), &screens);
            assert_eq!(back, Some(physical), "monitor {at}");
        }
    }
}
