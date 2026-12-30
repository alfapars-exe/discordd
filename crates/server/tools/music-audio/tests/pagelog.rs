//! The page log's tee: what passes through is unchanged, and every page is
//! reported, whatever the stream does at its end.

#![allow(dead_code)]

#[path = "../pagelog.rs"]
mod pagelog;

use std::io::{Read, Write};

/// A page without a valid checksum: the tee does not look at it.
fn page(granule: u64, payload: &[u8]) -> Vec<u8> {
    let mut p = b"OggS\0\0".to_vec();
    p.extend(granule.to_le_bytes());
    p.extend([0; 12]);
    let mut lacing = vec![255u8; payload.len() / 255];
    lacing.push((payload.len() % 255) as u8);
    p.push(lacing.len() as u8);
    p.extend(lacing);
    p.extend(payload);
    p
}

/// Gives a few bytes a read, as a pipe may.
struct Dribble<'a>(&'a [u8]);
impl Read for Dribble<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = buf.len().min(7);
        self.0.read(&mut buf[..n])
    }
}

type Seen = Vec<(u64, Vec<u8>)>;

fn through(stream: &[u8]) -> (Vec<u8>, Seen, bool) {
    let (mut out, mut seen) = (Vec::new(), Vec::new());
    let ok = pagelog::tee(&mut Dribble(stream), &mut out, |g, p| {
        seen.push((g, p.to_vec()));
    });
    (out, seen, ok)
}

#[test]
fn whole_pages_are_seen_and_passed_on() {
    let pages: Seen = vec![
        (0, b"OpusHead".to_vec()),
        (960, vec![7; 255]),
        (1920, vec![8; 600]),
        (1920, vec![]),
    ];
    let stream: Vec<u8> = pages.iter().flat_map(|(g, p)| page(*g, p)).collect();
    assert_eq!(through(&stream), (stream.clone(), pages, true));
}

#[test]
fn a_cut_stream_passes_unseen() {
    let mut stream = page(960, &[1; 40]);
    let whole = stream.len();
    stream.extend(page(1920, &[2; 40]));
    for end in [whole + 3, whole + 27, stream.len() - 1] {
        let (out, seen, ok) = through(&stream[..end]);
        assert_eq!(out, stream[..end]);
        assert_eq!((seen.len(), ok), (1, true));
    }
    let (out, seen, _) = through(b"not Ogg at all, and longer than a page header");
    assert_eq!(out, b"not Ogg at all, and longer than a page header");
    assert!(seen.is_empty());
}

#[test]
fn a_closed_output_ends_it() {
    struct Closed;
    impl Write for Closed {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::ErrorKind::BrokenPipe.into())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let stream = [page(960, &[1; 40]), page(1920, &[1; 40])].concat();
    let mut seen = 0;
    assert!(!pagelog::tee(
        &mut stream.as_slice(),
        &mut Closed,
        |_, _| seen += 1
    ));
    assert_eq!(seen, 1);
}
