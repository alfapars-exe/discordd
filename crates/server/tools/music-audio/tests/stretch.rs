//! Why the listener does not stretch time. The one on libwebrtc did, as a
//! browser does: its jitter buffer now and then took a pitch period out of
//! the sound or put one in, faded over that period. Track D, more than 50 dB
//! between the channels in every 100 ms window when its packets are played
//! as they are, loses about 15 dB in the window with a single such splice.
//! What was measured live is in parity-notes/music.md ("The packets").

use hichat_music_audio_tools::listener::tone::analyse;
use hichat_music_audio_tools::signal;

const PACKET: usize = 960;
const WINDOW: usize = signal::SLOT;

/// The scenario's tracks C and D, each from an ffmpeg of its own, through
/// one decoder: D's sound with the state C leaves.
fn track_d() -> Vec<[i16; 2]> {
    let mut decoder = opus2::Decoder::new(48_000, opus2::Channels::Stereo).unwrap();
    let mut out = Vec::new();
    for (id, packets) in [("t06L044R132", 75), ("t20L066R088", 150)] {
        let tone = signal::parse(id).unwrap();
        let mut encoder =
            opus2::Encoder::new(48_000, opus2::Channels::Stereo, opus2::Application::Audio)
                .unwrap();
        encoder.set_bitrate(opus2::Bitrate::Bits(128_000)).unwrap();
        out.clear();
        for i in 0..packets {
            let pcm = signal::samples(tone, i * PACKET, (i + 1) * PACKET);
            let opus = encoder.encode_vec(&pcm, 4000).unwrap();
            let mut heard = vec![0i16; PACKET * 2];
            decoder.decode(&opus, &mut heard, false).unwrap();
            out.extend(heard.as_chunks::<2>().0);
        }
    }
    out
}

/// The lesser separation of the two channels in the window at `at`.
fn separation(pcm: &[[i16; 2]], at: usize) -> f64 {
    let v = analyse(pcm[at..at + WINDOW].as_flattened());
    assert_eq!(
        (v["l_hz"].as_f64(), v["r_hz"].as_f64()),
        (Some(660.0), Some(880.0))
    );
    v["l_sep"]
        .as_f64()
        .unwrap()
        .min(v["r_sep"].as_f64().unwrap())
}

/// `a` fading into `b`.
fn fade(a: &[[i16; 2]], b: &[[i16; 2]]) -> Vec<[i16; 2]> {
    let n = a.len() as f64;
    a.iter()
        .zip(b)
        .enumerate()
        .map(|(i, (a, b))| {
            let w = i as f64 / n;
            [0, 1].map(|c| (f64::from(a[c]) * (1.0 - w) + f64::from(b[c]) * w).round() as i16)
        })
        .collect()
}

/// The sound with `p` samples taken out at `at`, or put in.
fn splice(pcm: &[[i16; 2]], at: usize, p: usize, longer: bool) -> Vec<[i16; 2]> {
    let (a, b) = (&pcm[at..at + p], &pcm[at + p..at + 2 * p]);
    if longer {
        [&pcm[..at + p], &fade(b, a), &pcm[at + p..]].concat()
    } else {
        [&pcm[..at], &fade(a, b), &pcm[at + 2 * p..]].concat()
    }
}

#[test]
fn a_time_stretch_costs_the_separation() {
    let pcm = track_d();
    // As they are, wherever the windows begin among the packets, and
    // without the first two and the last two, as the script measures.
    let whole = pcm.len() / WINDOW;
    let clean = (0..5)
        .flat_map(|k| (2..whole - 2).map(move |w| w * WINDOW + k * PACKET))
        .map(|at| separation(&pcm, at))
        .fold(f64::MAX, f64::min);

    // One splice in a window. A stretch takes one lag for both channels, 2.5
    // to 15 ms, by how like itself the sound is; a whole number of periods
    // of the left channel's 660 Hz is one of the right's 880 Hz only for
    // every third.
    let mut least = Vec::new();
    for periods in 2..=9 {
        let p = periods * 48_000 / 660;
        let mut db = f64::MAX;
        for (n, at) in (48_000..96_000).step_by(997).enumerate() {
            let from = at - (n * 617) % (WINDOW - 1500);
            for longer in [false, true] {
                db = db.min(separation(&splice(&pcm, at, p, longer), from));
            }
        }
        least.push(db);
    }
    println!("as they are {clean} dB; with a splice of 2 to 9 periods of 660 Hz {least:?}");
    assert!(clean > 50.0, "{clean}");
    for (i, db) in least.iter().enumerate() {
        let whole_in_both = (i + 2) % 3 == 0;
        assert_eq!(*db > 45.0, whole_in_both, "{least:?}");
        assert!(whole_in_both || *db < 40.0, "{least:?}");
    }
}
