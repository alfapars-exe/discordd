//! Where the overlay's buttons are. A click counts only when the pointer is
//! on the button the page names. Port of electron/overlay-action-regions.ts.
use crate::bounds::Rect;

/// A press of one of the panel buttons is 88 by 20.
pub const BUTTON: (f64, f64) = (88.0, 20.0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoiceAction {
    Mute,
    Deafen,
}

impl VoiceAction {
    pub fn name(self) -> &'static str {
        match self {
            Self::Mute => "toggle-mute",
            Self::Deafen => "toggle-deafen",
        }
    }
}

pub fn contains(rect: Rect, (x, y): (f64, f64)) -> bool {
    x >= rect.x && x < rect.x + rect.width && y >= rect.y && y < rect.y + rect.height
}

/// The two round buttons at the lower right of the main overlay window.
pub fn voice_action(cursor: (f64, f64), hud: Rect) -> Option<VoiceAction> {
    if hud.width < 112.0 || hud.height < 64.0 {
        return None;
    }
    let button = |inset: f64| Rect {
        x: hud.x + hud.width - inset,
        y: hud.y + hud.height - 48.0,
        width: 40.0,
        height: 40.0,
    };
    if contains(button(96.0), cursor) {
        Some(VoiceAction::Mute)
    } else if contains(button(48.0), cursor) {
        Some(VoiceAction::Deafen)
    } else {
        None
    }
}

/// The button at the top left of a panel's own window.
pub fn first_button(cursor: (f64, f64), window: Rect) -> bool {
    let (width, height) = BUTTON;
    window.width >= width
        && window.height >= height
        && contains(
            Rect {
                width,
                height,
                ..window
            },
            cursor,
        )
}

/// Top of a reply button inside the notification panel's window.
pub fn reply_top(row: usize) -> f64 {
    [26.0, 58.0, 90.0][row.min(2)]
}

pub fn reply_row(cursor: (f64, f64), window: Rect, rows: usize) -> Option<usize> {
    let (width, height) = BUTTON;
    (0..rows.min(3)).find(|row| {
        let top = reply_top(*row);
        let button = Rect {
            y: window.y + top,
            width,
            height,
            ..window
        };
        window.width >= width && window.height >= top + height && contains(button, cursor)
    })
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

    const HUD: Rect = rect(-1920.0, -100.0, 200.0, 100.0);

    #[test]
    fn the_round_buttons_have_exact_edges_and_a_gap() {
        use VoiceAction::{Deafen, Mute};
        for (x, y, hit) in [
            (-1816.0, -48.0, Some(Mute)),
            (-1777.0, -9.0, Some(Mute)),
            (-1768.0, -48.0, Some(Deafen)),
            (-1737.0, -9.0, Some(Deafen)),
            (-1817.0, -48.0, None),
            (-1776.0, -48.0, None),
            (-1772.0, -28.0, None),
            (-1728.0, -48.0, None),
            (-1768.0, -8.0, None),
            (f64::NAN, -48.0, None),
            (-1816.0, f64::INFINITY, None),
        ] {
            assert_eq!(voice_action((x, y), HUD), hit, "{x} {y}");
        }
        let at = (-1816.0, -48.0);
        assert_eq!(voice_action(at, rect(f64::NAN, -100.0, 200.0, 100.0)), None);
        assert_eq!(
            voice_action(
                at,
                Rect {
                    width: 111.0,
                    ..HUD
                }
            ),
            None
        );
        assert_eq!(
            voice_action(
                at,
                Rect {
                    height: 63.0,
                    ..HUD
                }
            ),
            None
        );
    }

    #[test]
    fn a_panel_button_has_exact_edges() {
        let window = rect(500.0, 700.0, 88.0, 20.0);
        assert!(first_button((500.0, 700.0), window));
        assert!(first_button((587.99, 719.99), window));
        assert!(!first_button((588.0, 710.0), window));
        assert!(!first_button((510.0, 720.0), window));
        assert!(!first_button(
            (510.0, 710.0),
            Rect {
                width: 87.0,
                ..window
            }
        ));
    }

    #[test]
    fn reply_rows_exclude_gaps_and_clipped_rows() {
        let window = rect(-300.0, 100.0, 88.0, 116.0);
        for (x, y, row) in [
            (-300.0, 126.0, Some(0)),
            (-213.0, 145.99, Some(0)),
            (-280.0, 146.0, None),
            (-280.0, 158.0, Some(1)),
            (-280.0, 190.0, Some(2)),
            (-212.0, 126.0, None),
            (f64::NAN, 126.0, None),
        ] {
            assert_eq!(reply_row((x, y), window, 3), row, "{x} {y}");
        }
        assert_eq!(
            reply_row(
                (-280.0, 158.0),
                Rect {
                    height: 52.0,
                    ..window
                },
                1
            ),
            None
        );
        assert_eq!(
            reply_row(
                (-280.0, 158.0),
                Rect {
                    height: 52.0,
                    ..window
                },
                3
            ),
            None
        );
    }
}
