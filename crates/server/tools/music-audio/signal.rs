//! The test signal the stand-in yt-dlp produces and the subscriber tool
//! recognises (contract/parity/music-audio.mjs).
//!
//! A track is named by its 11-character video id, `t<SS>L<FFF>R<FFF>`:
//! SS seconds long, a sine of FFF*10 Hz on the left channel and one of
//! FFF*10 Hz on the right (`t12L044R088`: 12 s, 440 Hz left, 880 Hz
//! right). On top of both channels sits a quieter position tone that
//! steps every 100 ms: slot n of the track (n = position / 100 ms) is
//! 2000 Hz + n * 10 Hz. A listener can therefore tell which track it
//! hears, in which channel, and where in the track every 100 ms of it is.

pub const RATE: u32 = 48_000;
/// Samples per channel in one position slot (100 ms).
pub const SLOT: usize = 4_800;
pub const POSITION_BASE_HZ: f64 = 2_000.0;
pub const POSITION_STEP_HZ: f64 = 10.0;
/// The longest track: 60 s, position tones up to 8 kHz.
pub const MAX_SECONDS: u32 = 60;
const BASE_AMPLITUDE: f64 = 0.35;
const POSITION_AMPLITUDE: f64 = 0.15;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tone {
    pub seconds: u32,
    pub left_hz: f64,
    pub right_hz: f64,
}

/// The track a video id names, if it is a tone id.
pub fn parse(id: &str) -> Option<Tone> {
    let b = id.as_bytes();
    if b.len() != 11 || b[0] != b't' || b[3] != b'L' || b[7] != b'R' {
        return None;
    }
    let num = |s: &str| s.parse::<u32>().ok();
    let seconds = num(&id[1..3])?;
    let left = num(&id[4..7])?;
    let right = num(&id[8..11])?;
    if seconds == 0 || seconds > MAX_SECONDS {
        return None;
    }
    Some(Tone {
        seconds,
        left_hz: f64::from(left) * 10.0,
        right_hz: f64::from(right) * 10.0,
    })
}

/// Interleaved s16 stereo for samples `from..to` (per channel) of a track.
/// Every tone is a whole number of cycles per slot, so the signal is
/// continuous and the same whatever offset it is generated from.
pub fn samples(tone: Tone, from: usize, to: usize) -> Vec<i16> {
    let mut out = Vec::with_capacity((to.saturating_sub(from)) * 2);
    let w = 2.0 * std::f64::consts::PI / f64::from(RATE);
    for n in from..to {
        let slot = (n / SLOT) as f64;
        let t = n as f64;
        let position =
            POSITION_AMPLITUDE * (w * (POSITION_BASE_HZ + slot * POSITION_STEP_HZ) * t).sin();
        for hz in [tone.left_hz, tone.right_hz] {
            let v = BASE_AMPLITUDE * (w * hz * t).sin() + position;
            out.push((v * 32767.0).round() as i16);
        }
    }
    out
}
