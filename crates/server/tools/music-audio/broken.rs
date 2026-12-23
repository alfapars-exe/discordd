//! Tracks that break (contract/parity/music-failures.mjs). The video id
//! says how, so that every track of a run can break in its own way:
//! `x<who><what><SS><N><------>`, 11 characters.
//!
//! - who `y`: the stand-in yt-dlp breaks, after SS seconds of audio
//!   (written at once, played at its pace);
//! - who `f`: the stand-in ffmpeg breaks, SS seconds into the track. It
//!   learns that from the WAV header's RIFF size, which is otherwise the
//!   u32::MAX of a streamed WAV;
//! - N picks the exit code or the text.

use std::io::Write;

/// The audio of a track that breaks.
pub const TONE: &str = "t40L044R088";

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Broken {
    pub who: u8,
    pub what: u8,
    pub seconds: u8,
    pub n: u8,
}

impl Broken {
    pub fn parse(id: &str) -> Option<Broken> {
        let b = id.as_bytes();
        if b.len() != 11 || b[0] != b'x' || !matches!(b[1], b'y' | b'f') {
            return None;
        }
        Some(Broken {
            who: b[1],
            what: b[2],
            seconds: id.get(3..5)?.parse().ok()?,
            n: b[5].checked_sub(b'0').filter(|n| *n < 10)?,
        })
    }

    /// The RIFF size that tells ffmpeg.
    pub fn riff_size(self) -> [u8; 4] {
        [self.who, self.what, self.seconds, self.n]
    }

    pub fn from_riff_size(b: [u8; 4]) -> Option<Broken> {
        (b[0] == b'f').then_some(Broken {
            who: b[0],
            what: b[1],
            seconds: b[2],
            n: b[3],
        })
    }
}

/// Ends this process: a plain code, a Windows crash code, or on Linux a
/// signal.
pub fn end(n: u8) -> ! {
    #[cfg(unix)]
    if n >= 5 {
        unsafe extern "C" {
            fn signal(signal: i32, handler: usize) -> usize;
            fn raise(signal: i32) -> i32;
        }
        // KILL leaves a child behind that holds stderr: the server waits 5 s
        // for the end of the pipe (exec.Cmd's WaitDelay).
        if n == 5 {
            let _ = std::process::Command::new("sleep")
                .arg("20")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .spawn();
        }
        // SIGKILL, SIGSEGV, SIGABRT, SIGTERM, SIGPIPE. Rust's runtime handles
        // the second and ignores the last: back to SIG_DFL.
        let s = [9, 11, 6, 15, 13][usize::from(n - 5)];
        // SAFETY: two libc calls; the process ends in the second.
        unsafe {
            signal(s, 0);
            raise(s);
        }
    }
    std::process::exit(match n {
        0..=4 => [0, 1, 2, 187, 255][usize::from(n)],
        5 => 0xC000_0005_u32 as i32, // access violation
        6 => 0xC000_0409_u32 as i32, // abort
        7 => 0xC000_013A_u32 as i32, // console closed
        8 => 0x4001_0004,
        _ => -1,
    })
}

/// More than either tail keeps (8 KiB of yt-dlp's, 2 KiB of ffmpeg's),
/// with bytes that are no UTF-8, quotes, and an ERROR line that is longer
/// than what is shown of it.
pub fn flood() {
    let mut e = std::io::stderr().lock();
    for i in 0..400 {
        let _ = writeln!(e, "line {i:03} of a long story \"quoted\" \\ and a tab\t.");
    }
    let _ = e.write_all(b"not utf-8: \xff\xfe \xe2\x82 end\n");
    let _ = e.write_all(b"ERROR: \xff\xe2\x82 ");
    let _ = e.write_all("ığüşöç".repeat(80).as_bytes());
    let _ = e.write_all(b"\nafter the error\n");
}
