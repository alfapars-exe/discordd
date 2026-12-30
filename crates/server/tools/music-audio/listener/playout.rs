//! Decoded audio in 100 ms windows. Packets are decoded one after another
//! in sequence order and never stretched; the wall clock only decides when
//! the sender has stopped: from then on the windows are silent ones, one
//! every 100 ms, until a packet comes.

use crate::signal::{RATE, SLOT};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

const WINDOW: Duration = Duration::from_millis(100);
/// A packet this late means that the sender paused or stopped. (The worst
/// gap measured inside a track is in parity-notes/music.md.)
const STOPPED: Duration = Duration::from_millis(250);
/// Packets kept back while one before them is missing.
const REORDER: usize = 4;
/// Frames concealed for one gap at most, 100 ms: a longer one is a gap.
const CONCEAL: i64 = 5;
const CHANNELS: usize = 2;

/// What a packet holds for the ear.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Frame {
    Opus(Vec<u8>),
    /// It could not be decrypted: concealed like a lost one.
    Unreadable,
    /// A frame the server put in: takes its number and makes no sound.
    Injected,
}

pub struct Playout {
    decoder: opus2::Decoder,
    /// The next sequence number (extended), once a packet has come.
    next: Option<i64>,
    /// Waiting for the packets before them.
    held: BTreeMap<i64, Frame>,
    pcm: Vec<i16>,
    last_arrival: Option<Instant>,
    /// When the next silent window is due; None while audio arrives.
    silence_due: Option<Instant>,
    /// Samples the decoder made up, per channel.
    pub concealed: u64,
}

impl Playout {
    /// From the subscription on there is silence.
    pub fn new(now: Instant) -> Playout {
        Playout {
            decoder: opus2::Decoder::new(RATE, opus2::Channels::Stereo).expect("opus decoder"),
            next: None,
            held: BTreeMap::new(),
            pcm: Vec::with_capacity(SLOT * CHANNELS * 2),
            last_arrival: None,
            silence_due: Some(now + WINDOW),
            concealed: 0,
        }
    }

    /// One packet; the windows it completes.
    pub fn packet(&mut self, now: Instant, seq: u16, frame: Frame) -> Vec<Vec<i16>> {
        let extended = match self.next {
            None => i64::from(seq),
            Some(next) => next + i64::from(seq.wrapping_sub(next as u16) as i16),
        };
        let next = *self.next.get_or_insert(extended);
        let mut out = Vec::new();
        if extended < next {
            return out;
        }
        if frame != Frame::Injected {
            self.last_arrival = Some(now);
            self.silence_due = None;
        }
        self.held.insert(extended, frame);
        self.decode(false, &mut out);
        out
    }

    fn decode(&mut self, all: bool, out: &mut Vec<Vec<i16>>) {
        while let Some((&first, _)) = self.held.iter().next() {
            let next = self.next.unwrap_or(first);
            if first > next {
                if !all && self.held.len() < REORDER {
                    return;
                }
                for _ in 0..(first - next).min(CONCEAL) {
                    self.conceal();
                }
            }
            self.next = Some(first + 1);
            match self.held.remove(&first) {
                Some(Frame::Opus(opus)) => self.samples(&opus),
                Some(Frame::Unreadable) => self.conceal(),
                Some(Frame::Injected) | None => {}
            }
            self.windows(out);
        }
    }

    fn conceal(&mut self) {
        let before = self.pcm.len();
        self.samples(&[]);
        self.concealed += ((self.pcm.len() - before) / CHANNELS) as u64;
    }

    fn samples(&mut self, opus: &[u8]) {
        // The bot's packets are 20 ms, and so is a concealed one.
        let room = if opus.is_empty() { 960 } else { 5760 };
        let mut frame = vec![0i16; room * CHANNELS];
        match self.decoder.decode(opus, &mut frame, false) {
            Ok(n) => self.pcm.extend_from_slice(&frame[..n * CHANNELS]),
            Err(e) => eprintln!("listener: opus: {e}"),
        }
    }

    fn windows(&mut self, out: &mut Vec<Vec<i16>>) {
        while self.pcm.len() >= SLOT * CHANNELS {
            out.push(self.pcm.drain(..SLOT * CHANNELS).collect());
        }
    }

    /// The windows due by the clock: the rest of what was sent, filled up
    /// with silence, then silence.
    pub fn tick(&mut self, now: Instant) -> Vec<Vec<i16>> {
        let mut out = Vec::new();
        if self.silence_due.is_none() {
            let Some(last) = self.last_arrival else {
                return out;
            };
            if now < last + STOPPED {
                return out;
            }
            self.decode(true, &mut out);
            if !self.pcm.is_empty() {
                self.pcm.resize(SLOT * CHANNELS, 0);
                out.push(std::mem::take(&mut self.pcm));
            }
            self.silence_due = Some(last + STOPPED);
        }
        while let Some(due) = self.silence_due.filter(|d| *d <= now) {
            out.push(vec![0; SLOT * CHANNELS]);
            self.silence_due = Some(due + WINDOW);
        }
        out
    }
}
