//! One record for every RTP packet of a subscribed track: what it says on
//! the wire, when it came, and the hash of what it holds once decrypted.

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashSet;

/// What encryption adds to an Opus packet: tag 16, IV 12, the IV's length
/// and the key id.
pub const OVERHEAD: usize = 30;

/// The unencrypted end of a frame, `iv | 12 | kid`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Trailer {
    pub kid: u8,
    pub iv_length: u8,
    pub iv: [u8; 12],
}

/// None when the frame cannot hold a TOC byte, a tag and a 12-byte IV.
pub fn trailer(frame: &[u8]) -> Option<Trailer> {
    if frame.len() < OVERHEAD + 1 {
        return None;
    }
    let end = frame.len() - 2;
    Some(Trailer {
        kid: frame[end + 1],
        iv_length: frame[end],
        iv: frame[end - 12..end].try_into().ok()?,
    })
}

pub fn sha256(b: &[u8]) -> String {
    Sha256::digest(b)
        .iter()
        .map(|x| format!("{x:02x}"))
        .collect()
}

/// The RTP header fields of a packet.
#[derive(Debug, Clone, Default)]
pub struct Header {
    pub ssrc: u32,
    pub sequence: u16,
    pub timestamp: u32,
    pub marker: bool,
    pub payload_type: u8,
    pub extension: bool,
    pub extension_ids: Vec<u8>,
}

/// The records of one track.
#[derive(Default)]
pub struct Recorder {
    n: u64,
    last: Option<(u16, u32)>,
    ivs: HashSet<[u8; 12]>,
}

impl Recorder {
    /// A packet as it arrived: everything but what decryption tells.
    /// Server-injected frames (`sif`) are not numbered.
    pub fn packet(&mut self, h: &Header, frame: &[u8], arrival_us: u64, sif: bool) -> Value {
        let mut v = json!({
            "ev": "packet", "ssrc": h.ssrc, "seq": h.sequence, "ts": h.timestamp,
            "marker": h.marker, "pt": h.payload_type, "x": h.extension, "ext": h.extension_ids,
            "at_us": arrival_us, "len": frame.len(), "sif": sif,
        });
        if sif {
            return v;
        }
        v["n"] = json!(self.n);
        self.n += 1;
        if let Some((seq, ts)) = self.last.replace((h.sequence, h.timestamp)) {
            v["dseq"] = json!(h.sequence.wrapping_sub(seq) as i16);
            v["dts"] = json!(h.timestamp.wrapping_sub(ts) as i32);
        }
        if let Some(&toc) = frame.first() {
            v["toc"] = json!(toc);
        }
        if let Some(t) = trailer(frame) {
            v["kid"] = json!(t.kid);
            v["iv_len"] = json!(t.iv_length);
            v["iv_new"] = json!(self.ivs.insert(t.iv));
        }
        v
    }
}

/// Adds the decrypted Opus packet; None is a frame no key ever opened.
pub fn opened(mut v: Value, plain: Option<&[u8]>) -> Value {
    match plain {
        Some(p) => {
            v["plain_len"] = json!(p.len());
            v["plain_toc"] = json!(p.first());
            v["sha"] = json!(sha256(p));
        }
        None => v["sha"] = Value::Null,
    }
    v
}
