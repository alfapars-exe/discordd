//! The bot's signalling, as Go's bot sends it.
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
//! This one hands every connection to the SDK's own client and changes
//! what goes out:
//! - an `AddTrackRequest` for an audio track gets `stereo = true` and
//!   `disable_red = false` (Go's request);
//! - an SDP offer loses RED from the audio sections it sends on. With
//!   `disable_red = false` the server would otherwise ask for RED, and
//!   libwebrtc encrypts a frame after it has wrapped it in RED, which the
//!   server cannot read. Without RED in the offer the bot sends plain Opus,
//!   as Go's bot does;
//! - the same sections lose the `ssrc-audio-level` header extension.
//!   libwebrtc measures the level of what it encodes and writes it into
//!   every packet, and the server makes a participant whose packets carry a
//!   level above its threshold an active speaker. Go's bot never writes a
//!   level (`WriteSample(sample, nil)`, localtrack.go: the extension is set
//!   only for `opts.AudioLevel`), so its bot is never a speaker. An
//!   extension the offer does not name is not in the answer, and libwebrtc
//!   sends only what was negotiated.
//!
//! Everything else, and every frame from the server, passes untouched.
//!
//! The wrapper also tells the media layer two things the SDK does not
//! ([`Link`]): when the Leave request of a bot has been written, which is
//! the moment Go's `Room.Disconnect` returns, and how to end a join that
//! ran out of time the way Go's SDK does (a Leave, then the socket closes).

use livekit_net::{Header, TransportError, WsClient, WsConnectResult, WsConnection};
use livekit_protocol as proto;
use prost::Message;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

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

/// The signalling connection of one bot, found by the access token the SDK
/// presents when it opens the socket (each join signs its own token).
pub struct Link {
    token: String,
    /// The server has answered on the socket: the join response arrived.
    answered: AtomicBool,
    /// The SDK's Leave request went out (or its write failed).
    left: tokio::sync::watch::Sender<bool>,
    /// The socket that is open for this token now.
    open: Mutex<Weak<dyn WsConnection>>,
}

fn links() -> &'static Mutex<HashMap<String, Weak<Link>>> {
    static LINKS: OnceLock<Mutex<HashMap<String, Weak<Link>>>> = OnceLock::new();
    LINKS.get_or_init(Default::default)
}

/// Registers the token of a join that is about to start.
pub fn link(token: &str) -> Arc<Link> {
    let never: Weak<dyn WsConnection> = Weak::<Connection>::new();
    let link = Arc::new(Link {
        token: token.to_string(),
        answered: AtomicBool::new(false),
        left: tokio::sync::watch::Sender::new(false),
        open: Mutex::new(never),
    });
    links()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(token.to_string(), Arc::downgrade(&link));
    link
}

fn link_of(headers: &[Header]) -> Option<Arc<Link>> {
    let token = headers.iter().find_map(|h| {
        h.name
            .eq_ignore_ascii_case("authorization")
            .then(|| h.value.strip_prefix("Bearer "))
            .flatten()
    })?;
    links()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(token)?
        .upgrade()
}

impl Drop for Link {
    fn drop(&mut self) {
        let mut links = links().lock().unwrap_or_else(|e| e.into_inner());
        if links
            .get(&self.token)
            .is_some_and(|l| l.strong_count() == 0)
        {
            links.remove(&self.token);
        }
    }
}

impl Link {
    /// Whether the signalling got as far as the server's join response.
    /// lksdk's join has two halves under one deadline: the signal join,
    /// then the wait for the transports.
    pub fn answered(&self) -> bool {
        self.answered.load(Ordering::SeqCst)
    }

    /// Resolves once the SDK's Leave request has been written to the
    /// socket: where lksdk's `Room.Disconnect` returns (SendLeave is a
    /// synchronous write; the transports close behind it).
    pub async fn left(&self) {
        let mut rx = self.left.subscribe();
        let _ = rx.wait_for(|sent| *sent).await;
    }

    /// RTCEngine.cleanupConnection for a join that ran out of time: a Leave
    /// with no reason, then the socket closes. The SDK's own join then
    /// fails on the closed socket and unwinds by itself.
    pub async fn abandon(&self) {
        let open = self
            .open
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .upgrade();
        let Some(connection) = open else { return };
        let leave = proto::SignalRequest {
            message: Some(proto::signal_request::Message::Leave(proto::LeaveRequest {
                reason: proto::DisconnectReason::UnknownReason as i32,
                action: proto::leave_request::Action::Disconnect as i32,
                ..Default::default()
            })),
        };
        let _ = connection.send(leave.encode_to_vec()).await;
        connection.close().await;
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
        let link = link_of(&headers);
        let inner = self
            .inner
            .connect(url, headers, timeout_ms)
            .await?
            .connection;
        if let Some(link) = &link {
            *link.open.lock().unwrap_or_else(|e| e.into_inner()) = Arc::downgrade(&inner);
            // A new socket (the SDK reconnecting in full): a Leave written
            // on the one before is not this session's.
            link.left.send_replace(false);
        }
        Ok(WsConnectResult {
            connection: Arc::new(Connection { inner, link }),
        })
    }
}

struct Connection {
    inner: Arc<dyn WsConnection>,
    link: Option<Arc<Link>>,
}

#[async_trait::async_trait]
impl WsConnection for Connection {
    async fn send(&self, frame: Vec<u8>) -> Result<(), TransportError> {
        let (frame, leave) = outgoing(frame);
        let sent = self.inner.send(frame).await;
        if let (true, Some(link)) = (leave, &self.link) {
            link.left.send_replace(true);
        }
        sent
    }

    async fn recv(&self) -> Result<Option<Vec<u8>>, TransportError> {
        let frame = self.inner.recv().await;
        if let (Ok(Some(bytes)), Some(link)) = (&frame, &self.link)
            && !link.answered()
            && is_join_response(bytes)
        {
            link.answered.store(true, Ordering::SeqCst);
        }
        frame
    }

    async fn close(&self) {
        self.inner.close().await
    }
}

/// Whether a frame from the server is the join response: where lksdk's
/// signal join returns (a Leave or an error in its place fails the join).
fn is_join_response(frame: &[u8]) -> bool {
    matches!(
        proto::SignalResponse::decode(frame),
        Ok(proto::SignalResponse {
            message: Some(proto::signal_response::Message::Join(_))
        })
    )
}

/// One frame from the SDK to the server, a `SignalRequest`: the frame to
/// send, and whether it is the Leave request.
// `stereo` is the field Go's SDK sets; the server derives the track's
// audio features from it.
#[allow(deprecated)]
fn outgoing(frame: Vec<u8>) -> (Vec<u8>, bool) {
    use proto::signal_request::Message as M;
    let Ok(mut request) = proto::SignalRequest::decode(frame.as_slice()) else {
        return (frame, false);
    };
    match &mut request.message {
        Some(M::AddTrack(track)) if track.r#type == proto::TrackType::Audio as i32 => {
            track.stereo = true;
            track.disable_red = false;
        }
        Some(M::Offer(offer)) => match offer_like_gos(&offer.sdp) {
            Some(sdp) => offer.sdp = sdp,
            None => return (frame, false),
        },
        Some(M::Leave(_)) => return (frame, true),
        _ => return (frame, false),
    }
    (request.encode_to_vec(), false)
}

/// The offer without RED and without the audio level extension in the
/// audio sections that send, or `None` when there is nothing to take out.
fn offer_like_gos(sdp: &str) -> Option<String> {
    let mut out = String::with_capacity(sdp.len());
    let mut changed = false;
    let mut rest = sdp;
    // The session part, then one section per `m=` line.
    while !rest.is_empty() {
        let end = section_end(rest);
        let (section, tail) = rest.split_at(end);
        match sending_audio_like_gos(section) {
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

/// RFC 6464, the header extension that carries a packet's audio level.
const AUDIO_LEVEL: &str = "urn:ietf:params:rtp-hdrext:ssrc-audio-level";

/// `a=extmap:1 <uri>`, also with a direction (`a=extmap:1/sendonly <uri>`)
/// or attributes after the URI.
fn is_audio_level(line: &str) -> bool {
    line.strip_prefix("a=extmap:")
        .and_then(|rest| rest.split(' ').nth(1))
        .is_some_and(|uri| uri == AUDIO_LEVEL)
}

fn sending_audio_like_gos(section: &str) -> Option<String> {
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
    let level = lines.iter().any(|l| is_audio_level(l.trim_end()));
    if red.is_empty() && !level {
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
        if !of_red && !is_audio_level(text) {
            out.push_str(line);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEVEL: &str = "a=extmap:1 urn:ietf:params:rtp-hdrext:ssrc-audio-level\r\n";
    const TIME: &str = "a=extmap:2 http://www.webrtc.org/experiments/rtp-hdrext/abs-send-time\r\n";

    fn offer() -> String {
        format!(
            "v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\n\
             m=audio 9 UDP/TLS/RTP/SAVPF 111 63 9 0 8\r\na=mid:0\r\n{LEVEL}a=recvonly\r\n\
             a=rtpmap:111 opus/48000/2\r\na=rtpmap:63 red/48000/2\r\na=fmtp:63 111/111\r\n\
             m=audio 9 UDP/TLS/RTP/SAVPF 111 63 9 0 8\r\na=mid:1\r\n{LEVEL}{TIME}a=sendonly\r\n\
             a=rtpmap:111 opus/48000/2\r\na=rtcp-fb:111 transport-cc\r\n\
             a=fmtp:111 minptime=10;useinbandfec=1\r\na=rtpmap:63 red/48000/2\r\n\
             a=fmtp:63 111/111\r\na=rtpmap:9 G722/8000\r\n\
             m=video 9 UDP/TLS/RTP/SAVPF 96 63\r\na=mid:2\r\n{LEVEL}a=sendonly\r\na=rtpmap:63 red/90000\r\n"
        )
    }

    #[test]
    fn red_and_the_audio_level_leave_the_audio_sections_that_send() {
        let sdp = offer_like_gos(&offer()).unwrap();
        let sections: Vec<&str> = sdp.split("m=").collect();
        // The receiving section and the video section keep theirs.
        assert!(sections[1].contains("a=rtpmap:63 red/48000/2"));
        assert!(sections[1].contains(LEVEL));
        assert!(sections[3].contains("a=rtpmap:63 red/90000"));
        assert!(sections[3].contains(LEVEL));
        assert_eq!(
            sections[2],
            format!(
                "audio 9 UDP/TLS/RTP/SAVPF 111 9 0 8\r\na=mid:1\r\n{TIME}a=sendonly\r\n\
                 a=rtpmap:111 opus/48000/2\r\na=rtcp-fb:111 transport-cc\r\n\
                 a=fmtp:111 minptime=10;useinbandfec=1\r\na=rtpmap:9 G722/8000\r\n"
            )
        );
        // Nothing to do the second time.
        assert_eq!(offer_like_gos(&sdp), None);
    }

    /// Each of the two is taken out when the other is not there, and the
    /// extension is found in every form the line can have.
    #[test]
    fn the_audio_level_goes_without_red_too() {
        for line in [
            "a=extmap:1 urn:ietf:params:rtp-hdrext:ssrc-audio-level",
            "a=extmap:14/sendonly urn:ietf:params:rtp-hdrext:ssrc-audio-level",
            "a=extmap:1 urn:ietf:params:rtp-hdrext:ssrc-audio-level vad=on",
        ] {
            let sdp = format!(
                "v=0\nm=audio 9 UDP/TLS/RTP/SAVPF 111\na=mid:0\n{line}\na=sendrecv\na=rtpmap:111 opus/48000/2\n"
            );
            assert_eq!(
                offer_like_gos(&sdp).as_deref(),
                Some(
                    "v=0\nm=audio 9 UDP/TLS/RTP/SAVPF 111\na=mid:0\na=sendrecv\na=rtpmap:111 opus/48000/2\n"
                ),
                "{line}"
            );
        }
        // Another extension, and the level in a section that only receives.
        for sdp in [
            "v=0\nm=audio 9 UDP/TLS/RTP/SAVPF 111\na=extmap:1 urn:ietf:params:rtp-hdrext:sdes:mid\na=sendonly\n",
            "v=0\nm=audio 9 UDP/TLS/RTP/SAVPF 111\na=extmap:1 urn:ietf:params:rtp-hdrext:ssrc-audio-level\na=recvonly\n",
        ] {
            assert_eq!(offer_like_gos(sdp), None, "{sdp}");
        }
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
        let (sent, leave) = outgoing(request(M::AddTrack(audio.clone())));
        assert!(!leave);
        let Some(M::AddTrack(sent)) = proto::SignalRequest::decode(sent.as_slice())
            .unwrap()
            .message
        else {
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
        assert_eq!(outgoing(video.clone()), (video, false));
        assert_eq!(outgoing(vec![0xff, 0xff]), (vec![0xff, 0xff], false));
        // The Leave passes as it is, and is reported.
        let leave = request(M::Leave(proto::LeaveRequest::default()));
        assert_eq!(outgoing(leave.clone()), (leave, true));
    }

    struct Recorder(Mutex<Vec<String>>);

    #[async_trait::async_trait]
    impl WsConnection for Recorder {
        async fn send(&self, frame: Vec<u8>) -> Result<(), TransportError> {
            use proto::signal_request::Message as M;
            let what = match proto::SignalRequest::decode(frame.as_slice())
                .unwrap()
                .message
            {
                Some(M::Leave(l)) => format!("leave reason={} action={}", l.reason, l.action),
                _ => "other".to_string(),
            };
            self.0.lock().unwrap().push(what);
            Ok(())
        }
        async fn recv(&self) -> Result<Option<Vec<u8>>, TransportError> {
            let join = proto::SignalResponse {
                message: Some(proto::signal_response::Message::Join(
                    proto::JoinResponse::default(),
                )),
            };
            Ok(Some(join.encode_to_vec()))
        }
        async fn close(&self) {
            self.0.lock().unwrap().push("close".to_string());
        }
    }

    struct Dialer(Arc<Recorder>);

    #[async_trait::async_trait]
    impl WsClient for Dialer {
        async fn connect(
            &self,
            _url: String,
            _headers: Vec<Header>,
            _timeout_ms: u64,
        ) -> Result<WsConnectResult, TransportError> {
            Ok(WsConnectResult {
                connection: self.0.clone(),
            })
        }
    }

    async fn dial(signal: &Signal, token: &str) -> Arc<dyn WsConnection> {
        let headers = vec![Header {
            name: "Authorization".into(),
            value: format!("Bearer {token}"),
        }];
        signal
            .connect("ws://x/rtc".into(), headers, 1000)
            .await
            .unwrap_or_else(|_| panic!("connect"))
            .connection
    }

    /// The Leave the SDK writes releases whoever waits for the bot to have
    /// left; nothing else does, and another bot's Leave does not.
    #[tokio::test]
    async fn a_link_reports_its_own_leave() {
        use proto::signal_request::Message as M;
        let socket = Arc::new(Recorder(Mutex::new(Vec::new())));
        let signal = Signal {
            inner: Arc::new(Dialer(socket.clone())),
        };
        let (mine, other) = (link("token-a"), link("token-b"));
        let (conn_a, conn_b) = (
            dial(&signal, "token-a").await,
            dial(&signal, "token-b").await,
        );
        let frame = |m| proto::SignalRequest { message: Some(m) }.encode_to_vec();
        conn_a
            .send(frame(M::Ping(1)))
            .await
            .unwrap_or_else(|_| panic!("send"));
        conn_b
            .send(frame(M::Leave(proto::LeaveRequest::default())))
            .await
            .unwrap_or_else(|_| panic!("send"));
        // The server's first message is the join response.
        assert!(!mine.answered());
        assert!(matches!(conn_a.recv().await, Ok(Some(_))));
        assert!(mine.answered() && !other.answered());
        let wait = std::time::Duration::from_millis(50);
        assert!(tokio::time::timeout(wait, mine.left()).await.is_err());
        assert!(tokio::time::timeout(wait, other.left()).await.is_ok());
        conn_a
            .send(frame(M::Leave(proto::LeaveRequest::default())))
            .await
            .unwrap_or_else(|_| panic!("send"));
        assert!(tokio::time::timeout(wait, mine.left()).await.is_ok());
        // The SDK reconnects in full: the Leave of the old socket is not
        // the new session's.
        let again = dial(&signal, "token-a").await;
        assert!(tokio::time::timeout(wait, mine.left()).await.is_err());
        drop(again);

        // A link leaves the registry with its last holder (the room and
        // the connection).
        drop((mine, other));
        assert!(
            link_of(&[Header {
                name: "authorization".into(),
                value: "Bearer token-a".into(),
            }])
            .is_some()
        );
        drop((conn_a, conn_b));
        assert!(
            link_of(&[Header {
                name: "authorization".into(),
                value: "Bearer token-a".into(),
            }])
            .is_none()
        );
    }

    /// Only the join response counts: a Leave in its place (the server
    /// refused the participant) or anything else does not.
    #[test]
    fn only_the_join_response_answers_the_join() {
        use proto::signal_response::Message as R;
        let frame = |m| proto::SignalResponse { message: Some(m) }.encode_to_vec();
        assert!(is_join_response(&frame(R::Join(
            proto::JoinResponse::default()
        ))));
        assert!(!is_join_response(&frame(R::Leave(
            proto::LeaveRequest::default()
        ))));
        assert!(!is_join_response(&frame(R::Pong(1))));
        assert!(!is_join_response(&[0xff, 0xff]));
        assert!(!is_join_response(&[]));
    }

    /// A join that ran out of time ends as Go's cleanupConnection does: a
    /// Leave with no reason, then the socket is closed.
    #[tokio::test]
    async fn abandon_leaves_and_closes() {
        let socket = Arc::new(Recorder(Mutex::new(Vec::new())));
        let signal = Signal {
            inner: Arc::new(Dialer(socket.clone())),
        };
        let link = link("token-c");
        // Nothing is open yet: nothing to do.
        link.abandon().await;
        assert!(socket.0.lock().unwrap().is_empty());
        let _conn = dial(&signal, "token-c").await;
        link.abandon().await;
        assert_eq!(
            *socket.0.lock().unwrap(),
            vec!["leave reason=0 action=0".to_string(), "close".to_string()]
        );
    }
}
