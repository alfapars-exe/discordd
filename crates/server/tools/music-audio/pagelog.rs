//! The page log of the stand-in ffmpeg: what an ffmpeg wrote to a server,
//! page by page, so that the packets a listener receives can be compared
//! with it (contract/parity/music-packets.mjs, plan check P1).
//!
//! `MUSIC_AUDIO_PAGE_LOG` names a directory. Every ffmpeg run writes a file
//! there, named by its start time, with one JSON object per page:
//! `kind` ("head", "tags", "empty" or "audio", as the pump tells them
//! apart, music/lk/pump.rs), `len` and `sha` (SHA-256) of the page's payload,
//! `granule`, and `at_us` (Unix microseconds, before the page is passed
//! on). A page is logged before the server can read it.

use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::time::{SystemTime, UNIX_EPOCH};

fn unix_us() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_micros())
}

pub struct PageLog(Option<std::fs::File>);

impl PageLog {
    /// Without `MUSIC_AUDIO_PAGE_LOG` nothing is written.
    pub fn open() -> PageLog {
        PageLog(std::env::var_os("MUSIC_AUDIO_PAGE_LOG").map(|dir| {
            let name = format!("{:017}-{}.pages", unix_us(), std::process::id());
            std::fs::File::create(std::path::Path::new(&dir).join(name)).expect("the page log")
        }))
    }

    pub fn page(&mut self, granule: u64, payload: &[u8]) {
        let Some(f) = self.0.as_mut() else { return };
        let kind = match payload {
            [] => "empty",
            p if p.starts_with(b"OpusHead") => "head",
            p if p.starts_with(b"OpusTags") => "tags",
            _ => "audio",
        };
        let sha: String = Sha256::digest(payload)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        // One write call: a killed ffmpeg leaves whole lines.
        let line = format!(
            "{{\"kind\":\"{kind}\",\"len\":{},\"sha\":\"{sha}\",\"granule\":{granule},\"at_us\":{}}}\n",
            payload.len(),
            unix_us()
        );
        f.write_all(line.as_bytes()).expect("the page log");
    }
}

/// Fills `buf`; the count is short only at the end of input.
pub fn fill(input: &mut impl Read, buf: &mut [u8]) -> usize {
    let mut filled = 0;
    while filled < buf.len() {
        match input.read(&mut buf[filled..]) {
            Ok(0) | Err(_) => break,
            Ok(n) => filled += n,
        }
    }
    filled
}

/// Passes an Ogg stream on, page by page and byte for byte, and reports
/// each page's granule position and payload before it is written. Bytes
/// that are no whole page (a cut stream, or not Ogg at all) are passed on
/// too, unreported. False when the output is closed.
pub fn tee(input: &mut impl Read, out: &mut impl Write, mut seen: impl FnMut(u64, &[u8])) -> bool {
    loop {
        let mut page = vec![0u8; 27];
        let n = fill(input, &mut page);
        page.truncate(n);
        let whole = n == 27 && page.starts_with(b"OggS") && {
            let segments = usize::from(page[26]);
            page.resize(27 + segments, 0);
            let got = 27 + fill(input, &mut page[27..]);
            page.truncate(got);
            got == 27 + segments && {
                let payload: usize = page[27..].iter().map(|&l| usize::from(l)).sum();
                page.resize(got + payload, 0);
                let end = got + fill(input, &mut page[got..]);
                page.truncate(end);
                if end == got + payload {
                    let granule = u64::from_le_bytes(page[6..14].try_into().expect("8 bytes"));
                    seen(granule, &page[got..]);
                    true
                } else {
                    false
                }
            }
        };
        if out.write_all(&page).and_then(|()| out.flush()).is_err() {
            return false;
        }
        if !whole {
            return std::io::copy(input, out).is_ok() && out.flush().is_ok();
        }
    }
}
