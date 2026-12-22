//! The bot's track request, as Go's bot sends it.
//!
//! The LiveKit SDK asks the server for a track with `AddTrackRequest`, and
//! its request for an audio track always says mono and, in an encrypted
//! room, "no RED". Go's bot (`lksdk.TrackPublicationOptions{Stereo: true}`)
//! says stereo and leaves RED alone. The server takes both from the
//! request: without `stereo` its SDP answer carries no `stereo=1`, the
//! encoder then mixes both channels into one, and every listener hears
//! mono; `disable_red` is part of the `TrackInfo` every client receives
//! and decides whether the server adds redundancy for listeners.
//!
//! The SDK has no option for either, but it takes its signalling
//! WebSocket from a client the host may provide (`livekit_net::WsClient`).
//! This one hands every connection to the SDK's own client and changes two
//! things on the way out:
//! - an `AddTrackRequest` for an audio track gets `stereo = true` and
//!   `disable_red = false` (Go's request);
//! - an SDP offer loses RED from the audio sections it sends on. With
//!   `disable_red = false` the server would otherwise ask for RED, and
//!   libwebrtc encrypts a frame after it has wrapped it in RED, which the
//!   server cannot read. Without RED in the offer the bot sends plain Opus,
//!   as Go's bot does.
//!
//! Everything else, and every frame from the server, passes untouched.

use livekit_net::{Header, TransportError, WsClient, WsConnectResult, WsConnection};
use livekit_protocol as proto;
use prost::Message;
use std::sync::Arc;

/// Makes the SDK open its signalling connections through [`Signal`]. The
/// SDK keeps the first client it is given for the life of the process;
/// the bot is this process's only LiveKit client.
pub fn install() {
    if !livekit_net::has_ws_client() {
        livekit_net::set_ws_client(Arc::new(Signal {
            inner: livekit_net::testing::native_ws_client(),
        }));
    }
}

struct Signal {
    inner: Arc<dyn WsClient>,
}

#[async_trait::async_trait]
impl WsClient for Signal {
    async fn connect(
        &self,
        url: String,
        headers: Vec<Header>,
        timeout_ms: u64,
    ) -> Result<WsConnectResult, TransportError> {
        let inner = self
            .inner
            .connect(url, headers, timeout_ms)
            .await?
            .connection;
        Ok(WsConnectResult {
            connection: Arc::new(Connection { inner }),
        })
    }
}

struct Connection {
    inner: Arc<dyn WsConnection>,
}

#[async_trait::async_trait]
impl WsConnection for Connection {
    async fn send(&self, frame: Vec<u8>) -> Result<(), TransportError> {
        self.inner.send(outgoing(frame)).await
    }

    async fn recv(&self) -> Result<Option<Vec<u8>>, TransportError> {
        self.inner.recv().await
    }

    async fn close(&self) {
        self.inner.close().await
    }
}

/// One frame from the SDK to the server: a `SignalRequest`.
// `stereo` is the field Go's SDK sets; the server derives the track's
// audio features from it.
#[allow(deprecated)]
fn outgoing(frame: Vec<u8>) -> Vec<u8> {
    use proto::signal_request::Message as M;
    let Ok(mut request) = proto::SignalRequest::decode(frame.as_slice()) else {
        return frame;
    };
    match &mut request.message {
        Some(M::AddTrack(track)) if track.r#type == proto::TrackType::Audio as i32 => {
            track.stereo = true;
            track.disable_red = false;
        }
        Some(M::Offer(offer)) => match without_red(&offer.sdp) {
            Some(sdp) => offer.sdp = sdp,
            None => return frame,
        },
        _ => return frame,
    }
    request.encode_to_vec()
}

/// The offer without RED in the audio sections that send, or `None` when
/// there is nothing to take out.
fn without_red(sdp: &str) -> Option<String> {
    let mut out = String::with_capacity(sdp.len());
    let mut changed = false;
    let mut rest = sdp;
    // The session part, then one section per `m=` line.
    while !rest.is_empty() {
        let end = section_end(rest);
        let (section, tail) = rest.split_at(end);
        match audio_without_red(section) {
            Some(rewritten) => {
                out.push_str(&rewritten);
                changed = true;
            }
            None => out.push_str(section),
        }
        rest = tail;
    }
    changed.then_some(out)
}

/// Where the section that starts `text` ends: at the next line that
/// starts with `m=`.
fn section_end(text: &str) -> usize {
    let mut at = 0;
    for line in text.split_inclusive('\n') {
        if at > 0 && line.starts_with("m=") {
            return at;
        }
        at += line.len();
    }
    text.len()
}

fn audio_without_red(section: &str) -> Option<String> {
    if !section.starts_with("m=audio ") {
        return None;
    }
    let lines: Vec<&str> = section.split_inclusive('\n').collect();
    let sends = lines
        .iter()
        .any(|l| matches!(l.trim_end(), "a=sendonly" | "a=sendrecv"));
    if !sends {
        return None;
    }
    // a=rtpmap:63 red/48000/2
    let red: Vec<&str> = lines
        .iter()
        .filter_map(|l| {
            let (payload, codec) = l.trim_end().strip_prefix("a=rtpmap:")?.split_once(' ')?;
            let name = codec.split('/').next()?;
            name.eq_ignore_ascii_case("red").then_some(payload)
        })
        .collect();
    if red.is_empty() {
        return None;
    }
    let mut out = String::with_capacity(section.len());
    for (i, line) in lines.iter().enumerate() {
        let text = line.trim_end_matches(['\r', '\n']);
        let ending = &line[text.len()..];
        if i == 0 {
            // m=audio 9 UDP/TLS/RTP/SAVPF 111 63 9 0 8
            let kept: Vec<&str> = text
                .split(' ')
                .enumerate()
                .filter(|(n, word)| *n < 3 || !red.contains(word))
                .map(|(_, word)| word)
                .collect();
            out.push_str(&kept.join(" "));
            out.push_str(ending);
            continue;
        }
        let of_red = ["a=rtpmap:", "a=fmtp:", "a=rtcp-fb:"].iter().any(|prefix| {
            text.strip_prefix(prefix)
                .and_then(|rest| rest.split([' ', '/']).next())
                .is_some_and(|payload| red.contains(&payload))
        });
        if !of_red {
            out.push_str(line);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const OFFER: &str = "v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\n\
        m=audio 9 UDP/TLS/RTP/SAVPF 111 63 9 0 8\r\na=mid:0\r\na=recvonly\r\n\
        a=rtpmap:111 opus/48000/2\r\na=rtpmap:63 red/48000/2\r\na=fmtp:63 111/111\r\n\
        m=audio 9 UDP/TLS/RTP/SAVPF 111 63 9 0 8\r\na=mid:1\r\na=sendonly\r\n\
        a=rtpmap:111 opus/48000/2\r\na=rtcp-fb:111 transport-cc\r\n\
        a=fmtp:111 minptime=10;useinbandfec=1\r\na=rtpmap:63 red/48000/2\r\n\
        a=fmtp:63 111/111\r\na=rtpmap:9 G722/8000\r\n\
        m=video 9 UDP/TLS/RTP/SAVPF 96 63\r\na=mid:2\r\na=sendonly\r\na=rtpmap:63 red/90000\r\n";

    #[test]
    fn red_leaves_the_audio_sections_that_send() {
        let sdp = without_red(OFFER).unwrap();
        let sections: Vec<&str> = sdp.split("m=").collect();
        // The receiving section and the video section keep theirs.
        assert!(sections[1].contains("a=rtpmap:63 red/48000/2"));
        assert!(sections[3].contains("a=rtpmap:63 red/90000"));
        assert_eq!(
            sections[2],
            "audio 9 UDP/TLS/RTP/SAVPF 111 9 0 8\r\na=mid:1\r\na=sendonly\r\n\
             a=rtpmap:111 opus/48000/2\r\na=rtcp-fb:111 transport-cc\r\n\
             a=fmtp:111 minptime=10;useinbandfec=1\r\na=rtpmap:9 G722/8000\r\n"
        );
        // Nothing to do the second time.
        assert_eq!(without_red(&sdp), None);
    }

    #[test]
    #[allow(deprecated)]
    fn the_track_request_is_gos() {
        use proto::signal_request::Message as M;
        let request = |message| {
            proto::SignalRequest {
                message: Some(message),
            }
            .encode_to_vec()
        };
        let audio = proto::AddTrackRequest {
            cid: "c".into(),
            name: "music".into(),
            r#type: proto::TrackType::Audio as i32,
            source: proto::TrackSource::Microphone as i32,
            disable_dtx: true,
            disable_red: true,
            encryption: proto::encryption::Type::Gcm as i32,
            ..Default::default()
        };
        let sent =
            proto::SignalRequest::decode(outgoing(request(M::AddTrack(audio.clone()))).as_slice());
        let Some(M::AddTrack(sent)) = sent.unwrap().message else {
            panic!("not an AddTrackRequest");
        };
        assert_eq!(
            sent,
            proto::AddTrackRequest {
                stereo: true,
                disable_red: false,
                ..audio.clone()
            }
        );

        // Other requests and other tracks pass as they are.
        let video = request(M::AddTrack(proto::AddTrackRequest {
            r#type: proto::TrackType::Video as i32,
            ..audio
        }));
        assert_eq!(outgoing(video.clone()), video);
        let leave = request(M::Leave(proto::LeaveRequest::default()));
        assert_eq!(outgoing(leave.clone()), leave);
        assert_eq!(outgoing(vec![0xff, 0xff]), vec![0xff, 0xff]);
    }
}
