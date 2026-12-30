//! services/entrance_wav.go: the entrance clip's own PCM WAV parser and the
//! canonical 44-byte header it is re-encoded with. No external tool.

/// Why a clip was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WavError {
    /// ErrEntranceInvalidAudio.
    Invalid,
    /// ErrEntranceDurationInvalid.
    Duration,
}

pub struct Pcm<'a> {
    pub data: &'a [u8],
    pub channels: u16,
    pub sample_rate: u32,
    pub duration_ms: i64,
}

fn u16_at(b: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([b[i], b[i + 1]])
}

fn u32_at(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]])
}

/// ParsePCMWav.
pub fn parse_pcm_wav(b: &[u8]) -> Result<Pcm<'_>, WavError> {
    let total = b.len() as i64;
    if total < 12 || &b[0..4] != b"RIFF" || &b[8..12] != b"WAVE" {
        return Err(WavError::Invalid);
    }
    let (mut have_fmt, mut have_data) = (false, false);
    let (mut channels, mut rate, mut align) = (0u16, 0u32, 0i64);
    let (mut data_start, mut data_len) = (0i64, 0i64);
    let mut off: i64 = 12;
    let mut chunks = 0;
    while !have_fmt || !have_data {
        if chunks >= 16 || off + 8 > total {
            return Err(WavError::Invalid);
        }
        chunks += 1;
        let o = off as usize;
        let id = &b[o..o + 4];
        let size = i64::from(u32_at(b, o + 4));
        let body = off + 8;
        let end = body + size;
        if end > total {
            return Err(WavError::Invalid);
        }
        match id {
            b"fmt " => {
                if have_fmt || size < 16 {
                    return Err(WavError::Invalid);
                }
                let f = &b[body as usize..end as usize];
                let format = u16_at(f, 0);
                let ch = u16_at(f, 2);
                let r = u32_at(f, 4);
                let byte_rate = i64::from(u32_at(f, 8));
                let al = u16_at(f, 12);
                let bits = u16_at(f, 14);
                if format != 1
                    || !(1..=2).contains(&ch)
                    || !(8000..=48000).contains(&r)
                    || bits != 16
                    || al != ch * 2
                    || byte_rate != i64::from(r) * i64::from(al)
                {
                    return Err(WavError::Invalid);
                }
                have_fmt = true;
                (channels, rate, align) = (ch, r, i64::from(al));
            }
            b"data" => {
                if have_data {
                    return Err(WavError::Invalid);
                }
                have_data = true;
                (data_start, data_len) = (body, size);
            }
            _ => {}
        }
        off = end + size % 2;
    }
    if data_len == 0 || data_len % align != 0 {
        return Err(WavError::Invalid);
    }
    let frames = data_len / align;
    let ms = frames * 1000 / i64::from(rate);
    if !(100..=5000).contains(&ms) {
        return Err(WavError::Duration);
    }
    Ok(Pcm {
        data: &b[data_start as usize..(data_start + data_len) as usize],
        channels,
        sample_rate: rate,
        duration_ms: ms,
    })
}

/// EncodeCanonicalWav.
pub fn encode_canonical_wav(pcm: &[u8], channels: u16, sample_rate: u32) -> Vec<u8> {
    let align = u32::from(channels) * 2;
    let mut out = Vec::with_capacity(44 + pcm.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + pcm.len() as u32).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&(sample_rate * align).to_le_bytes());
    out.extend_from_slice(&(align as u16).to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(pcm.len() as u32).to_le_bytes());
    out.extend_from_slice(pcm);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wav(rate: u32, ch: u16, frames: usize, extra: &[u8]) -> Vec<u8> {
        let pcm = vec![1u8; frames * usize::from(ch) * 2];
        let mut w = encode_canonical_wav(&pcm, ch, rate);
        w.extend_from_slice(extra);
        w
    }

    #[test]
    fn parses_and_bounds_duration() {
        let w = wav(8000, 1, 8000, b"");
        let p = parse_pcm_wav(&w).unwrap();
        assert_eq!((p.duration_ms, p.channels, p.sample_rate), (1000, 1, 8000));
        assert_eq!(encode_canonical_wav(p.data, 1, 8000), w);
        assert_eq!(
            parse_pcm_wav(&wav(8000, 2, 799, b"")).err(),
            Some(WavError::Duration)
        );
        assert_eq!(
            parse_pcm_wav(&wav(8000, 1, 40_008, b"")).err(),
            Some(WavError::Duration)
        );
        assert_eq!(
            parse_pcm_wav(&wav(7999, 1, 8000, b"")).err(),
            Some(WavError::Invalid)
        );
        assert_eq!(
            parse_pcm_wav(b"RIFF\0\0\0\0WAVE").err(),
            Some(WavError::Invalid)
        );
    }
}
