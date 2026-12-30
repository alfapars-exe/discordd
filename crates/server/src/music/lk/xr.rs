//! RTTFromXR, the interceptor server-sdk-go puts last on both peer
//! connections (transport.go:131-142), ported from livekit/mediatransportutil
//! pkg/interceptor/rttfromxr.go (v0.0.0-20260821083140-f234b534b095) onto
//! rtc-interceptor's sans-I/O chain.
//!
//! What it does on the wire, as Go does it:
//! - For every Receiver Reference Time block (RFC 3611 §4.4) in the first
//!   Extended Report of a received compound packet it writes, in one RTCP
//!   write, one XR per local stream: sender SSRC the local stream's, one
//!   DLRR block {SSRC: the XR's sender, LastRR: the middle 32 bits of the
//!   NTP time, DLRR: 0} (rttfromxr.go:157-183). Without a local stream it
//!   writes nothing. Only the first XR of a compound counts (:135-140).
//! - A DLRR block gives the round trip from its first sub-report to
//!   `on_rtt` (:185-193); the publisher's callback does nothing
//!   (transport.go:133-136), the subscriber's sets the transport's RTT.
//! - From the first remote stream bound on, every second it sends an XR
//!   with one RRTR block of the wall clock's NTP time, sender SSRC the first
//!   remote stream's, unless there is none (:42-73, :75-86). Unbinding
//!   swaps the last SSRC into the gap (:88-98), so "first" follows Go's
//!   order.
//!
//! Its writes go through every interceptor nearer the wire, as Go's go
//! through the writer it was bound to; [`SLOT`] puts it above all of them.
//!
//! Vectors from Go: the `xr-case` and `xr-send` lines of
//! tests/lk_engine_go_vectors.txt (tools/lk-engine-vectors.go), made by
//! the Go interceptor itself.

use rtc::interceptor::{AttributedPacket, Interceptor, Packet, Slot, StreamInfo, TaggedPacket};
use rtc::rtcp::extended_report::ExtendedReport;
use rtc::rtcp::extended_report::dlrr::{DLRRReport, DLRRReportBlock};
use rtc::rtcp::extended_report::rrt::ReceiverReferenceTimeReportBlock;
use rtc::sansio::Protocol;
use rtc::shared::TransportContext;
use rtc::shared::error::Error;
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Farther from the wire than every slot rtc-interceptor names (the last,
/// JitterBuffer, is 13000): Go adds RTTFromXR last (transport.go:142).
pub const SLOT: usize = 14000;

/// The ticker of rttfromxr.go:43.
const INTERVAL: Duration = Duration::from_secs(1);

/// Seconds from the NTP epoch (1900) to the Unix epoch.
const NTP_UNIX_OFFSET: u64 = 2_208_988_800;

/// mediatransportutil ToNtpTime (helpers.go:46-55): 32.32 fixed point,
/// the fraction rounded to nearest.
pub fn to_ntp_time(t: SystemTime) -> u64 {
    let d = t.duration_since(UNIX_EPOCH).unwrap_or_default();
    let sec = d.as_secs() + NTP_UNIX_OFFSET;
    let nsec = u64::from(d.subsec_nanos()) << 32;
    let mut frac = nsec / 1_000_000_000;
    if nsec % 1_000_000_000 >= 500_000_000 {
        frac += 1;
    }
    (sec << 32) | frac
}

/// Go's NTP times are time.Now(), the system clock as it stands then; the
/// chain's times are `Instant`s a moment old at most.
fn wall(now: Instant) -> SystemTime {
    SystemTime::now() - Instant::now().saturating_duration_since(now)
}

/// What a DLRR block's round trip is handed to (Go's onRTT).
pub type OnRtt = Arc<dyn Fn(u32) + Send + Sync>;

pub struct RttFromXr {
    on_rtt: OnRtt,
    remote: Vec<u32>,
    local: Vec<u32>,
    next_tick: Option<Instant>,
    read_queue: VecDeque<TaggedPacket>,
    write_queue: VecDeque<TaggedPacket>,
}

impl RttFromXr {
    pub fn new(on_rtt: OnRtt) -> RttFromXr {
        RttFromXr {
            on_rtt,
            remote: Vec::new(),
            local: Vec::new(),
            next_tick: None,
            read_queue: VecDeque::new(),
            write_queue: VecDeque::new(),
        }
    }

    pub fn slot() -> Slot {
        Slot::from(SLOT)
    }

    fn write(&mut self, now: Instant, packets: Vec<Box<dyn rtc::rtcp::Packet>>) {
        self.write_queue.push_back(TaggedPacket {
            now,
            transport: TransportContext::default(),
            message: AttributedPacket::new(Packet::Rtcp(packets)),
        });
    }

    /// handleXR (rttfromxr.go:157-196).
    fn handle_xr(&mut self, now: Instant, xr: &ExtendedReport) {
        for report in &xr.reports {
            let any = report.as_any();
            if let Some(rr) = any.downcast_ref::<ReceiverReferenceTimeReportBlock>() {
                let responses: Vec<Box<dyn rtc::rtcp::Packet>> = self
                    .local
                    .iter()
                    .map(|&ssrc| {
                        Box::new(ExtendedReport {
                            sender_ssrc: ssrc,
                            reports: vec![Box::new(DLRRReportBlock {
                                reports: vec![DLRRReport {
                                    ssrc: xr.sender_ssrc,
                                    last_rr: (rr.ntp_timestamp >> 16) as u32,
                                    dlrr: 0,
                                }],
                            })],
                        }) as Box<dyn rtc::rtcp::Packet>
                    })
                    .collect();
                if !responses.is_empty() {
                    self.write(now, responses);
                }
            } else if let Some(block) = any.downcast_ref::<DLRRReportBlock>()
                && let Some(first) = block.reports.first()
            {
                let now32 = (to_ntp_time(wall(now)) >> 16) as u32;
                let diff = now32.wrapping_sub(first.last_rr).wrapping_sub(first.dlrr);
                let rtt = (f64::from(diff) * 1000.0 / 65536.0).ceil() as u32;
                (self.on_rtt)(rtt);
            }
        }
    }
}

/// pion binds a stream once in its life; webrtc-rs binds it again after
/// each renegotiation, without an unbind between.
fn bind(v: &mut Vec<u32>, ssrc: u32) {
    if !v.contains(&ssrc) {
        v.push(ssrc);
    }
}

fn swap_remove_first(v: &mut Vec<u32>, ssrc: u32) {
    if let Some(i) = v.iter().position(|&s| s == ssrc) {
        v.swap_remove(i);
    }
}

impl Protocol<TaggedPacket, TaggedPacket, ()> for RttFromXr {
    type Rout = TaggedPacket;
    type Wout = TaggedPacket;
    type Eout = ();
    type Error = Error;
    type Time = Instant;

    fn handle_read(&mut self, msg: TaggedPacket) -> Result<(), Error> {
        if let Packet::Rtcp(packets) = &msg.message.packet
            && let Some(xr) = packets
                .iter()
                .find_map(|p| p.as_any().downcast_ref::<ExtendedReport>())
        {
            self.handle_xr(msg.now, xr);
        }
        self.read_queue.push_back(msg);
        Ok(())
    }

    fn poll_read(&mut self) -> Option<TaggedPacket> {
        self.read_queue.pop_front()
    }

    fn handle_write(&mut self, msg: TaggedPacket) -> Result<(), Error> {
        self.write_queue.push_back(msg);
        Ok(())
    }

    fn poll_write(&mut self) -> Option<TaggedPacket> {
        self.write_queue.pop_front()
    }

    fn handle_timeout(&mut self, now: Instant) -> Result<(), Error> {
        let Some(due) = self.next_tick else {
            return Ok(());
        };
        if now < due {
            return Ok(());
        }
        // time.Ticker drops ticks it could not deliver.
        let mut next = due + INTERVAL;
        while next <= now {
            next += INTERVAL;
        }
        self.next_tick = Some(next);
        let sender = self.remote.first().copied().unwrap_or(0);
        if sender != 0 {
            let ntp = to_ntp_time(wall(now));
            self.write(
                now,
                vec![Box::new(ExtendedReport {
                    sender_ssrc: sender,
                    reports: vec![Box::new(ReceiverReferenceTimeReportBlock {
                        ntp_timestamp: ntp,
                    })],
                })],
            );
        }
        Ok(())
    }

    fn poll_timeout(&mut self) -> Option<Instant> {
        self.next_tick
    }
}

impl Interceptor for RttFromXr {
    fn bind_local_stream(&mut self, info: &StreamInfo) {
        bind(&mut self.local, info.ssrc);
    }

    fn unbind_local_stream(&mut self, info: &StreamInfo) {
        swap_remove_first(&mut self.local, info.ssrc);
    }

    fn bind_remote_stream(&mut self, info: &StreamInfo) {
        if self.next_tick.is_none() {
            self.next_tick = Some(Instant::now() + INTERVAL);
        }
        bind(&mut self.remote, info.ssrc);
    }

    fn unbind_remote_stream(&mut self, info: &StreamInfo) {
        swap_remove_first(&mut self.remote, info.ssrc);
    }
}

#[cfg(test)]
mod tests {
    //! U10: the interceptor against the Go interceptor's own bytes.

    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    const VECTORS: &str = include_str!("../../../tests/lk_engine_go_vectors.txt");

    fn unhex(s: &str) -> Vec<u8> {
        let s = s.trim_end_matches('.');
        (0..s.len() / 2)
            .map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).expect("hex"))
            .collect()
    }

    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    fn ssrcs(s: &str) -> Vec<u32> {
        unhex(s)
            .chunks(4)
            .map(|c| u32::from_be_bytes([c[0], c[1], c[2], c[3]]))
            .collect()
    }

    fn info(ssrc: u32) -> StreamInfo {
        StreamInfo {
            ssrc,
            ..Default::default()
        }
    }

    fn counter() -> (OnRtt, Arc<AtomicU32>) {
        let calls = Arc::new(AtomicU32::new(0));
        let c = calls.clone();
        (
            Arc::new(move |_| {
                c.fetch_add(1, Ordering::SeqCst);
            }),
            calls,
        )
    }

    fn writes(x: &mut RttFromXr) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        while let Some(w) = x.poll_write() {
            let Packet::Rtcp(pkts) = w.message.packet else {
                panic!("rtp written")
            };
            out.push(rtc::rtcp::packet::marshal(&pkts).expect("marshal").to_vec());
        }
        out
    }

    fn lines(kind: &str) -> Vec<Vec<&'static str>> {
        VECTORS
            .lines()
            .map(|l| l.split('\t').collect::<Vec<_>>())
            .filter(|f| f[0] == kind)
            .collect()
    }

    #[test]
    fn xr_cases_match_go() {
        let cases = lines("xr-case");
        assert_eq!(cases.len(), 8);
        for f in cases {
            let (on_rtt, calls) = counter();
            let mut x = RttFromXr::new(on_rtt);
            for s in ssrcs(f[2]) {
                x.bind_local_stream(&info(s));
            }
            let raw = unhex(f[3]);
            let mut raw: &[u8] = &raw;
            let pkts = rtc::rtcp::packet::unmarshal(&mut raw).expect("unmarshal");
            let now = Instant::now();
            x.handle_read(TaggedPacket {
                now,
                transport: TransportContext::default(),
                message: AttributedPacket::new(Packet::Rtcp(pkts)),
            })
            .unwrap();
            assert!(x.poll_read().is_some(), "{}: read passed on", f[1]);
            assert!(x.poll_read().is_none());
            let got: Vec<String> = writes(&mut x).iter().map(|w| hex(w)).collect();
            let want = f[4].trim_end_matches('.');
            assert_eq!(got.join("|"), want, "{}", f[1]);
            assert_eq!(calls.load(Ordering::SeqCst).to_string(), f[5], "{}", f[1]);
            // The receiver report path never arms the ticker.
            assert_eq!(x.poll_timeout(), None, "{}", f[1]);
        }
    }

    #[test]
    fn xr_sends_match_go() {
        let cases = lines("xr-send");
        assert_eq!(cases.len(), 4);
        for f in cases {
            let (on_rtt, _) = counter();
            let mut x = RttFromXr::new(on_rtt);
            let before = Instant::now();
            for s in ssrcs(f[2]) {
                x.bind_remote_stream(&info(s));
            }
            for s in ssrcs(f[3]) {
                x.unbind_remote_stream(&info(s));
            }
            let Some(due) = x.poll_timeout() else {
                assert_eq!(f[4], "-", "{}: no ticker", f[1]);
                assert!(ssrcs(f[2]).is_empty());
                continue;
            };
            let after = due.duration_since(before).as_millis();
            assert!((1000..1100).contains(&after), "{}: {after} ms", f[1]);
            x.handle_timeout(due).unwrap();
            let w = writes(&mut x);
            if f[4] == "-" {
                assert!(w.is_empty(), "{}", f[1]);
                assert_eq!(f[6], "-");
                continue;
            }
            assert_eq!(f[6], "1000");
            assert_eq!(w.len(), 1, "{}", f[1]);
            let b = &w[0];
            assert_eq!(f[5], "rrtr(len=20,ntp-recent=true)");
            assert_eq!(b.len(), 20, "{}", f[1]);
            assert_eq!(&b[..4], &[0x80, 207, 0, 4]);
            assert_eq!(hex(&b[4..8]), f[4], "{}", f[1]);
            assert_eq!(&b[8..12], &[4, 0, 0, 2], "{}: RRTR block", f[1]);
            let ntp = u64::from_be_bytes(b[12..20].try_into().unwrap());
            let now = to_ntp_time(SystemTime::now());
            assert!(
                now.abs_diff(ntp) < 5 << 32,
                "{}: ntp {ntp:x} now {now:x}",
                f[1]
            );
            // Next tick a second on, never earlier.
            assert_eq!(x.poll_timeout(), Some(due + INTERVAL));
        }
    }

    /// A renegotiation binds every stream again: still one answer each, and
    /// the first remote stream stays the sender.
    #[test]
    fn rebinding_a_stream_changes_nothing() {
        let (on_rtt, _) = counter();
        let mut x = RttFromXr::new(on_rtt);
        for _ in 0..3 {
            x.bind_local_stream(&info(5));
            x.bind_remote_stream(&info(6));
            x.bind_remote_stream(&info(7));
        }
        let xr = ExtendedReport {
            sender_ssrc: 9,
            reports: vec![Box::new(ReceiverReferenceTimeReportBlock {
                ntp_timestamp: 1 << 32,
            })],
        };
        x.handle_xr(Instant::now(), &xr);
        let w = writes(&mut x);
        assert_eq!(w.len(), 1);
        assert_eq!(w[0].len(), 24, "one XR with one DLRR block");
        x.unbind_remote_stream(&info(6));
        x.handle_timeout(x.next_tick.unwrap()).unwrap();
        assert_eq!(&writes(&mut x)[0][4..8], &[0, 0, 0, 7]);
    }

    #[test]
    fn dlrr_round_trip_is_gos_formula() {
        let got = Arc::new(AtomicU32::new(u32::MAX));
        let g = got.clone();
        let mut x = RttFromXr::new(Arc::new(move |r| g.store(r, Ordering::SeqCst)));
        let now = Instant::now();
        let now32 = (to_ntp_time(wall(now)) >> 16) as u32;
        // 0x8000 in 1/65536 s is 500 ms; 0x1000 of it was the peer's delay.
        let xr = ExtendedReport {
            sender_ssrc: 7,
            reports: vec![Box::new(DLRRReportBlock {
                reports: vec![
                    DLRRReport {
                        ssrc: 1,
                        last_rr: now32.wrapping_sub(0x8000),
                        dlrr: 0x1000,
                    },
                    DLRRReport {
                        ssrc: 2,
                        last_rr: 0,
                        dlrr: 0,
                    },
                ],
            })],
        };
        x.handle_xr(now, &xr);
        // ceil(0x7000 * 1000 / 65536) = 438
        assert_eq!(got.load(Ordering::SeqCst), 438);
    }

    #[test]
    fn to_ntp_time_rounds_like_go() {
        // 1970-01-01T00:00:00.5Z: half a second is exactly 0x80000000.
        let t = UNIX_EPOCH + Duration::from_millis(500);
        assert_eq!(to_ntp_time(t), (NTP_UNIX_OFFSET << 32) | 0x8000_0000);
        // 200 ns (Windows' SystemTime counts in 100 ns): 858.99 rounds up
        // to 859, 300 ns's 1288.49 down to 1288.
        let t = UNIX_EPOCH + Duration::from_nanos(200);
        assert_eq!(to_ntp_time(t), (NTP_UNIX_OFFSET << 32) | 859);
        let t = UNIX_EPOCH + Duration::from_nanos(300);
        assert_eq!(to_ntp_time(t), (NTP_UNIX_OFFSET << 32) | 1288);
    }
}
