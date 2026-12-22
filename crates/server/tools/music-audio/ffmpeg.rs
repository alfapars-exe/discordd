//! A stand-in for ffmpeg in the music audio tests. It honours the two
//! command lines the servers use for a track:
//!
//! - Go:   `... -re -i pipe:0 -vn -ac 2 -ar 48000 -c:a libopus -b:a 128k
//!   -application audio -frame_duration 20 -page_duration 20000 -f ogg pipe:1`
//! - Rust: `... -re -i pipe:0 -vn -ac 2 -ar 48000 -c:a pcm_s16le -f s16le pipe:1`
//!
//! The input is the stand-in yt-dlp's WAV (48 kHz stereo s16). It is read
//! at its native rate, as `-re` does, and written either as raw PCM or as
//! Ogg/Opus with one 20 ms packet per page (libopus through the opus2
//! crate, 128 kbit/s, application "audio"). An empty input writes nothing
//! and exits 1, which is what ffmpeg does with one.

use std::io::{Read, Write};
use std::time::{Duration, Instant};

const FRAME_BYTES: usize = 960 * 2 * 2;
const FRAME: Duration = Duration::from_millis(20);
const PRE_SKIP: u16 = 312;

fn crc(data: &[u8]) -> u32 {
    let mut crc = 0u32;
    for &b in data {
        crc ^= u32::from(b) << 24;
        for _ in 0..8 {
            crc = if crc & 0x8000_0000 != 0 {
                (crc << 1) ^ 0x04c1_1db7
            } else {
                crc << 1
            };
        }
    }
    crc
}

/// One Ogg page holding one packet (below 255 * 255 bytes).
fn page(flags: u8, granule: u64, serial: u32, sequence: u32, packet: &[u8]) -> Vec<u8> {
    let mut p = Vec::with_capacity(packet.len() + 64);
    p.extend_from_slice(b"OggS");
    p.push(0);
    p.push(flags);
    p.extend_from_slice(&granule.to_le_bytes());
    p.extend_from_slice(&serial.to_le_bytes());
    p.extend_from_slice(&sequence.to_le_bytes());
    p.extend_from_slice(&[0; 4]);
    let mut lacing = vec![255u8; packet.len() / 255];
    lacing.push((packet.len() % 255) as u8);
    p.push(lacing.len() as u8);
    p.extend_from_slice(&lacing);
    p.extend_from_slice(packet);
    let sum = crc(&p);
    p[22..26].copy_from_slice(&sum.to_le_bytes());
    p
}

fn opus_head() -> Vec<u8> {
    let mut h = Vec::new();
    h.extend_from_slice(b"OpusHead");
    h.push(1);
    h.push(2);
    h.extend_from_slice(&PRE_SKIP.to_le_bytes());
    h.extend_from_slice(&48_000u32.to_le_bytes());
    h.extend_from_slice(&0u16.to_le_bytes());
    h.push(0);
    h
}

fn opus_tags() -> Vec<u8> {
    let vendor = b"stand-in";
    let mut t = Vec::new();
    t.extend_from_slice(b"OpusTags");
    t.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
    t.extend_from_slice(vendor);
    t.extend_from_slice(&0u32.to_le_bytes());
    t
}

/// Reads up to one frame; the count is short only at the end of input.
fn read_frame(input: &mut impl Read, buf: &mut [u8]) -> usize {
    let mut filled = 0;
    while filled < buf.len() {
        match input.read(&mut buf[filled..]) {
            Ok(0) | Err(_) => break,
            Ok(n) => filled += n,
        }
    }
    filled
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Ok(path) = std::env::var("MUSIC_AUDIO_ARGV_LOG")
        && let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
    {
        let line: Vec<String> = args.iter().map(|a| format!("{a:?}")).collect();
        let _ = writeln!(f, "[\"ffmpeg\",{}]", line.join(","));
    }
    if args.iter().any(|a| a == "-version") {
        println!("ffmpeg version stand-in");
        return;
    }
    let format = args
        .windows(2)
        .find(|w| w[0] == "-f")
        .map(|w| w[1].as_str())
        .unwrap_or("");
    let ogg = match format {
        "ogg" => true,
        "s16le" => false,
        other => {
            eprintln!("stand-in ffmpeg: unsupported output format {other:?}");
            std::process::exit(1);
        }
    };

    let mut input = std::io::stdin().lock();
    let mut out = std::io::stdout().lock();
    // The WAV header up to and including the data chunk's size.
    let mut header = [0u8; 44];
    if read_frame(&mut input, &mut header) < header.len() || &header[..4] != b"RIFF" {
        eprintln!(
            "[in#0 @ stand-in] Error opening input: Invalid data found when processing input"
        );
        eprintln!("Error opening input file pipe:0.");
        std::process::exit(1);
    }

    let mut encoder = ogg.then(|| {
        let mut e = opus2::Encoder::new(48_000, opus2::Channels::Stereo, opus2::Application::Audio)
            .expect("opus encoder");
        e.set_bitrate(opus2::Bitrate::Bits(128_000))
            .expect("bitrate");
        e
    });
    let serial = 0x4843_4154;
    let mut sequence = 0u32;
    if ogg {
        let _ = out.write_all(&page(0x02, 0, serial, 0, &opus_head()));
        let _ = out.write_all(&page(0, 0, serial, 1, &opus_tags()));
        sequence = 2;
    }

    let started = Instant::now();
    let mut frames = 0u32;
    let mut buf = [0u8; FRAME_BYTES];
    loop {
        let n = read_frame(&mut input, &mut buf);
        if n == 0 {
            break;
        }
        buf[n..].fill(0);
        // -re: frame k leaves k * 20 ms after the first.
        let due = FRAME * frames;
        if let Some(wait) = due.checked_sub(started.elapsed()) {
            std::thread::sleep(wait);
        }
        frames += 1;
        let written = match encoder.as_mut() {
            None => out.write_all(&buf),
            Some(e) => {
                let pcm: Vec<i16> = buf
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|b| i16::from_le_bytes(*b))
                    .collect();
                let packet = e.encode_vec(&pcm, 4000).expect("opus encode");
                let granule = u64::from(frames) * 960;
                let p = page(0, granule, serial, sequence, &packet);
                sequence += 1;
                out.write_all(&p)
            }
        };
        if written.and_then(|()| out.flush()).is_err() {
            std::process::exit(1);
        }
        if n < FRAME_BYTES {
            break;
        }
    }
}
