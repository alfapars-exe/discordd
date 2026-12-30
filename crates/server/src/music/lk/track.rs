//! The published track: server-sdk-go v2.19.0's `LocalTrack`
//! (localtrack.go) as the bot uses it, on webrtc-rs' `TrackLocalStaticRTP`.
//!
//! - ids and codec: `NewLocalSampleTrack` (localtrack.go:112-160);
//! - [`MusicTrack::bind`]: `LocalTrack.Bind` (localtrack.go:210-269). A new
//!   random sequence and timestamp for every binding, with the SSRC and the
//!   payload type of that binding stamped by our own packetizer: pion's
//!   `TrackLocalStaticRTP` writes both into every packet
//!   (track_local_static.go:202-203), webrtc-rs forwards the header as it is
//!   and its sender drops a packet with another SSRC or payload type;
//! - [`MusicTrack::output`]: the write half of one song. The pump thread
//!   builds the packet under the bot lock and hands it to the writer task
//!   after it, through a channel of [`WRITER_SLOTS`] (plan-v2 §10.4);
//! - [`MusicTrack::local`]: the sending half of one publication. Go publishes
//!   the same LocalTrack again after a full reconnect (localparticipant.go:
//!   562-593): its ids and its encryptor stay, its SSRC is the new sender's.
//!   A webrtc-rs track belongs to one connection and carries its SSRC, so
//!   each publication has its own inside this one;
//! - the writer task and the RTCP reader (rtcpWorker, localtrack.go:597-634:
//!   the bot uses nothing of what it reads; webrtc-rs needs it read).

use super::pump::{
    FrameEncryptor, PacketSink, Packetizer, ReadyGate, RtpPacket, TrackOutput, TrackWriter,
};
use rtc::media_stream::MediaStreamTrack;
use rtc::rtp_transceiver::rtp_sender::{
    RTCRtpCodec, RTCRtpCodingParameters, RTCRtpEncodingParameters, RtpCodecKind,
};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard};
use tokio::sync::mpsc;
use webrtc::media_stream::track_local::TrackLocal;
use webrtc::media_stream::track_local::static_rtp::TrackLocalStaticRTP;

/// Packets between the pump thread and the writer task: 160 ms. Go writes
/// to the socket under the bot lock instead; a full channel blocks the pump
/// thread only, never the lock.
pub const WRITER_SLOTS: usize = 8;

/// The shortuuid alphabet of LiveKit's guid package (utils/guid/id.go).
const GUID_ALPHABET: &[u8; 57] = b"23456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";
/// guid.Size.
const GUID_SIZE: usize = 12;

/// guid.New: the prefix and 12 random characters.
fn guid(prefix: &str) -> String {
    let mut out = prefix.to_string();
    while out.len() < prefix.len() + GUID_SIZE {
        let mut b = [0u8; 1];
        getrandom::fill(&mut b).expect("random");
        // 228 = 4 * 57: a draw above would favour the first characters.
        if b[0] < 228 {
            out.push(GUID_ALPHABET[usize::from(b[0] % 57)] as char);
        }
    }
    out
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The pump's end of the writer channel. A closed channel is a track that
/// is gone; the packet is dropped without an error, like every other write
/// webrtc-rs cannot deliver (plan-v2 §20.1).
#[derive(Clone)]
pub struct WriterChannel(mpsc::Sender<RtpPacket>);

impl PacketSink for WriterChannel {
    fn send(&mut self, packet: RtpPacket) {
        let _ = self.0.blocking_send(packet);
    }
}

/// What one publication sends with.
#[derive(Clone)]
struct Sending {
    ssrc: u32,
    rtp: Arc<TrackLocalStaticRTP>,
}

pub struct MusicTrack {
    cid: String,
    stream: String,
    sending: Arc<Mutex<Sending>>,
    writer: Arc<Mutex<TrackWriter>>,
    packets: mpsc::Sender<RtpPacket>,
    /// The writer task's end until [`MusicTrack::start`].
    waiting: Mutex<Option<mpsc::Receiver<RtpPacket>>>,
    tasks: Mutex<Tasks>,
}

#[derive(Default)]
struct Tasks {
    writer: Option<tokio::task::AbortHandle>,
    /// The current publication's.
    rtcp: Option<tokio::task::AbortHandle>,
}

impl Sending {
    /// The capability is the bot's `{audio/opus, 48000, 2}`
    /// (music_bot_pipeline.go:91-95); the fmtp line is the one both stacks
    /// register for Opus.
    fn new(cid: &str, stream: &str) -> Sending {
        let mut b = [0u8; 4];
        getrandom::fill(&mut b).expect("random");
        // pion's NewRTPSender draws a random SSRC (rtpsender.go:106).
        let ssrc = u32::from_le_bytes(b);
        let rtp = TrackLocalStaticRTP::new(MediaStreamTrack::new(
            stream.to_string(),
            cid.to_string(),
            cid.to_string(),
            RtpCodecKind::Audio,
            vec![RTCRtpEncodingParameters {
                rtp_coding_parameters: RTCRtpCodingParameters {
                    ssrc: Some(ssrc),
                    ..Default::default()
                },
                codec: RTCRtpCodec {
                    mime_type: "audio/opus".into(),
                    clock_rate: 48_000,
                    channels: 2,
                    sdp_fmtp_line: "minptime=10;useinbandfec=1".into(),
                    rtcp_feedback: vec![],
                },
                ..Default::default()
            }],
        ));
        Sending {
            ssrc,
            rtp: Arc::new(rtp),
        }
    }
}

impl MusicTrack {
    /// NewLocalSampleTrack with WithFrameEncryptor.
    pub fn new(encryptor: Box<dyn FrameEncryptor + Send>) -> Arc<MusicTrack> {
        let (cid, stream) = (guid("TR_"), guid("ST_"));
        let (packets, waiting) = mpsc::channel(WRITER_SLOTS);
        Arc::new(MusicTrack {
            sending: Arc::new(Mutex::new(Sending::new(&cid, &stream))),
            cid,
            stream,
            writer: Arc::new(Mutex::new(TrackWriter {
                encryptor: Some(encryptor),
                ..TrackWriter::default()
            })),
            packets,
            waiting: Mutex::new(Some(waiting)),
            tasks: Mutex::default(),
        })
    }

    /// The track's id, the `cid` of its publication.
    pub fn cid(&self) -> &str {
        &self.cid
    }

    /// The sending half for the next publication, with an SSRC of its own.
    /// Packets built for the one before are dropped from here on.
    pub fn local(&self) -> Arc<dyn TrackLocal> {
        let new = Sending::new(&self.cid, &self.stream);
        let rtp = new.rtp.clone();
        *lock(&self.sending) = new;
        rtp
    }

    /// Starts the writer, once, and the publication's RTCP reader, once the
    /// track is on a sender. Both end with [`MusicTrack::close`]; the reader
    /// with its connection too.
    pub fn start(&self) {
        let mut tasks = lock(&self.tasks);
        if let Some(mut packets) = lock(&self.waiting).take() {
            let sending = self.sending.clone();
            let writer = tokio::spawn(async move {
                while let Some(packet) = packets.recv().await {
                    let now = lock(&sending).clone();
                    if packet.header.ssrc != now.ssrc {
                        continue;
                    }
                    // "track is not binding yet", or a driver that has
                    // ended: there is nobody to tell (plan-v2 §20.1).
                    let _ = now.rtp.write_rtp(packet).await;
                }
            });
            tasks.writer = Some(writer.abort_handle());
        }
        let rtp = lock(&self.sending).rtp.clone();
        let rtcp = tokio::spawn(async move { while rtp.poll().await.is_some() {} });
        if let Some(old) = tasks.rtcp.replace(rtcp.abort_handle()) {
            old.abort();
        }
    }

    /// LocalTrack.Bind, and IsBound from here on.
    pub fn bind(&self, payload_type: u8, gate: &ReadyGate) {
        let ssrc = lock(&self.sending).ssrc;
        lock(&self.writer).packetizer = Some(Packetizer::random(ssrc, payload_type));
        gate.bound.store(true, Ordering::SeqCst);
    }

    /// The write half for one song.
    pub fn output(&self) -> TrackOutput<WriterChannel> {
        TrackOutput::new(self.writer.clone(), WriterChannel(self.packets.clone()))
    }

    #[cfg(test)]
    pub fn ssrc(&self) -> u32 {
        lock(&self.sending).ssrc
    }

    #[cfg(test)]
    pub fn is_closed(&self) -> bool {
        lock(&self.tasks).writer.is_none()
    }

    /// The room is left, or the server has unpublished the track: ends both
    /// tasks. A pump thread that waits for a
    /// slot is released at once and its packets go nowhere.
    pub fn close(&self) {
        lock(&self.waiting).take();
        let tasks = std::mem::take(&mut *lock(&self.tasks));
        for t in [tasks.writer, tasks.rtcp].into_iter().flatten() {
            t.abort();
        }
    }
}

impl Drop for MusicTrack {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::super::pump::{FRAME, TrackSink};
    use super::*;
    use std::time::{Duration, Instant};

    struct Plain;
    impl FrameEncryptor for Plain {
        fn encrypt_frame(&mut self, payload: &[u8]) -> Result<Vec<u8>, String> {
            Ok(payload.to_vec())
        }
    }

    #[test]
    fn guids_are_livekits() {
        for _ in 0..500 {
            let g = guid("TR_");
            assert_eq!(g.len(), 15);
            assert!(g[3..].bytes().all(|b| GUID_ALPHABET.contains(&b)), "{g}");
        }
        assert_ne!(guid("TR_"), guid("TR_"));
    }

    /// U7, the binding half (localtrack.go:210-269), step by step as Go's
    /// LocalTrack did it (tools/lk-bind-vectors.go): an unbound track takes
    /// samples and sends nothing; a binding stamps its SSRC and payload type
    /// and opens the gate; songs share one sequence; the next binding draws
    /// new numbers. The steps without a binding after the first one are
    /// webrtc-rs' own (the next test).
    #[test]
    fn bindings_match_go_local_track() {
        let vectors = include_str!("../../../tests/lk_bind_go_vectors.txt");
        let track = MusicTrack::new(Box::new(Plain));
        let gate = ReadyGate::default();
        let mut packets = lock(&track.waiting).take().unwrap();
        let mut last: Option<(u16, u32)> = None;
        let mut steps = Vec::new();
        for line in vectors.lines() {
            let want: Vec<&str> = line.split('\t').collect();
            match want[0] {
                "bound" => track.bind(109, &gate),
                "rebound" => track.bind(111, &gate),
                "after-unbind" | "closed-pipe" => continue,
                _ => {}
            }
            assert_eq!(gate.bound.load(Ordering::SeqCst), want[0] != "unbound");
            // A song of its own for every step.
            let mut song = track.output();
            assert_eq!(want[1], "<nil>");
            song.write_sample(&[1, 2, 3, 4], FRAME).unwrap();
            song.flush();
            let Ok(packet) = packets.try_recv() else {
                assert_eq!(want[2], "0", "{line}");
                steps.push(want[0]);
                continue;
            };
            let h = packet.header;
            assert_eq!(want[2], "1", "{line}");
            assert_eq!(h.ssrc, lock(&track.sending).ssrc);
            assert_eq!(h.payload_type.to_string(), want[4], "{line}");
            assert_eq!(h.marker.to_string(), want[5], "{line}");
            let next = last.is_some_and(|(s, t)| {
                (s.wrapping_add(1), t.wrapping_add(960)) == (h.sequence_number, h.timestamp)
            });
            assert_eq!(if next { "next" } else { "new" }, want[6], "{line}");
            last = Some((h.sequence_number, h.timestamp));
            assert!(packets.try_recv().is_err());
            steps.push(want[0]);
        }
        assert_eq!(
            steps,
            [
                "unbound",
                "bound",
                "bound-again",
                "rebound",
                "rebound-again"
            ]
        );
    }

    /// U7, webrtc-rs' own failures: a track that is on no sender ("track is
    /// not binding yet") swallows its packets, and the writer goes on.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_track_without_a_sender_swallows_packets() {
        let track = MusicTrack::new(Box::new(Plain));
        track.bind(111, &ReadyGate::default());
        let rtp = lock(&track.sending).rtp.clone();
        let refused = rtp.write_rtp(RtpPacket::default()).await;
        assert!(
            refused.unwrap_err().to_string().contains("not binding yet"),
            "webrtc-rs' text"
        );
        track.start();
        let mut song = track.output();
        let pump = std::thread::spawn(move || {
            for _ in 0..WRITER_SLOTS * 4 {
                song.write_sample(&[1; 4], FRAME).unwrap();
                song.flush();
            }
        });
        let end = Instant::now() + Duration::from_secs(5);
        while !pump.is_finished() {
            assert!(Instant::now() < end, "the writer stopped");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        pump.join().unwrap();
        // Every packet was tried: the writer still waits for the next one.
        while track.packets.capacity() < WRITER_SLOTS {
            assert!(Instant::now() < end, "the writer stopped");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(!lock(&track.tasks).writer.as_ref().unwrap().is_finished());
        assert!(!track.packets.is_closed());
    }

    /// U7, the closed channel: a pump thread blocked on a full channel is
    /// released when the room is left, and later writes are still no error.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn leaving_releases_a_blocked_pump() {
        let track = MusicTrack::new(Box::new(Plain));
        track.bind(111, &ReadyGate::default());
        // Nobody reads: the writer has not been started.
        let mut song = track.output();
        let (full, blocked) = std::sync::mpsc::channel();
        let pump = std::thread::spawn(move || {
            for i in 0..WRITER_SLOTS + 3 {
                song.write_sample(&[1; 4], FRAME).unwrap();
                if i == WRITER_SLOTS {
                    full.send(()).unwrap();
                }
                song.flush();
            }
        });
        blocked.recv_timeout(Duration::from_secs(5)).unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!pump.is_finished(), "the channel holds more than its slots");
        track.close();
        let end = Instant::now() + Duration::from_secs(5);
        while !pump.is_finished() {
            assert!(Instant::now() < end, "the pump is still blocked");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        pump.join().unwrap();
    }
}
