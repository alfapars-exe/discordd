//! What a 100 ms window of decoded audio holds: levels, base tones,
//! channel separation and the position tone of the test signal.

use crate::signal;
use serde_json::{Value, json};

/// The base tones a test track can carry (Hz).
const BASE_TONES: [f64; 4] = [440.0, 660.0, 880.0, 1320.0];
/// Position slots a track can have (signal::MAX_SECONDS at 10 per second).
const POSITION_SLOTS: usize = 600;
/// Below this a channel is silent (dBFS).
const SILENCE_DB: f64 = -60.0;

/// The power of one frequency in a block (Goertzel), as the amplitude of
/// a sine that would produce it, in dBFS.
fn tone_db(samples: &[f64], hz: f64) -> f64 {
    let w = 2.0 * std::f64::consts::PI * hz / f64::from(signal::RATE);
    let coeff = 2.0 * w.cos();
    let (mut s1, mut s2) = (0.0f64, 0.0f64);
    for &x in samples {
        let s0 = x + coeff * s1 - s2;
        s2 = s1;
        s1 = s0;
    }
    let power = s1 * s1 + s2 * s2 - coeff * s1 * s2;
    let amplitude = 2.0 * power.max(0.0).sqrt() / samples.len() as f64;
    20.0 * amplitude.max(1e-9).log10()
}

fn rms_db(samples: &[f64]) -> f64 {
    let mean = samples.iter().map(|x| x * x).sum::<f64>() / samples.len().max(1) as f64;
    20.0 * mean.sqrt().max(1e-9).log10()
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

/// One 100 ms window of interleaved stereo.
pub fn analyse(window: &[i16]) -> Value {
    let left: Vec<f64> = window
        .iter()
        .step_by(2)
        .map(|&s| f64::from(s) / 32768.0)
        .collect();
    let right: Vec<f64> = window
        .iter()
        .skip(1)
        .step_by(2)
        .map(|&s| f64::from(s) / 32768.0)
        .collect();
    let (l_db, r_db) = (rms_db(&left), rms_db(&right));
    let strongest = |own: &[f64], other: &[f64]| -> (Value, Value) {
        let (hz, db) = BASE_TONES
            .iter()
            .map(|&hz| (hz, tone_db(own, hz)))
            .fold((0.0, f64::MIN), |a, b| if b.1 > a.1 { b } else { a });
        if db < SILENCE_DB {
            return (Value::Null, Value::Null);
        }
        (json!(hz), json!(round1(db - tone_db(other, hz))))
    };
    let (l_hz, l_sep) = strongest(&left, &right);
    let (r_hz, r_sep) = strongest(&right, &left);
    let mid: Vec<f64> = left
        .iter()
        .zip(&right)
        .map(|(a, b)| (a + b) / 2.0)
        .collect();
    let (slot, slot_db) = (0..POSITION_SLOTS)
        .map(|n| {
            let hz = signal::POSITION_BASE_HZ + n as f64 * signal::POSITION_STEP_HZ;
            (n, tone_db(&mid, hz))
        })
        .fold((0, f64::MIN), |a, b| if b.1 > a.1 { b } else { a });
    json!({
        "ev": "audio",
        "l_db": round1(l_db), "r_db": round1(r_db),
        "l_hz": l_hz, "r_hz": r_hz, "l_sep": l_sep, "r_sep": r_sep,
        "pos": if slot_db < SILENCE_DB { Value::Null } else { json!(slot) },
    })
}
