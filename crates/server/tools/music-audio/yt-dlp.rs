//! A stand-in for yt-dlp in the music audio tests: it honours the three
//! command lines the servers use and reaches no network.
//!
//! - metadata (`--print %(.{id,...})j ... -- <url>`): one JSON line for
//!   the video the URL names;
//! - search (`... -- ytsearch5:<query>`): one JSON line;
//! - play (`-o - ... [--download-sections *N-inf] -- <url>`): the track
//!   as a streamed 48 kHz stereo s16 WAV on stdout, from second N.
//!
//! Video ids: see signal.rs for tones. An id starting with `fail` has
//! metadata but fails to play the way yt-dlp reports a removed video.
//! An id starting with `x` breaks as broken.rs says.
//! The metadata of an id starting with `slow` takes two minutes; a console
//! event does not end it, so that the server has to.
//! With MUSIC_AUDIO_ARGV_LOG set, every invocation's arguments are
//! appended to that file as one JSON array per line.

#[allow(dead_code)] // each stand-in uses its half
#[path = "broken.rs"]
mod broken;
#[path = "signal.rs"]
mod signal;

use broken::Broken;

use std::io::Write;

fn json_string(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn video_id(url: &str) -> Option<&str> {
    let after = url.split("v=").nth(1)?;
    Some(after.split(['&', '#']).next().unwrap_or(after))
}

fn metadata(id: &str) -> Option<String> {
    let (title, seconds) = if let Some(tone) = signal::parse(id) {
        (
            format!("Tone {} / {} Hz", tone.left_hz, tone.right_hz),
            tone.seconds,
        )
    } else if id.starts_with("fail") && id.len() == 11 {
        ("Removed video".to_string(), 30)
    } else if Broken::parse(id).is_some() {
        ("Broken track".to_string(), 40)
    } else {
        return None;
    };
    Some(format!(
        "{{\"id\":{},\"title\":{},\"uploader\":\"Stand-in\",\"channel\":\"Stand-in channel\",\"duration\":{seconds},\"thumbnail\":null}}",
        json_string(id),
        json_string(&title)
    ))
}

fn wav_header(broken: Option<Broken>) -> Vec<u8> {
    // A streamed WAV: the sizes are unknown.
    let size = broken.map_or([0xff; 4], Broken::riff_size);
    let mut h = Vec::with_capacity(44);
    h.extend_from_slice(b"RIFF");
    h.extend_from_slice(&size);
    h.extend_from_slice(b"WAVEfmt ");
    h.extend_from_slice(&16u32.to_le_bytes());
    h.extend_from_slice(&1u16.to_le_bytes());
    h.extend_from_slice(&2u16.to_le_bytes());
    h.extend_from_slice(&signal::RATE.to_le_bytes());
    h.extend_from_slice(&(signal::RATE * 4).to_le_bytes());
    h.extend_from_slice(&4u16.to_le_bytes());
    h.extend_from_slice(&16u16.to_le_bytes());
    h.extend_from_slice(b"data");
    h.extend_from_slice(&u32::MAX.to_le_bytes());
    h
}

/// The end of a yt-dlp that breaks, after its audio.
fn break_off(b: Broken) -> ! {
    let line = |text: &str| eprintln!("ERROR: {text}");
    match b.what {
        // An exit code or a signal without a word.
        b'c' => {}
        // What yt-dlp says, one of each kind the servers tell apart, with
        // a warning of another kind before it.
        b'e' => {
            eprintln!("WARNING: [youtube] Private video, retrying (1/3)...");
            if b.n == 8 {
                // Bytes that are no UTF-8, in a line short enough to stay whole.
                let _ = std::io::stderr().write_all(b"ERROR: \xff\xe2\x82 ");
            }
            line(
                [
                    "unable to download video data: HTTP Error 403: Forbidden",
                    "[youtube] x: Sign in to confirm you\u{2019}re not a bot. Use --cookies",
                    "[youtube] x: Sign in to confirm your age. This video may be inappropriate for some users.",
                    "[youtube] x: The uploader has not made this video available in your country",
                    "[youtube] x: Unable to download webpage: HTTP Error 429: Too Many Requests",
                    "[download] Got error: The read operation timed out",
                    "HICHAT_MUSIC_ERROR:rate_limited",
                    "HICHAT_MUSIC_ERROR:nonsense",
                    "something nobody has a rule for",
                    "",
                ][usize::from(b.n)],
            );
            std::process::exit(1)
        }
        b'z' => {
            broken::flood();
            std::process::exit(1)
        }
        // Alive and silent, for the stall watchdog.
        b'w' => std::thread::sleep(std::time::Duration::from_secs(120)),
        _ => {}
    }
    broken::end(b.n)
}

#[cfg(windows)]
fn ignore_console_events() {
    extern "system" fn handled(_: u32) -> i32 {
        1
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetConsoleCtrlHandler(handler: extern "system" fn(u32) -> i32, add: i32) -> i32;
    }
    unsafe { SetConsoleCtrlHandler(handled, 1) };
}

#[cfg(not(windows))]
fn ignore_console_events() {}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Ok(path) = std::env::var("MUSIC_AUDIO_ARGV_LOG")
        && let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
    {
        let line: Vec<String> = args.iter().map(|a| json_string(a)).collect();
        // One write: both tools append to the log at once.
        let _ = f.write_all(format!("[\"yt-dlp\",{}]\n", line.join(",")).as_bytes());
    }
    if args.iter().any(|a| a == "--version") {
        println!("2026.10.21");
        return;
    }
    let target = args.last().cloned().unwrap_or_default();
    let play = args.windows(2).any(|w| w[0] == "-o" && w[1] == "-");
    if let Some(query) = target.strip_prefix("ytsearch5:") {
        let _ = query;
        println!("{}", metadata("t12L044R088").expect("tone id"));
        return;
    }
    let Some(id) = video_id(&target) else {
        eprintln!("ERROR: [generic] Unsupported URL: {target}");
        std::process::exit(1);
    };
    if !play && id.starts_with("slow") {
        ignore_console_events();
        std::thread::sleep(std::time::Duration::from_secs(120));
    }
    if !play {
        match metadata(id) {
            Some(line) => println!("{line}"),
            None => {
                eprintln!("ERROR: [youtube] {id}: Video unavailable");
                std::process::exit(1);
            }
        }
        return;
    }
    let breaks = Broken::parse(id);
    let id = breaks.map_or(id, |_| broken::TONE);
    let Some(tone) = signal::parse(id) else {
        eprintln!("WARNING: [youtube] {id}: stand-in has no formats for this id");
        eprintln!(
            "ERROR: [youtube] {id}: Video unavailable. This video has been removed by the uploader"
        );
        std::process::exit(1);
    };
    let offset = args
        .windows(2)
        .find(|w| w[0] == "--download-sections")
        .and_then(|w| {
            w[1].strip_prefix('*')?
                .strip_suffix("-inf")?
                .parse::<usize>()
                .ok()
        })
        .unwrap_or(0);
    let rate = signal::RATE as usize;
    let ours = breaks.filter(|b| b.who == b'y');
    let seconds = ours.map_or(tone.seconds, |b| u32::from(b.seconds));
    let end = seconds as usize * rate;
    if let Some(b) = ours
        && b.seconds == 0
    {
        break_off(b);
    }
    let mut out = std::io::stdout().lock();
    if out.write_all(&wav_header(breaks)).is_err() {
        return;
    }
    // One second at a time: the reader (ffmpeg -re) sets the pace.
    let mut at = (offset * rate).min(end);
    while at < end {
        let to = (at + rate).min(end);
        let bytes: Vec<u8> = signal::samples(tone, at, to)
            .into_iter()
            .flat_map(i16::to_le_bytes)
            .collect();
        if out.write_all(&bytes).is_err() {
            // The reader went away (skip, seek, stop).
            std::process::exit(1);
        }
        at = to;
    }
    let _ = out.flush();
    if let Some(b) = ours {
        break_off(b);
    }
}
