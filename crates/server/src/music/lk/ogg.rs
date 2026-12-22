//! A port of pion's Ogg reader (github.com/pion/webrtc/v4 v4.2.26,
//! `pkg/media/oggreader/oggreader.go`) as the music bot uses it:
//! `NewWith` (the OpusHead page, checksums on) and `ParseNextPage`.
//!
//! What it keeps from pion, all of which a listener or app_logs can see:
//! - every read is `io.ReadFull`: a read that gets no byte before the end is
//!   `EOF`, a read that gets some but not all is `unexpected EOF`, an empty
//!   read reads nothing (so a page whose header ends the stream, or whose
//!   segment table ends it with a payload still due, is a clean `EOF`);
//! - the CRC (polynomial 0x04c11db7, MSB first, init 0, no final xor, the
//!   checksum field counted as zero) is checked on every page;
//! - the capture pattern `OggS` and the header type are checked on the
//!   first page only, the version byte never;
//! - the lacing table is only summed: one page is one payload, whatever
//!   packets it holds;
//! - pion's error texts, in pion's order.

use std::io::{ErrorKind, Read};

/// pageHeaderLen.
const PAGE_HEADER_LEN: usize = 27;
/// idPageBasePayloadLength.
const ID_PAGE_BASE_PAYLOAD_LEN: usize = 19;
/// pageHeaderTypeBeginningOfStream.
const BEGINNING_OF_STREAM: u8 = 0x02;

/// The errors of `oggreader` and `io.ReadFull`, with their texts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OggError {
    /// io.EOF: no byte before the end of the stream.
    Eof,
    /// io.ErrUnexpectedEOF: the stream ended inside a read.
    UnexpectedEof,
    /// Any other read error, by its text.
    Read(String),
    /// errChecksumMismatch.
    Checksum,
    /// errBadIDPageSignature.
    BadHeaderSignature,
    /// errBadIDPageType.
    BadIdPageType,
    /// errBadIDPageLength.
    BadIdPageLength,
    /// errBadIDPagePayloadSignature wrapped with what was found: "OpusTags"
    /// or "" (pion's headerUnknown).
    BadPayloadSignature(&'static str),
    /// errUnsupportedChannelMappingFamily.
    UnsupportedFamily,
    /// errUnsupportedChannelMappingFamily wrapped for family 3.
    Ambisonics,
}

impl OggError {
    /// `errors.Is(err, io.EOF)`.
    pub fn is_eof(&self) -> bool {
        *self == OggError::Eof
    }
}

impl std::fmt::Display for OggError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OggError::Eof => f.write_str("EOF"),
            OggError::UnexpectedEof => f.write_str("unexpected EOF"),
            OggError::Read(text) => f.write_str(text),
            OggError::Checksum => f.write_str("expected and actual checksum do not match"),
            OggError::BadHeaderSignature => f.write_str("bad header signature"),
            OggError::BadIdPageType => f.write_str("wrong header, expected beginning of stream"),
            OggError::BadIdPageLength => f.write_str("payload for id page must be 19 bytes"),
            OggError::BadPayloadSignature(got) => {
                write!(f, "bad payload signature: expected OpusHead, got {got}")
            }
            OggError::UnsupportedFamily => f.write_str("unsupported channel mapping family"),
            OggError::Ambisonics => f.write_str(
                "unsupported channel mapping family: ambisonics family type 3 is not supported",
            ),
        }
    }
}

impl std::error::Error for OggError {}

/// OggPageHeader.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageHeader {
    pub granule_position: u64,
    pub sig: [u8; 4],
    pub version: u8,
    pub header_type: u8,
    pub serial: u32,
    pub index: u32,
    pub segments_count: u8,
}

/// OggHeader: the OpusHead fields.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OpusHeader {
    pub channel_map: u8,
    pub channels: u8,
    pub output_gain: u16,
    pub pre_skip: u16,
    pub sample_rate: u32,
    pub version: u8,
    pub stream_count: u8,
    pub coupled_count: u8,
    pub channel_mapping: Vec<u8>,
}

/// generateChecksumTable.
const CHECKSUM_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut r = (i as u32) << 24;
        let mut bit = 0;
        while bit < 8 {
            r = if r & 0x8000_0000 != 0 {
                (r << 1) ^ 0x04c1_1db7
            } else {
                r << 1
            };
            bit += 1;
        }
        table[i] = r;
        i += 1;
    }
    table
};

/// io.ReadFull.
fn read_full(r: &mut impl Read, buf: &mut [u8]) -> Result<(), OggError> {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..]) {
            Ok(0) if n == 0 => return Err(OggError::Eof),
            Ok(0) => return Err(OggError::UnexpectedEof),
            Ok(k) => n += k,
            // Go's os.File retries EINTR itself.
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(OggError::Read(e.to_string())),
        }
    }
    Ok(())
}

/// OggReader.
pub struct OggReader<R> {
    stream: R,
    bytes_read_successfully: u64,
}

impl<R: Read> OggReader<R> {
    /// NewWith: reads and validates the OpusHead page.
    pub fn new_with(stream: R) -> Result<(OggReader<R>, OpusHeader), OggError> {
        let mut reader = OggReader {
            stream,
            bytes_read_successfully: 0,
        };
        let header = reader.read_opus_header()?;
        Ok((reader, header))
    }

    /// readOpusHeader.
    fn read_opus_header(&mut self) -> Result<OpusHeader, OggError> {
        let (payload, page) = self.parse_next_page()?;
        validate_opus_page_header(&page, &payload)?;
        let mut header = parse_basic_header_fields(&payload);
        parse_channel_mapping(&mut header, &payload)?;
        Ok(header)
    }

    /// ParseNextPage: one page's payload and header.
    pub fn parse_next_page(&mut self) -> Result<(Vec<u8>, PageHeader), OggError> {
        let mut header = [0u8; PAGE_HEADER_LEN];
        read_full(&mut self.stream, &mut header)?;
        let le32 = |at: usize| {
            u32::from_le_bytes([header[at], header[at + 1], header[at + 2], header[at + 3]])
        };
        let page = PageHeader {
            granule_position: u64::from_le_bytes(header[6..14].try_into().expect("8 bytes")),
            sig: [header[0], header[1], header[2], header[3]],
            version: header[4],
            header_type: header[5],
            serial: le32(14),
            index: le32(18),
            segments_count: header[26],
        };

        let mut sizes = vec![0u8; usize::from(page.segments_count)];
        read_full(&mut self.stream, &mut sizes)?;
        let payload_size: usize = sizes.iter().map(|&s| usize::from(s)).sum();
        let mut payload = vec![0u8; payload_size];
        read_full(&mut self.stream, &mut payload)?;

        let mut checksum: u32 = 0;
        let mut update = |v: u8| {
            checksum = (checksum << 8) ^ CHECKSUM_TABLE[usize::from((checksum >> 24) as u8 ^ v)];
        };
        for (index, &b) in header.iter().enumerate() {
            // The expected checksum counts as zero.
            update(if (22..26).contains(&index) { 0 } else { b });
        }
        sizes.iter().chain(payload.iter()).for_each(|&b| update(b));
        if le32(22) != checksum {
            return Err(OggError::Checksum);
        }

        self.bytes_read_successfully += (PAGE_HEADER_LEN + sizes.len() + payload.len()) as u64;
        Ok((payload, page))
    }

    /// bytesReadSuccesfully.
    #[allow(dead_code)] // not wired yet (plan-v2 steps 7-8)
    pub fn bytes_read(&self) -> u64 {
        self.bytes_read_successfully
    }
}

/// opusPayloadSignature: "OpusHead", "OpusTags" or "" (headerUnknown).
fn opus_payload_signature(payload: &[u8]) -> &'static str {
    match payload.get(..8) {
        Some(b"OpusHead") => "OpusHead",
        Some(b"OpusTags") => "OpusTags",
        _ => "",
    }
}

/// validateOpusPageHeader.
fn validate_opus_page_header(page: &PageHeader, payload: &[u8]) -> Result<(), OggError> {
    if &page.sig != b"OggS" {
        return Err(OggError::BadHeaderSignature);
    }
    if page.header_type != BEGINNING_OF_STREAM {
        return Err(OggError::BadIdPageType);
    }
    if payload.len() < ID_PAGE_BASE_PAYLOAD_LEN {
        return Err(OggError::BadIdPageLength);
    }
    match opus_payload_signature(payload) {
        "OpusHead" => Ok(()),
        got => Err(OggError::BadPayloadSignature(got)),
    }
}

/// parseBasicHeaderFields (the payload is at least 19 bytes).
fn parse_basic_header_fields(payload: &[u8]) -> OpusHeader {
    OpusHeader {
        version: payload[8],
        channels: payload[9],
        pre_skip: u16::from_le_bytes([payload[10], payload[11]]),
        sample_rate: u32::from_le_bytes([payload[12], payload[13], payload[14], payload[15]]),
        output_gain: u16::from_le_bytes([payload[16], payload[17]]),
        channel_map: payload[18],
        ..OpusHeader::default()
    }
}

/// parseChannelMapping.
fn parse_channel_mapping(header: &mut OpusHeader, payload: &[u8]) -> Result<(), OggError> {
    match header.channel_map {
        0 => validate_payload_length(payload, ID_PAGE_BASE_PAYLOAD_LEN),
        1 | 2 | 255 => {
            // parseExtendedChannelMapping.
            let expected = 21 + usize::from(header.channels);
            validate_payload_length(payload, expected)?;
            header.stream_count = payload[19];
            header.coupled_count = payload[20];
            header.channel_mapping = payload[21..expected].to_vec();
            Ok(())
        }
        3 => Err(OggError::Ambisonics),
        _ => Err(OggError::UnsupportedFamily),
    }
}

/// validatePayloadLength.
fn validate_payload_length(payload: &[u8], expected: usize) -> Result<(), OggError> {
    if payload.len() != expected {
        return Err(OggError::BadIdPageLength);
    }
    Ok(())
}

/// The cases of tests/lk_ogg_go_vectors.txt (tools/lk-ogg-vectors.go).
#[cfg(test)]
pub(super) mod vectors {
    pub const TEXT: &str = include_str!("../../../tests/lk_ogg_go_vectors.txt");
    pub const FFMPEG_SAMPLE: &[u8] = include_bytes!("../../../tests/lk_ogg_ffmpeg_sample.ogg");

    #[derive(Default, Debug)]
    pub struct Case {
        pub name: String,
        pub stream: Vec<u8>,
        /// Fail with this text once this many bytes were delivered.
        pub read_err: Option<(usize, String)>,
        /// The n-th sample write fails: "canceled", "deadline" or a text.
        pub sink: Option<(usize, String)>,
        /// The other lines, in order, minus the input description.
        pub lines: Vec<String>,
    }

    /// strconv.Quote's inverse for the printable ASCII these files hold.
    pub fn unquote(s: &str) -> String {
        let inner = s
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .unwrap_or_else(|| panic!("not quoted: {s}"));
        let mut out = String::new();
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next() {
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    other => panic!("escape {other:?} in {s}"),
                }
            } else {
                out.push(c);
            }
        }
        out
    }

    /// strconv.Quote for printable ASCII.
    pub fn quote(s: &str) -> String {
        assert!(s.bytes().all(|b| (0x20..0x7f).contains(&b)), "{s}");
        format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
    }

    pub fn cases() -> Vec<Case> {
        let mut out: Vec<Case> = Vec::new();
        for line in TEXT.lines() {
            let (tag, rest) = line.split_once(' ').unwrap_or((line, ""));
            match tag {
                "case" => out.push(Case {
                    name: rest.to_string(),
                    ..Case::default()
                }),
                "stream" => out.last_mut().unwrap().stream = hex::decode(rest).unwrap(),
                "source" => {
                    let f: Vec<&str> = rest.split(' ').collect();
                    assert_eq!(f[0], "ffmpeg");
                    let cut: i64 = f[1].parse().unwrap();
                    let flip: i64 = f[2].parse().unwrap();
                    let mut data = FFMPEG_SAMPLE.to_vec();
                    if cut >= 0 {
                        data.truncate(cut as usize);
                    }
                    if flip >= 0 {
                        data[flip as usize] ^= 0xff;
                    }
                    out.last_mut().unwrap().stream = data;
                }
                "readerr" => {
                    let (off, text) = rest.split_once(' ').unwrap();
                    out.last_mut().unwrap().read_err = Some((off.parse().unwrap(), unquote(text)));
                }
                "sink" => {
                    let (n, what) = rest.split_once(' ').unwrap();
                    let what = if what.starts_with('"') {
                        unquote(what)
                    } else {
                        what.to_string()
                    };
                    out.last_mut().unwrap().sink = Some((n.parse().unwrap(), what));
                }
                _ => out.last_mut().unwrap().lines.push(line.to_string()),
            }
        }
        assert!(out.len() > 80, "vector file holds {} cases", out.len());
        out
    }

    /// Delivers the bytes, then fails with the text (failReader).
    pub struct FailReader {
        pub data: std::io::Cursor<Vec<u8>>,
        pub err: Option<String>,
    }

    impl std::io::Read for FailReader {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = self.data.read(buf)?;
            match (&self.err, n) {
                (Some(text), 0) if !buf.is_empty() => Err(std::io::Error::other(text.clone())),
                _ => Ok(n),
            }
        }
    }

    impl Case {
        pub fn reader(&self) -> FailReader {
            match &self.read_err {
                Some((off, text)) => FailReader {
                    data: std::io::Cursor::new(self.stream[..*off].to_vec()),
                    err: Some(text.clone()),
                },
                None => FailReader {
                    data: std::io::Cursor::new(self.stream.clone()),
                    err: None,
                },
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::vectors::{self, quote, unquote};
    use super::*;
    use sha2::{Digest, Sha256};

    /// U2, the reader half: NewWith and the ParseNextPage loop over every
    /// stream of tools/lk-ogg-vectors.go give pion's pages and errors.
    #[test]
    fn pages_and_errors_match_pions_oggreader() {
        for case in vectors::cases() {
            let want: Vec<String> = case
                .lines
                .iter()
                .filter(|l| {
                    l.starts_with("init ") || l.starts_with("page ") || l.starts_with("end ")
                })
                .cloned()
                .collect();
            let mut got = Vec::new();
            // The text Go prints, and the variant that text stands for.
            let text = |tag: &str, e: OggError| {
                assert_eq!(text_to_error(&e.to_string()), e, "case {}", case.name);
                format!("{tag} {}", quote(&e.to_string()))
            };
            match OggReader::new_with(case.reader()) {
                Err(e) => got.push(text("init", e)),
                Ok((mut reader, _)) => {
                    got.push("init ok".to_string());
                    loop {
                        match reader.parse_next_page() {
                            Ok((payload, page)) => got.push(format!(
                                "page {} {} {}",
                                page.granule_position,
                                payload.len(),
                                hex::encode(Sha256::digest(&payload))
                            )),
                            Err(e) => {
                                got.push(text("end", e));
                                break;
                            }
                        }
                    }
                }
            }
            assert_eq!(got, want, "case {}", case.name);
        }
    }

    /// The error whose Display is `text`, so a wrong variant with the
    /// right text still fails the comparison above.
    fn text_to_error(text: &str) -> OggError {
        let all = [
            OggError::Eof,
            OggError::UnexpectedEof,
            OggError::Checksum,
            OggError::BadHeaderSignature,
            OggError::BadIdPageType,
            OggError::BadIdPageLength,
            OggError::BadPayloadSignature("OpusTags"),
            OggError::BadPayloadSignature(""),
            OggError::UnsupportedFamily,
            OggError::Ambisonics,
        ];
        all.into_iter()
            .find(|e| e.to_string() == text)
            .unwrap_or_else(|| OggError::Read(text.to_string()))
    }

    /// The texts themselves, as pion and Go's io package spell them.
    #[test]
    fn error_texts() {
        let texts: Vec<String> = vectors::TEXT
            .lines()
            .filter_map(|l| l.strip_prefix("init ").or_else(|| l.strip_prefix("end ")))
            .filter(|r| *r != "ok")
            .map(unquote)
            .collect();
        for e in [
            OggError::Eof,
            OggError::UnexpectedEof,
            OggError::Checksum,
            OggError::BadHeaderSignature,
            OggError::BadIdPageType,
            OggError::BadIdPageLength,
            OggError::BadPayloadSignature("OpusTags"),
            OggError::BadPayloadSignature(""),
            OggError::UnsupportedFamily,
            OggError::Ambisonics,
        ] {
            assert!(texts.contains(&e.to_string()), "Go never printed {e}");
        }
        assert_eq!(
            OggError::BadPayloadSignature("").to_string(),
            "bad payload signature: expected OpusHead, got "
        );
    }

    /// The OpusHead fields of the real ffmpeg stream and of a family 1 head.
    #[test]
    fn opus_head_fields() {
        let (reader, head) = OggReader::new_with(vectors::FFMPEG_SAMPLE).unwrap();
        assert_eq!(head.channels, 2);
        assert_eq!(head.channel_map, 0);
        assert_eq!(head.sample_rate, 48_000);
        assert_eq!(head.version, 1);
        assert_eq!(reader.bytes_read(), 47);
        let case = vectors::cases()
            .into_iter()
            .find(|c| c.name == "page0-family2-ok")
            .unwrap();
        let (_, head) = OggReader::new_with(case.reader()).unwrap();
        assert_eq!(
            (head.channels, head.stream_count, head.coupled_count),
            (4, 2, 2)
        );
        assert_eq!(head.channel_mapping, vec![0, 1, 2, 3]);
    }

    /// A reader that delivers one byte at a time reads the same pages, and
    /// an interrupted read is retried.
    #[test]
    fn short_reads_and_interrupts() {
        struct Trickle<'a>(&'a [u8], bool);
        impl Read for Trickle<'_> {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                self.1 = !self.1;
                if self.1 {
                    return Err(std::io::Error::from(ErrorKind::Interrupted));
                }
                if self.0.is_empty() || buf.is_empty() {
                    return Ok(0);
                }
                buf[0] = self.0[0];
                self.0 = &self.0[1..];
                Ok(1)
            }
        }
        let (mut a, _) = OggReader::new_with(vectors::FFMPEG_SAMPLE).unwrap();
        let (mut b, _) = OggReader::new_with(Trickle(vectors::FFMPEG_SAMPLE, false)).unwrap();
        loop {
            let (x, y) = (a.parse_next_page(), b.parse_next_page());
            assert_eq!(x, y);
            if let Err(e) = x {
                assert_eq!(e, OggError::Eof);
                break;
            }
        }
    }
}
