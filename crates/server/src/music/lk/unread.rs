//! A remote track nobody reads.
//!
//! The bot subscribes to the room and never reads what it receives. In pion
//! an interceptor sees an RTP packet only when somebody reads the track
//! (track_remote.go:110-150), and the connection reads exactly one of every
//! track by itself, to learn its codec (peerconnection.go:1682-1700, peek).
//! So the receiver reports, NACKs and transport-wide feedback the Go bot
//! sends describe that one packet for ever: nothing lost, no jitter, the
//! same highest sequence number. RTCP is read (server-sdk-go publication.go:
//! 267-290, rtcpWorker), so the reports do carry the last sender report.
//!
//! webrtc-rs runs every packet through its chain whether or not it is read.
//! [`Unread`] stands in front of the interceptors that count and passes the
//! first packet of an SSRC only: the server gets Go's reports, and with them
//! the same connection quality for the bot.
//!
//! Vector: tools/lk-unread-vectors.go.

use rtc::interceptor::{Interceptor, Packet, Slot, StreamInfo, TaggedPacket};
use rtc::sansio::Protocol;
use rtc::shared::error::Error;
use std::collections::{HashSet, VecDeque};
use std::time::Instant;

/// Nearer the wire than all that count what is received (NackGenerator, the
/// first of them, is 7000).
pub const SLOT: usize = 6900;

#[derive(Default)]
pub struct Unread {
    /// The SSRCs whose first packet has passed.
    seen: HashSet<u32>,
    read_queue: VecDeque<TaggedPacket>,
    write_queue: VecDeque<TaggedPacket>,
}

impl Unread {
    pub fn slot() -> Slot {
        Slot::from(SLOT)
    }
}

impl Protocol<TaggedPacket, TaggedPacket, ()> for Unread {
    type Rout = TaggedPacket;
    type Wout = TaggedPacket;
    type Eout = ();
    type Error = Error;
    type Time = Instant;

    fn handle_read(&mut self, msg: TaggedPacket) -> Result<(), Error> {
        if let Packet::Rtp(p) = &msg.message.packet
            && !self.seen.insert(p.header.ssrc)
        {
            return Ok(());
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
}

/// webrtc-rs binds a stream again after each renegotiation, which is not a
/// new track; only its end forgets it.
impl Interceptor for Unread {
    fn bind_local_stream(&mut self, _: &StreamInfo) {}
    fn unbind_local_stream(&mut self, _: &StreamInfo) {}
    fn bind_remote_stream(&mut self, _: &StreamInfo) {}
    fn unbind_remote_stream(&mut self, info: &StreamInfo) {
        self.seen.remove(&info.ssrc);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rtc::interceptor::{AttributedPacket, ReceiverReportBuilder, Registry};
    use rtc::rtcp::receiver_report::ReceiverReport;
    use rtc::rtcp::sender_report::SenderReport;
    use rtc::shared::TransportContext;
    use std::time::Duration;

    fn tagged(now: Instant, packet: Packet) -> TaggedPacket {
        TaggedPacket {
            now,
            transport: TransportContext::default(),
            message: AttributedPacket::new(packet),
        }
    }

    /// The reports of a track that loses every other packet, a sender report
    /// a second, against pion's with one packet read.
    #[test]
    fn reports_of_an_unread_track_are_pions() {
        let mut chain = Registry::new()
            .with(Slot::ReceiverReport, ReceiverReportBuilder::new().build())
            .with(Unread::slot(), Unread::default())
            .build();
        let info = StreamInfo {
            ssrc: 77,
            clock_rate: 48_000,
            ..Default::default()
        };
        chain.bind_remote_stream(&info);
        let t0 = Instant::now();
        let mut got = Vec::new();
        let mut passed = 0;
        for i in 0..150u32 {
            let now = t0 + Duration::from_millis(u64::from(i) * 20);
            chain.handle_timeout(now).unwrap();
            while let Some(w) = chain.poll_write() {
                let Packet::Rtcp(pkts) = w.message.packet else {
                    panic!("rtp written")
                };
                for p in pkts {
                    let r = p.as_any().downcast_ref::<ReceiverReport>().expect("RR");
                    let b = &r.reports[0];
                    got.push(format!(
                        "{}\t{}\t{}\t{}\t{}\t{}\t{}",
                        b.ssrc,
                        b.last_sequence_number,
                        b.fraction_lost,
                        b.total_lost,
                        b.jitter,
                        b.last_sender_report,
                        b.delay
                    ));
                }
            }
            if i % 50 == 25 {
                let sr = SenderReport {
                    ssrc: 77,
                    ntp_time: u64::from(1000 + i) << 32,
                    ..Default::default()
                };
                let sr = tagged(now, Packet::Rtcp(vec![Box::new(sr)]));
                chain.handle_read(sr).unwrap();
            }
            if i % 2 == 1 {
                let mut p = rtc::rtp::Packet::default();
                p.header.ssrc = 77;
                p.header.sequence_number = 65_500u16.wrapping_add(i as u16);
                p.header.timestamp = i * 1111;
                chain.handle_read(tagged(now, Packet::Rtp(p))).unwrap();
            }
            // A renegotiation.
            if i == 60 {
                chain.bind_remote_stream(&info);
            }
            while let Some(m) = chain.poll_read() {
                passed += usize::from(matches!(m.message.packet, Packet::Rtp(_)));
            }
        }
        assert_eq!(passed, 1);
        let want = include_str!("../../../tests/lk_unread_go_vectors.txt");
        assert_eq!(got, want.lines().collect::<Vec<_>>());
        chain.unbind_remote_stream(&info);
    }
}
