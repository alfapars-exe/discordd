//! The parts of the listener that could hide a defect of the bot: if one of
//! these is wrong, a parity run can pass on a broken bot.

use hichat_music_audio_tools::listener::keys::{FrameKey, GcmFrameDecryptor, KeyRing};
use hichat_music_audio_tools::listener::playout::{Frame, Playout};
use hichat_music_audio_tools::listener::probe::{audio_level, tone_frame};
use hichat_music_audio_tools::listener::record::{Header, OVERHEAD, Recorder, opened, trailer};
use hichat_music_audio_tools::listener::room::{camel, opus_of, repeated};
use hichat_music_audio_tools::listener::tone::analyse;
use hichat_music_audio_tools::signal;
use hichat_music_audio_tools::wire::{Field, Fields};
use rtc::shared::marshal::Marshal;
use serde_json::json;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Frames Go's EncryptGCMAudioSampleCustomCipher made: key, kid, packet,
/// frame (../music-e2ee-vectors_test.go).
const GO_VECTORS: &str = include_str!("../../../tests/music_e2ee_go_vectors.txt");

const OTHER: FrameKey = [0xEE; 16];

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

/// (key, kid, packet, frame) of every sealed frame.
fn go_frames() -> Vec<(FrameKey, u8, Vec<u8>, Vec<u8>)> {
    let frames: Vec<_> = GO_VECTORS
        .lines()
        .filter(|l| l.starts_with("seal\t"))
        .map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            (
                unhex(f[1]).try_into().unwrap(),
                f[2].parse::<u32>().unwrap() as u8,
                unhex(f[3]),
                unhex(f[4]),
            )
        })
        .filter(|f: &(FrameKey, u8, Vec<u8>, Vec<u8>)| !f.2.is_empty())
        .collect();
    assert!(frames.len() > 20 && frames.iter().any(|f| f.1 != 0));
    frames
}

fn decryptor(ring: KeyRing, sif: Option<&[u8]>) -> (Arc<KeyRing>, GcmFrameDecryptor) {
    let ring = Arc::new(ring);
    let d = GcmFrameDecryptor::new(ring.clone(), sif.map(<[u8]>::to_vec));
    (ring, d)
}

/// A frame opens with the key of the slot its last byte names, and with no
/// other slot's: the same key one slot further must not help the bot.
#[test]
fn the_kid_picks_the_slot() {
    for (key, kid, packet, frame) in go_frames() {
        let (ring, d) = decryptor(KeyRing::new(OTHER, key, u32::from(kid)), None);
        assert_eq!(d.decrypt_frame(&frame), Ok(Some(packet)));
        assert!(ring.holds(kid));

        let next = kid.wrapping_add(1);
        let (ring, d) = decryptor(KeyRing::new(OTHER, key, u32::from(next)), None);
        assert!(
            d.decrypt_frame(&frame).is_err(),
            "kid {kid} opened by {next}"
        );
        // Slot 0 always holds a key: a frame for it is "failed", for any
        // other slot "missing".
        assert_eq!(ring.holds(kid), kid == 0);
    }
}

/// An epoch above 255 uses the slot of its low byte, as the bot's kid does.
#[test]
fn a_slot_is_the_index_modulo_256() {
    let (key, kid, packet, frame) = go_frames().pop().unwrap();
    let (_, d) = decryptor(KeyRing::new(OTHER, key, 512 + u32::from(kid)), None);
    assert_eq!(d.decrypt_frame(&frame), Ok(Some(packet)));
}

/// After a rotation the cleared slot plays nothing any more; the record
/// still says what a frame that was on its way held.
#[test]
fn a_cleared_slot_plays_nothing() {
    let (key, kid, packet, frame) = go_frames().pop().unwrap();
    let (ring, d) = decryptor(KeyRing::new(OTHER, key, u32::from(kid)), None);
    ring.set([7; 16], u32::from(kid) + 1, &[u32::from(kid)], OTHER);
    assert!(d.decrypt_frame(&frame).is_err());
    assert!(ring.holds(kid));
    assert_eq!(ring.open_for_record(&frame), Some(packet));

    // The right key under another kid is not what the bot said.
    let mut mislabelled = frame.clone();
    *mislabelled.last_mut().unwrap() ^= 1;
    assert_eq!(ring.open_for_record(&mislabelled), None);

    // Without the room key there is nothing to record either.
    let ring = KeyRing::new(OTHER, [7; 16], u32::from(kid));
    assert_eq!(ring.open_for_record(&frame), None);
}

/// Server-injected frames end with the room's trailer: they are dropped,
/// not reported as undecryptable, not numbered and not heard.
#[test]
fn injected_frames_are_dropped() {
    let sif = b"room trailer";
    let (key, kid, packet, frame) = go_frames().pop().unwrap();
    let (_, d) = decryptor(KeyRing::new(OTHER, key, u32::from(kid)), Some(sif));
    let injected = [&[0xf8, 0xff, 0xfe][..], sif].concat();
    assert_eq!(d.decrypt_frame(&injected), Ok(None));
    assert_eq!(d.decrypt_frame(&frame), Ok(Some(packet)));

    let mut r = Recorder::default();
    let h = |sequence| Header {
        sequence,
        ..Header::default()
    };
    assert_eq!(r.packet(&h(1), &frame, 0, false)["n"], json!(0));
    let v = r.packet(&h(2), &injected, 0, true);
    assert_eq!((v.get("n"), &v["sif"]), (None, &json!(true)));
    assert_eq!(r.packet(&h(3), &frame, 0, false)["n"], json!(1));
}

#[test]
fn the_trailer_is_read_from_the_end() {
    for (_, kid, packet, frame) in go_frames() {
        assert_eq!(frame.len(), packet.len() + OVERHEAD);
        let t = trailer(&frame).unwrap();
        assert_eq!((t.kid, t.iv_length), (kid, 12));
        assert_eq!(t.iv[..], frame[frame.len() - 14..frame.len() - 2]);
    }
    assert_eq!(trailer(&[0; OVERHEAD]), None);
    // A bot that wrote another length is seen as such.
    let mut frame = go_frames().pop().unwrap().3;
    let at = frame.len() - 2;
    frame[at] = 16;
    assert_eq!(trailer(&frame).unwrap().iv_length, 16);
}

#[test]
fn a_record_shows_steps_and_repeated_ivs() {
    let (_, _, packet, frame) = go_frames().pop().unwrap();
    let mut r = Recorder::default();
    let mut at = |sequence, timestamp, f: &[u8]| {
        let h = Header {
            sequence,
            timestamp,
            ..Header::default()
        };
        r.packet(&h, f, 5, false)
    };
    let first = at(65535, u32::MAX - 459, &frame);
    assert_eq!(first.get("dseq"), None);
    assert_eq!(first["iv_new"], json!(true));
    assert_eq!(first["toc"], json!(packet[0]));
    // Over both wraps.
    let v = at(0, 500, &frame);
    assert_eq!((&v["dseq"], &v["dts"]), (&json!(1), &json!(960)));
    assert_eq!(v["iv_new"], json!(false));
    // A lost packet, and one that came late.
    assert_eq!(at(2, 2420, &frame)["dseq"], json!(2));
    let v = at(1, 1460, &frame);
    assert_eq!((&v["dseq"], &v["dts"]), (&json!(-1), &json!(-960)));

    let v = opened(json!({}), Some(b"abc"));
    assert_eq!(
        v["sha"],
        json!("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
    );
    assert_eq!((&v["plain_len"], &v["plain_toc"]), (&json!(3), &json!(97)));
    assert_eq!(opened(json!({}), None)["sha"], json!(null));
}

/// RFC 6464 as the server reads it: V in the top bit, then -dBov. The tone
/// is 0.35/sqrt(2) of full scale, 12.1 dB below it.
#[test]
fn the_probe_says_how_loud_it_is() {
    let level = |pcm: &[i16]| audio_level(pcm).marshal().unwrap().to_vec();
    assert_eq!(level(&tone_frame(0)), [0x80 | 12]);
    assert_eq!(level(&tone_frame(74)), [0x80 | 12]);
    assert_eq!(level(&[0; 960]), [127]);
    assert_eq!(level(&[i16::MIN; 960]), [0x80]);
}

// ---------------------------------------------------------------- playout

/// The first `n` packets of track D (660 Hz left, 880 Hz right).
fn packets(n: usize) -> Vec<Vec<u8>> {
    let tone = signal::parse("t20L066R088").unwrap();
    let mut e = opus2::Encoder::new(
        signal::RATE,
        opus2::Channels::Stereo,
        opus2::Application::Audio,
    )
    .unwrap();
    e.set_bitrate(opus2::Bitrate::Bits(128_000)).unwrap();
    (0..n)
        .map(|i| {
            e.encode_vec(&signal::samples(tone, i * 960, (i + 1) * 960), 4000)
                .unwrap()
        })
        .collect()
}

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

static QUIET: [i16; signal::SLOT * 2] = [0; signal::SLOT * 2];

#[test]
fn windows_are_the_packets_in_order() {
    let p = packets(20);
    let t0 = Instant::now();
    let run = |order: &[usize]| {
        let mut out = Vec::new();
        let mut play = Playout::new(t0);
        for (i, &n) in order.iter().enumerate() {
            let now = t0 + ms(20 * i as u64);
            // Over the sequence number's wrap.
            let seq = 65530u16.wrapping_add(n as u16);
            out.extend(play.packet(now, seq, Frame::Opus(p[n].clone())));
            out.extend(play.tick(now));
        }
        (out, play.concealed)
    };
    let mut order: Vec<usize> = (0..20).collect();
    let (straight, concealed) = run(&order);
    assert_eq!((straight.len(), concealed), (4, 0));
    let v = analyse(&straight[2]);
    assert_eq!(
        (&v["l_hz"], &v["r_hz"], &v["pos"]),
        (&json!(660.0), &json!(880.0), &json!(2))
    );
    assert!(v["l_sep"].as_f64().unwrap() > 30.0 && v["r_sep"].as_f64().unwrap() > 30.0);
    // Swapped on the way: the same sound.
    order.swap(7, 8);
    order.swap(12, 14);
    assert!(run(&order) == (straight, 0));
}

/// What is lost or cannot be decrypted takes its 20 ms, so that the
/// position of all that follows is right.
#[test]
fn a_hole_keeps_its_length() {
    let p = packets(30);
    let t0 = Instant::now();
    for unreadable in [false, true] {
        let mut play = Playout::new(t0);
        let mut out = Vec::new();
        for (n, opus) in p.iter().enumerate() {
            let frame = match n {
                8 | 9 if unreadable => Frame::Unreadable,
                8 | 9 => continue,
                _ => Frame::Opus(opus.clone()),
            };
            out.extend(play.packet(t0 + ms(20 * n as u64), n as u16, frame));
        }
        assert_eq!((out.len(), play.concealed), (6, 2 * 960), "{unreadable}");
        assert_eq!(analyse(&out[5])["pos"], json!(5));
    }
    // An injected frame takes its number and no time.
    let mut play = Playout::new(t0);
    let mut out = Vec::new();
    for (n, opus) in p.iter().take(10).enumerate() {
        out.extend(play.packet(t0, 2 * n as u16, Frame::Opus(opus.clone())));
        out.extend(play.packet(t0, 2 * n as u16 + 1, Frame::Injected));
    }
    assert_eq!((out.len(), play.concealed), (2, 0));
}

/// A paused bot is heard as silence in real time, and nothing of the pause
/// is made up from the last packet.
#[test]
fn a_pause_is_silence() {
    let p = packets(10);
    let t0 = Instant::now();
    let mut play = Playout::new(t0);
    assert_eq!(play.tick(t0 + ms(99)).len(), 0);
    // Subscribed, nothing sent yet.
    assert!(play.tick(t0 + ms(100)) == [QUIET.to_vec()]);
    let start = t0 + ms(150);
    let mut heard = Vec::new();
    for (n, opus) in p.iter().take(7).enumerate() {
        let now = start + ms(20 * n as u64);
        heard.extend(play.packet(now, n as u16, Frame::Opus(opus.clone())));
        heard.extend(play.tick(now));
    }
    assert_eq!(heard.len(), 1);
    let last = start + ms(120);
    assert_eq!(play.tick(last + ms(249)).len(), 0);
    let out = play.tick(last + ms(2000));
    // The two packets that were left, filled up, then silence.
    assert!(out[0] != QUIET && out[0][960 * 4..].iter().all(|&s| s == 0));
    assert!(out[1..].iter().all(|w| w[..] == QUIET));
    assert_eq!(out.len(), 1 + 18);
    // Resumed.
    assert_eq!(
        play.packet(last + ms(2001), 7, Frame::Opus(p[7].clone()))
            .len(),
        0
    );
    assert_eq!(play.tick(last + ms(2100)).len(), 0);
    assert_eq!(play.concealed, 0);
}

// ------------------------------------------------------------------- room

#[test]
fn an_offer_tells_the_tracks_codec() {
    let sdp = "v=0\r\nm=application 9 UDP/DTLS/SCTP x\r\na=mid:0\r\n\
        m=audio 9 UDP/TLS/RTP/SAVPF 111 0\r\na=mid:1\r\na=msid:PA_x TR_one\r\n\
        a=rtpmap:0 PCMU/8000\r\na=rtpmap:111 opus/48000/2\r\na=fmtp:111 minptime=10;useinbandfec=1;sprop-stereo=1\r\n\
        m=audio 9 UDP/TLS/RTP/SAVPF 96\r\na=mid:2\r\na=msid:PA_x TR_two\r\n\
        a=rtpmap:96 opus/48000/2\r\na=fmtp:96 minptime=10\r\n";
    let (mid, c) = opus_of(sdp, Some("TR_one"), None).unwrap();
    assert_eq!(mid, "1");
    assert_eq!(
        c["fmtp"],
        json!("minptime=10;sprop-stereo=1;useinbandfec=1")
    );
    assert_eq!(
        (&c["payload_type"], &c["channels"]),
        (&json!(111), &json!(2))
    );
    let (_, c) = opus_of(sdp, None, Some("2")).unwrap();
    assert_eq!(
        (&c["payload_type"], &c["fmtp"]),
        (&json!(96), &json!("minptime=10"))
    );
    assert_eq!(opus_of(sdp, Some("TR_three"), None), None);
}

#[test]
fn enums_read_like_the_sdks() {
    assert_eq!(camel("TF_NO_DTX"), "TfNoDtx");
    assert_eq!(camel("CLIENT_INITIATED"), "ClientInitiated");
    assert_eq!(camel("GCM"), "Gcm");
    let field = |wire, varint, bytes: &[u8]| Field {
        number: 9,
        wire,
        varint,
        bytes: bytes.to_vec(),
    };
    let f = Fields(vec![field(2, 0, &[1, 0x80, 2, 3]), field(0, 7, &[])]);
    assert_eq!(repeated(&f, 9), [1, 256, 3, 7]);
}
