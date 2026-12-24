//! One peer connection as server-sdk-go's `PCTransport` makes and drives
//! it (plan-v2 §7; Go: server-sdk-go v2.19.0 transport.go), on webrtc-rs.
//!
//! - MediaEngine (transport.go:148-217): pion's default codecs with pion's
//!   payload types (webrtc-rs' own defaults number the video codecs
//!   otherwise), the header extensions in Go's order (their ids follow
//!   it), and the feedback Go registers.
//! - SettingEngine (transport.go:218-235): the two SRTP profiles with the
//!   DTLS server's own order winning, as pion's findMatchingSRTPProfile;
//!   100 ms DTLS flights without a limit on their number; ICE timeouts
//!   10 s / 5 s / 2 s; `turns:` with the system roots and no ALPN.
//! - Interceptors (transport.go:94-145): NACK, receiver and sender
//!   reports, transport-cc feedback, RTTFromXR ([`super::xr`]). Not here:
//!   LimitSize (the pump checks the size, pump.rs) and the RTT interceptor
//!   (it writes nothing; NACK round trips are webrtc-rs' own).
//! - ICE: UDP on every interface, as pion's default network types UDP4 and
//!   UDP6 (webrtc networktype.go:12-19). **No ICE-TCP**: pion dials a
//!   remote passive candidate only when a TCP network type is configured
//!   (ice agent.go:1314-1322), and the SDK configures none, so neither
//!   `with_tcp_addrs` nor a TCP mux is set. TURN over TCP and TLS is the
//!   relay's transport and does not depend on it.
//! - The offer rules (transport.go:263-503): the trailing 20 ms debounce,
//!   the offer put off while one is outstanding, ICE restarts put off
//!   while gathering, candidates kept until a remote description is set.
//!
//! webrtc-rs runs the handler on the connection's driver task, so nothing
//! here waits on the connection or the network in a callback: candidates
//! and states go to [`PcEvents`], which must return at once.
//!
//! Vectors: the `neg` and `sdp` lines of tests/lk_engine_go_vectors.txt.

use super::logs;
use super::proto::CandidateInit;
use super::unread::Unread;
use super::xr::{OnRtt, RttFromXr};
use futures_util::future::BoxFuture;
use rtc::dtls::cipher_suite::CipherSuiteId;
use rtc::dtls::config::SrtpProfileSelection;
use rtc::interceptor::{Slot, TwccReceiverBuilder};
use rtc::peer_connection::configuration::RTCOfferOptions;
use rtc::peer_connection::configuration::setting_engine::SctpMaxMessageSize;
use rtc::rtp_transceiver::rtp_sender::{
    RTCPFeedback, RTCRtpCodec, RTCRtpCodecParameters, RTCRtpHeaderExtensionCapability, RtpCodecKind,
};
use std::sync::{Arc, Mutex as StdMutex, OnceLock, Weak};
use std::time::Duration;
use tokio::sync::Mutex;
use webrtc::data_channel::{DataChannel, RTCDataChannelState};
use webrtc::media_stream::track_local::TrackLocal;
use webrtc::media_stream::track_remote::TrackRemote;
use webrtc::peer_connection::{
    MediaEngine, PeerConnection, PeerConnectionBuilder, PeerConnectionEventHandler,
    RTCConfiguration, RTCIceCandidateInit, RTCIceConnectionState, RTCIceGatheringState,
    RTCIceProtocol, RTCPeerConnectionIceEvent, RTCPeerConnectionState, RTCSdpType,
    RTCSessionDescription, RTCStatsReportEntry, Registry, SettingEngine, SettingEngineBuilder,
    SrtpProtectionProfile, StatsSelector, configure_nack, configure_rtcp_reports,
};
use webrtc::rtp_transceiver::RtpSender;

/// negotiationFrequency (transport.go:43).
pub const NEGOTIATION_FREQUENCY: Duration = Duration::from_millis(20);
/// dtlsRetransmissionInterval (transport.go:45).
pub const DTLS_RETRANSMISSION_INTERVAL: Duration = Duration::from_millis(100);
const ICE_DISCONNECTED_TIMEOUT: Duration = Duration::from_secs(10);
const ICE_FAILED_TIMEOUT: Duration = Duration::from_secs(5);
const ICE_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(2);

/// ErrAborted (errors.go): an offer asked of a closed transport.
pub const ERR_ABORTED: &str = "operation was aborted";

pub const ABS_CAPTURE_TIME_URI: &str =
    "http://www.webrtc.org/experiments/rtp-hdrext/abs-capture-time";

/// What a peer connection tells its owner. Called on the driver task: it
/// must return at once and never wait on the connection.
pub trait PcEvents: Send + Sync + 'static {
    /// OnICECandidate with a candidate (the end of candidates is not
    /// reported: the SDK does not send it, engine.go:481-485).
    fn on_candidate(&self, init: CandidateInit);
    fn on_ice_state(&self, state: RTCIceConnectionState);
    fn on_connection_state(&self, _state: RTCPeerConnectionState) {}
    /// An ICE restart of ours is about to take the selected pair away
    /// (`path` false), or could not be made (`path`: whether the old pair is
    /// still there). webrtc-rs applies the restart inside
    /// SetLocalDescription, but reports the state only when its driver task
    /// runs next; until then a packet is taken and dropped.
    fn on_ice_restart(&self, _path: bool) {}
    fn on_track(&self, _track: Arc<dyn TrackRemote>) {}
    fn on_data_channel(&self, _dc: Arc<dyn DataChannel>) {}
}

/// connParams.Interceptors (transport.go:178-192), the place where a caller
/// of the Go SDK adds its own interceptors to the default ones: used by the
/// live tests to watch RTCP, `None` in production.
pub type RegistryHook = Arc<dyn Fn(Registry) -> Registry + Send + Sync>;

pub struct PcParams {
    pub configuration: RTCConfiguration,
    /// PCTransportParams.OnRTTUpdate/IsSender: what a DLRR round trip is
    /// given to (a no-op on the publisher, engine-side on the subscriber).
    pub on_rtt: OnRtt,
    pub extra_interceptors: Option<RegistryHook>,
    /// The signal target, for the log.
    pub transport: &'static str,
    pub events: Arc<dyn PcEvents>,
}

// ------------------------------------------------------------ MediaEngine

fn feedback(typ: &str, parameter: &str) -> RTCPFeedback {
    RTCPFeedback {
        typ: typ.to_string(),
        parameter: parameter.to_string(),
    }
}

fn codec(
    mime: &str,
    clock_rate: u32,
    channels: u16,
    fmtp: &str,
    payload_type: u8,
    fb: Vec<RTCPFeedback>,
) -> RTCRtpCodecParameters {
    RTCRtpCodecParameters {
        rtp_codec: RTCRtpCodec {
            mime_type: mime.to_string(),
            clock_rate,
            channels,
            sdp_fmtp_line: fmtp.to_string(),
            rtcp_feedback: fb,
        },
        payload_type,
    }
}

/// The audio half of pion's RegisterDefaultCodecs, Opus first.
fn pion_audio_codecs() -> Vec<RTCRtpCodecParameters> {
    vec![
        codec(
            "audio/opus",
            48000,
            2,
            "minptime=10;useinbandfec=1",
            111,
            Vec::new(),
        ),
        codec("audio/G722", 8000, 0, "", 9, Vec::new()),
        codec("audio/PCMU", 8000, 0, "", 0, Vec::new()),
        codec("audio/PCMA", 8000, 0, "", 8, Vec::new()),
    ]
}

/// pion's RegisterDefaultCodecs (webrtc v4.2.26 mediaengine.go).
fn register_pion_codecs(me: &mut MediaEngine) -> Result<(), String> {
    let e = |e: rtc::shared::error::Error| e.to_string();
    for c in pion_audio_codecs() {
        me.register_codec(c, RtpCodecKind::Audio).map_err(e)?;
    }
    let h264 = |mode: u8, profile: &str| {
        format!("level-asymmetry-allowed=1;packetization-mode={mode};profile-level-id={profile}")
    };
    // (codec, fmtp, payload type, its RTX payload type), in pion's order.
    let video: [(&str, String, u8, u8); 12] = [
        ("video/VP8", String::new(), 96, 97),
        ("video/H264", h264(1, "42001f"), 102, 103),
        ("video/H264", h264(0, "42001f"), 104, 105),
        ("video/H264", h264(1, "42e01f"), 106, 107),
        ("video/H264", h264(0, "42e01f"), 108, 109),
        ("video/H264", h264(1, "4d001f"), 127, 125),
        ("video/H264", h264(0, "4d001f"), 39, 40),
        ("video/H265", String::new(), 116, 117),
        ("video/AV1", String::new(), 45, 46),
        ("video/VP9", "profile-id=0".into(), 98, 99),
        ("video/VP9", "profile-id=2".into(), 100, 101),
        ("video/H264", h264(1, "64001f"), 112, 113),
    ];
    for (mime, fmtp, pt, rtx) in video {
        let fb = vec![
            feedback("goog-remb", ""),
            feedback("ccm", "fir"),
            feedback("nack", ""),
            feedback("nack", "pli"),
        ];
        me.register_codec(codec(mime, 90000, 0, &fmtp, pt, fb), RtpCodecKind::Video)
            .map_err(e)?;
        let apt = format!("apt={pt}");
        me.register_codec(
            codec("video/rtx", 90000, 0, &apt, rtx, Vec::new()),
            RtpCodecKind::Video,
        )
        .map_err(e)?;
    }
    Ok(())
}

/// The media engine and the interceptor chain of NewPCTransport
/// (transport.go:148-217, 94-145).
fn media_and_interceptors(
    on_rtt: OnRtt,
    extra: Option<&RegistryHook>,
) -> Result<(MediaEngine, Registry), String> {
    use RtpCodecKind::{Audio, Video};
    use rtc::sdp::extmap;
    let mut me = MediaEngine::default();
    register_pion_codecs(&mut me)?;
    fn ext(me: &mut MediaEngine, uri: &str, kind: RtpCodecKind) -> Result<(), String> {
        let uri = uri.to_string();
        me.register_header_extension(RTCRtpHeaderExtensionCapability { uri }, kind, None)
            .map_err(|e| e.to_string())
    }
    ext(&mut me, extmap::AUDIO_LEVEL_URI, Audio)?;
    ext(&mut me, extmap::SDES_MID_URI, Video)?;
    ext(&mut me, extmap::SDES_RTP_STREAM_ID_URI, Video)?;
    ext(&mut me, ABS_CAPTURE_TIME_URI, Audio)?;
    ext(&mut me, ABS_CAPTURE_TIME_URI, Video)?;

    // configure_nack registers nack and nack pli for video, as
    // transport.go:194-195 does.
    let mut registry = configure_nack(Registry::new(), &mut me);
    registry = configure_rtcp_reports(registry);
    // pion's twcc.SenderInterceptor *sends feedback* about what is
    // received; webrtc-rs calls that the receiver. The one that numbers
    // outgoing packets is in neither stack's chain here.
    registry = registry.with(Slot::TwccReceiver, TwccReceiverBuilder::new().build());
    // Nobody reads the bot's subscriptions; the counts of all of the above
    // follow what is read.
    registry = registry.with(Unread::slot(), Unread::default());
    registry = registry.with(RttFromXr::slot(), RttFromXr::new(on_rtt));
    if let Some(hook) = extra {
        registry = hook(registry);
    }

    me.register_feedback(feedback("transport-cc", ""), Video);
    ext(&mut me, extmap::TRANSPORT_CC_URI, Video)?;
    me.register_feedback(feedback("transport-cc", ""), Audio);
    ext(&mut me, extmap::TRANSPORT_CC_URI, Audio)?;
    Ok((me, registry))
}

// ---------------------------------------------------------- SettingEngine

/// pion's `turns:` client: tls.Config{ServerName: host}, so the system
/// roots and no ALPN (ice gather.go:1188-1210). ring is the provider the
/// server already links.
#[allow(deprecated)]
fn turn_tls() -> Result<webrtc::peer_connection::turn_tls::TurnTlsConfig, String> {
    use webrtc::peer_connection::turn_tls::{TurnTlsConfig, TurnTlsTrust};
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    TurnTlsConfig::with_crypto_provider(
        TurnTlsTrust::Roots(crate::gohttp::roots::system()),
        provider,
    )
    .map_err(|e| e.to_string())
}

fn setting_engine() -> SettingEngine {
    let mut b = SettingEngineBuilder::new()
        .with_srtp_protection_profiles(vec![
            SrtpProtectionProfile::Srtp_Aead_Aes_128_Gcm,
            SrtpProtectionProfile::Srtp_Aes128_Cm_Hmac_Sha1_80,
        ])
        .with_srtp_profile_selection(SrtpProfileSelection::ServerPreference)
        // pion's defaultCipherSuites in its order (dtls v3.1.15
        // cipher_suite.go:214-225), as far as rtc-dtls has them: c02c and
        // c030, its last two, are missing.
        .with_dtls_cipher_suites(vec![
            CipherSuiteId::Tls_Ecdhe_Ecdsa_With_Aes_128_Gcm_Sha256,
            CipherSuiteId::Tls_Ecdhe_Rsa_With_Aes_128_Gcm_Sha256,
            CipherSuiteId::Tls_Ecdhe_Ecdsa_With_ChaCha20_Poly1305_Sha256,
            CipherSuiteId::Tls_Ecdhe_Rsa_With_ChaCha20_Poly1305_Sha256,
            CipherSuiteId::Tls_Ecdhe_Ecdsa_With_Aes_256_Cbc_Sha,
            CipherSuiteId::Tls_Ecdhe_Rsa_With_Aes_256_Cbc_Sha,
        ])
        .with_dtls_flight_interval(DTLS_RETRANSMISSION_INTERVAL)
        // rtc-dtls gives the handshake up after 7 repeats; pion's
        // handshaker repeats for as long as the transport lives.
        .with_dtls_maximum_retransmit_number(usize::MAX)
        .with_ice_timeouts(
            Some(ICE_DISCONNECTED_TIMEOUT),
            Some(ICE_FAILED_TIMEOUT),
            Some(ICE_KEEPALIVE_INTERVAL),
        )
        // The largest webrtc-rs advertises; pion says 1073741823.
        .with_sctp_max_message_size(SctpMaxMessageSize::Bounded(262_144))
        // pion's Restart drops the old local candidates and gathers anew.
        .with_discard_local_candidates_during_ice_restart(true);
    match turn_tls() {
        Ok(c) => b = b.with_turn_tls(c),
        // No system roots: only a turns: server is lost, as pion's TLS
        // dial would fail.
        Err(e) => crate::logx::Rec::warn("service.musicbot", "turns: is unavailable")
            .err("err", &e)
            .log(),
    }
    b.build()
}

// ------------------------------------------------------------ the handler

/// What the callbacks and the transport share.
struct Shared {
    target: &'static str,
    events: Arc<dyn PcEvents>,
    ice: StdMutex<RTCIceConnectionState>,
    /// ICEGatheringState() == Gathering: set when a local description
    /// brings new ICE credentials, cleared by the Complete event.
    gathering: StdMutex<bool>,
    /// The mid and index candidates are sent with: the bundle's first
    /// section of the last local description
    /// (webrtc peerconnection.go:1212-1215).
    section: StdMutex<(String, u16)>,
    /// The local ufrag and how many ICE restarts preceded it: pion ends
    /// every candidate line with both (ice agent.go:1468-1484).
    generation: StdMutex<(String, u64)>,
    transport: OnceLock<Weak<PcTransport>>,
}

fn lock<T>(m: &StdMutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

struct Handler(Arc<Shared>);

#[async_trait::async_trait]
impl PeerConnectionEventHandler for Handler {
    async fn on_ice_candidate(&self, event: RTCPeerConnectionIceEvent) {
        // pion with its default network types has no TCP candidates.
        if event.candidate.protocol == RTCIceProtocol::Tcp {
            return;
        }
        // Without an interface of a family webrtc-rs offers the socket's
        // own `::` or `0.0.0.0`; pion offers an interface's address or none.
        let addr = event.candidate.address.parse::<std::net::IpAddr>();
        if addr.is_ok_and(|a| a.is_unspecified()) {
            return;
        }
        let Ok(init) = event.candidate.to_json() else {
            return;
        };
        let (mid, index) = lock(&self.0.section).clone();
        let line = init
            .candidate
            .strip_prefix("candidate:")
            .unwrap_or(&init.candidate);
        let (ufrag, generation) = lock(&self.0.generation).clone();
        let line = format!("{line} ufrag {ufrag} generation {generation}");
        self.0
            .events
            .on_candidate(CandidateInit::local(&line, &mid, index));
    }

    async fn on_ice_connection_state_change(&self, state: RTCIceConnectionState) {
        *lock(&self.0.ice) = state;
        self.0.events.on_ice_state(state);
    }

    async fn on_connection_state_change(&self, state: RTCPeerConnectionState) {
        self.0.events.on_connection_state(state);
    }

    async fn on_ice_gathering_state_change(&self, state: RTCIceGatheringState) {
        if state != RTCIceGatheringState::Complete {
            return;
        }
        *lock(&self.0.gathering) = false;
        if let Some(t) = self.0.transport.get().and_then(Weak::upgrade) {
            tokio::spawn(async move { t.after_gathering().await });
        }
    }

    async fn on_data_channel(&self, dc: Arc<dyn DataChannel>) {
        self.0.events.on_data_channel(dc);
    }

    async fn on_track(&self, track: Arc<dyn TrackRemote>) {
        self.0.events.on_track(track);
    }
}

// ------------------------------------------------------------ PCTransport

/// OnOffer: sends the offer; awaited under the transport's lock, as Go
/// calls it.
pub type OnOffer = Box<dyn Fn(RTCSessionDescription) -> BoxFuture<'static, ()> + Send + Sync>;
/// OnRemoteDescriptionSettled: the subscriber's answer; awaited after the
/// lock is released.
pub type OnSettled = Box<dyn Fn() -> BoxFuture<'static, Result<(), String>> + Send + Sync>;

#[derive(Default)]
struct Inner {
    pending_candidates: Vec<CandidateInit>,
    renegotiate: bool,
    current_offer_ice_credential: String,
    pending_restart_ice_offer: Option<RTCSessionDescription>,
    restart_after_gathering: bool,
    closed: bool,
    /// The local ICE username of the last local description.
    local_ufrag: String,
}

pub struct PcTransport {
    pc: Arc<dyn PeerConnection>,
    shared: Arc<Shared>,
    inner: Mutex<Inner>,
    /// The debounce's latest call; an older timer does nothing.
    negotiate_call: StdMutex<u64>,
    on_offer: OnceLock<OnOffer>,
    on_settled: OnceLock<OnSettled>,
}

/// The first value of an SDP attribute.
fn attribute<'a>(sdp: &'a str, name: &str) -> Option<&'a str> {
    sdp.lines()
        .find_map(|l| l.strip_prefix("a=")?.strip_prefix(name)?.strip_prefix(':'))
        .map(str::trim_end)
}

/// protocol sdp ExtractICECredential: the credentials of the session or of
/// the media sections, which have to agree.
fn ice_credential(sdp: &str) -> Result<String, String> {
    let all = |name: &str| -> Vec<&str> {
        sdp.lines()
            .filter_map(|l| l.strip_prefix("a=")?.strip_prefix(name)?.strip_prefix(':'))
            .map(str::trim_end)
            .collect()
    };
    let (ufrags, pwds) = (all("ice-ufrag"), all("ice-pwd"));
    let Some(ufrag) = ufrags.first() else {
        return Err("SetRemoteDescription called with no ice-ufrag".to_string());
    };
    if ufrags.iter().any(|u| u != ufrag) {
        return Err(
            "SetRemoteDescription called with multiple conflicting ice-ufrag values".to_string(),
        );
    }
    let Some(pwd) = pwds.first() else {
        return Err("SetRemoteDescription called with no ice-pwd".to_string());
    };
    if pwds.iter().any(|p| p != pwd) {
        return Err(
            "SetRemoteDescription called with multiple conflicting ice-pwd values".to_string(),
        );
    }
    Ok(format!("{ufrag}:{pwd}"))
}

/// selectCandidateMediaSection (webrtc sdp.go:1079-1104): the section named
/// first in the BUNDLE group, or the first one without a group.
fn candidate_section(sdp: &str) -> Option<(String, u16)> {
    let bundle = sdp
        .lines()
        .find_map(|l| l.strip_prefix("a=group:BUNDLE "))
        .and_then(|g| g.split_whitespace().next());
    let mut index: Option<u16> = None;
    for l in sdp.lines() {
        if l.starts_with("m=") {
            index = Some(index.map_or(0, |i| i + 1));
        } else if let (Some(i), Some(mid)) = (index, l.strip_prefix("a=mid:")) {
            let mid = mid.trim_end();
            if bundle.is_none_or(|b| b == mid) {
                return Some((mid.to_string(), i));
            }
        }
    }
    None
}

fn to_rtc(c: &CandidateInit) -> RTCIceCandidateInit {
    RTCIceCandidateInit {
        candidate: c.candidate.clone(),
        sdp_mid: c.sdp_mid.clone(),
        sdp_mline_index: c.sdp_mline_index,
        username_fragment: c.username_fragment.clone(),
        url: None,
    }
}

impl PcTransport {
    /// NewPCTransport (transport.go:147-254).
    pub async fn new(params: PcParams) -> Result<Arc<PcTransport>, String> {
        Self::with_engine(params, setting_engine()).await
    }

    async fn with_engine(
        params: PcParams,
        engine: SettingEngine,
    ) -> Result<Arc<PcTransport>, String> {
        let (me, registry) =
            media_and_interceptors(params.on_rtt, params.extra_interceptors.as_ref())?;
        let shared = Arc::new(Shared {
            target: params.transport,
            events: params.events,
            ice: StdMutex::new(RTCIceConnectionState::New),
            gathering: StdMutex::new(false),
            section: StdMutex::new((String::new(), 0)),
            generation: StdMutex::new((String::new(), 0)),
            transport: OnceLock::new(),
        });
        let pc = PeerConnectionBuilder::new()
            .with_configuration(params.configuration)
            .with_media_engine(me)
            .with_setting_engine(engine)
            .with_interceptor_registry(registry)
            .with_handler(Arc::new(Handler(shared.clone())))
            .with_udp_addrs(vec!["0.0.0.0:0", "[::]:0"])
            .build()
            .await
            .map_err(|e| e.to_string())?;
        let t = Arc::new(PcTransport {
            pc: Arc::new(pc),
            shared: shared.clone(),
            inner: Mutex::new(Inner::default()),
            negotiate_call: StdMutex::new(0),
            on_offer: OnceLock::new(),
            on_settled: OnceLock::new(),
        });
        let _ = shared.transport.set(Arc::downgrade(&t));
        Ok(t)
    }

    pub fn on_offer(&self, f: OnOffer) {
        let _ = self.on_offer.set(f);
    }

    pub fn on_remote_description_settled(&self, f: OnSettled) {
        let _ = self.on_settled.set(f);
    }

    /// PeerConnection(): the connection itself, for tracks and channels.
    pub fn pc(&self) -> &Arc<dyn PeerConnection> {
        &self.pc
    }

    /// IsConnected (transport.go:311-313): the ICE state, Connected only.
    pub fn is_connected(&self) -> bool {
        *lock(&self.shared.ice) == RTCIceConnectionState::Connected
    }

    /// Whether ICE has a selected pair, as last reported.
    fn has_path(&self) -> bool {
        matches!(
            *lock(&self.shared.ice),
            RTCIceConnectionState::Connected | RTCIceConnectionState::Completed
        )
    }

    fn is_gathering(&self) -> bool {
        *lock(&self.shared.gathering)
    }

    /// SignalingState() == have-local-offer.
    async fn have_local_offer(&self) -> bool {
        self.pc
            .pending_local_description()
            .await
            .is_some_and(|d| d.sdp_type == RTCSdpType::Offer)
    }

    /// SetLocalDescription, with the state pion keeps beside it.
    async fn set_local(&self, inner: &mut Inner, sd: RTCSessionDescription) -> Result<(), String> {
        if let Some(s) = candidate_section(&sd.sdp) {
            *lock(&self.shared.section) = s;
        }
        let ufrag = attribute(&sd.sdp, "ice-ufrag").unwrap_or("").to_string();
        // New credentials start a gathering; set before the call, whose
        // events may overtake its return.
        let gathers = ufrag != inner.local_ufrag;
        if gathers {
            *lock(&self.shared.gathering) = true;
            let mut g = lock(&self.shared.generation);
            let n = if g.0.is_empty() { 0 } else { g.1 + 1 };
            *g = (ufrag.clone(), n);
        }
        if let Err(e) = self.pc.set_local_description(sd).await {
            if gathers {
                *lock(&self.shared.gathering) = false;
            }
            return Err(e.to_string());
        }
        inner.local_ufrag = ufrag;
        Ok(())
    }

    /// Errorw of the transport's logger.
    fn log_error(&self, msg: &str, err: &str) {
        logs::error(msg, err, &[("transport", &logs::q(self.shared.target))]);
    }

    /// onICEGatheringStateChange, on Complete (transport.go:263-290).
    async fn after_gathering(self: Arc<Self>) {
        let mut inner = self.inner.lock().await;
        if inner.restart_after_gathering {
            drop(inner);
            if let Err(e) = self.create_and_send_offer(true).await {
                self.log_error("could not restart ICE", &e);
            }
        } else if let Some(offer) = inner.pending_restart_ice_offer.take() {
            drop(inner);
            if let Err(e) = self.set_remote_description(offer).await {
                self.log_error("could not accept remote restart ICE offer", &e);
            }
        }
    }

    /// AddICECandidate (transport.go:292-302): kept until a remote
    /// description is there.
    pub async fn add_ice_candidate(&self, c: CandidateInit) -> Result<(), String> {
        let mut inner = self.inner.lock().await;
        if self.pc.remote_description().await.is_none() {
            inner.pending_candidates.push(c);
            return Ok(());
        }
        self.pc
            .add_ice_candidate(to_rtc(&c))
            .await
            .map_err(|e| e.to_string())
    }

    /// SetRemoteDescription (transport.go:334-392).
    pub async fn set_remote_description(
        self: &Arc<Self>,
        sd: RTCSessionDescription,
    ) -> Result<(), String> {
        let mut inner = self.inner.lock().await;
        let mut credential = String::new();
        let mut restart = false;
        if sd.sdp_type == RTCSdpType::Offer {
            credential = ice_credential(&sd.sdp).inspect_err(|e| {
                self.log_error("check remote offer restart ICE failed", e);
            })?;
            restart = !inner.current_offer_ice_credential.is_empty()
                && inner.current_offer_ice_credential != credential;
        }
        if restart && self.is_gathering() {
            inner.pending_restart_ice_offer = Some(sd);
            return Ok(());
        }
        self.pc
            .set_remote_description(sd)
            .await
            .map_err(|e| e.to_string())?;
        if inner.current_offer_ice_credential.is_empty() || restart {
            inner.current_offer_ice_credential = credential;
        }
        for c in &inner.pending_candidates {
            self.pc
                .add_ice_candidate(to_rtc(c))
                .await
                .map_err(|e| e.to_string())?;
        }
        inner.pending_candidates.clear();
        if std::mem::take(&mut inner.renegotiate) {
            let t = self.clone();
            tokio::spawn(async move { t.create_and_send_offer(false).await });
        }
        drop(inner);
        match self.on_settled.get() {
            Some(f) => f().await,
            None => Ok(()),
        }
    }

    /// createSubscriberPCAnswerAndSend's two calls (engine.go:1045-1054).
    pub async fn create_answer(&self) -> Result<RTCSessionDescription, String> {
        let mut inner = self.inner.lock().await;
        let answer = self
            .pc
            .create_answer(None)
            .await
            .map_err(|e| e.to_string())
            .inspect_err(|e| logs::error("could not create answer", e, &[]))?;
        self.set_local(&mut inner, answer.clone())
            .await
            .inspect_err(|e| logs::error("could not set subscriber local description", e, &[]))?;
        Ok(answer)
    }

    /// Negotiate (transport.go:432-436): one offer, 20 ms after the last
    /// of the calls.
    pub fn negotiate(self: &Arc<Self>) {
        let call = {
            let mut n = lock(&self.negotiate_call);
            *n += 1;
            *n
        };
        let t = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(NEGOTIATION_FREQUENCY).await;
            if *lock(&t.negotiate_call) == call {
                let _ = t.create_and_send_offer(false).await;
            }
        });
    }

    /// createAndSendOffer (transport.go:455-503).
    pub async fn create_and_send_offer(&self, ice_restart: bool) -> Result<(), String> {
        let Some(on_offer) = self.on_offer.get() else {
            return Ok(());
        };
        let mut inner = self.inner.lock().await;
        if inner.closed {
            return Err(ERR_ABORTED.to_string());
        }
        if ice_restart && self.is_gathering() {
            inner.restart_after_gathering = true;
            return Ok(());
        }
        if self.have_local_offer().await {
            if !ice_restart {
                inner.renegotiate = true;
                return Ok(());
            }
            if let Some(current) = self.pc.current_remote_description().await {
                self.pc
                    .set_remote_description(current)
                    .await
                    .map_err(|e| e.to_string())?;
            }
        }
        let options = ice_restart.then_some(RTCOfferOptions { ice_restart: true });
        let offer = self
            .pc
            .create_offer(options)
            .await
            .map_err(|e| e.to_string())
            .inspect_err(|e| self.log_error("could not negotiate", e))?;
        if ice_restart {
            self.shared.events.on_ice_restart(false);
        }
        if let Err(e) = self.set_local(&mut inner, offer.clone()).await {
            if ice_restart {
                self.shared.events.on_ice_restart(self.has_path());
            }
            self.log_error("could not set local description", &e);
            return Err(e);
        }
        inner.restart_after_gathering = false;
        on_offer(offer).await;
        Ok(())
    }

    /// AddTrack with the codec preferences PublishTrack sets
    /// (localparticipant.go:100-126): every audio codec the connection has,
    /// Opus first. webrtc-rs offers a track's own codec alone otherwise.
    pub async fn add_audio_track(
        &self,
        track: Arc<dyn TrackLocal>,
    ) -> Result<Arc<dyn RtpSender>, String> {
        // rtcerr.InvalidStateError in front of a closed connection's error
        // (peerconnection.go:2482-2484).
        let e = |e: webrtc::error::Error| match e {
            webrtc::error::Error::ErrConnectionClosed => format!("InvalidStateError: {e}"),
            e => e.to_string(),
        };
        let sender = self.pc.add_track(track).await.map_err(e)?;
        for t in self.pc.get_transceivers().await {
            let Some(s) = t.sender().await.map_err(e)? else {
                continue;
            };
            if s.id() == sender.id() {
                let codecs = pion_audio_codecs()
                    .into_iter()
                    .map(|mut c| {
                        c.rtp_codec.rtcp_feedback = vec![feedback("transport-cc", "")];
                        c
                    })
                    .collect();
                t.set_codec_preferences(codecs).await.map_err(e)?;
            }
        }
        Ok(sender)
    }

    /// RemoveTrack (peerconnection.go:2519-2544): the sender is stopped and
    /// its transceiver only receives from the next offer on.
    pub async fn remove_track(&self, sender: &Arc<dyn RtpSender>) -> Result<(), String> {
        self.pc.remove_track(sender).await.map_err(|e| match e {
            webrtc::error::Error::ErrConnectionClosed => format!("InvalidStateError: {e}"),
            e => e.to_string(),
        })
    }

    /// The SCTP stream ids of the data channels that have one, with their
    /// labels: pion's DataChannel.ID. webrtc-rs' own `id()` is a handle;
    /// only the statistics name the stream, as 0 until it is assigned.
    pub async fn channel_ids(&self) -> Vec<(String, u16)> {
        let report = self
            .pc
            .get_stats(std::time::Instant::now(), StatsSelector::None)
            .await;
        report
            .iter()
            .filter_map(|e| match e {
                RTCStatsReportEntry::DataChannel(d)
                    if d.state != RTCDataChannelState::Connecting =>
                {
                    Some((d.label.clone(), d.data_channel_identifier))
                }
                _ => None,
            })
            .collect()
    }

    pub async fn set_configuration(&self, c: RTCConfiguration) -> Result<(), String> {
        self.pc
            .set_configuration(c)
            .await
            .map_err(|e| e.to_string())
    }

    /// Close. A connection that is only dropped keeps its driver running,
    /// so every path that lets go of a transport comes through here.
    pub async fn close(&self) {
        let mut inner = self.inner.lock().await;
        inner.closed = true;
        let _ = self.pc.close().await;
    }
}

#[cfg(test)]
mod tests {
    //! U11 and the offers, against the SDK's own PCTransport.

    use super::*;
    use rtc::interceptor::{Interceptor, Packet, StreamInfo, TaggedPacket};
    use rtc::media_stream::MediaStreamTrack;
    use rtc::rtcp::extended_report::ExtendedReport;
    use rtc::rtcp::receiver_report::ReceiverReport;
    use rtc::rtcp::transport_feedbacks::transport_layer_cc::TransportLayerCc;
    use rtc::rtp_transceiver::rtp_sender::{RTCRtpCodingParameters, RTCRtpEncodingParameters};
    use rtc::rtp_transceiver::{RTCRtpTransceiverDirection, RTCRtpTransceiverInit};
    use rtc::sansio::Protocol;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;
    use webrtc::data_channel::RTCDataChannelInit;
    use webrtc::media_stream::track_local::static_rtp::TrackLocalStaticRTP;
    use webrtc::peer_connection::{RTCConfigurationBuilder, RTCIceCandidate, RTCIceCandidateType};

    const VECTORS: &str = include_str!("../../../tests/lk_engine_go_vectors.txt");

    fn field(kind: &str, name: &str, i: usize) -> String {
        VECTORS
            .lines()
            .map(|l| l.split('\t').collect::<Vec<_>>())
            .find(|f| f[0] == kind && f[1] == name)
            .unwrap_or_else(|| panic!("{kind} {name}"))[i]
            .to_string()
    }

    fn go_sdp(name: &str) -> String {
        let h = field("sdp", name, 2);
        let h = h.trim_end_matches('.');
        let b = (0..h.len() / 2)
            .map(|i| u8::from_str_radix(&h[2 * i..2 * i + 2], 16).unwrap())
            .collect();
        String::from_utf8(b).unwrap()
    }

    #[derive(Default)]
    struct Seen(
        StdMutex<Vec<CandidateInit>>,
        StdMutex<Vec<(Instant, RTCIceConnectionState)>>,
        AtomicUsize,
    );

    impl PcEvents for Seen {
        fn on_candidate(&self, init: CandidateInit) {
            lock(&self.0).push(init);
        }
        fn on_ice_state(&self, state: RTCIceConnectionState) {
            lock(&self.1).push((Instant::now(), state));
        }
        fn on_track(&self, _: Arc<dyn TrackRemote>) {
            self.2.fetch_add(1, Ordering::SeqCst);
        }
    }

    async fn transport() -> (Arc<PcTransport>, Arc<Seen>) {
        transport_with(Arc::new(|_| {}), None, setting_engine()).await
    }

    async fn transport_with(
        on_rtt: OnRtt,
        extra_interceptors: Option<RegistryHook>,
        engine: SettingEngine,
    ) -> (Arc<PcTransport>, Arc<Seen>) {
        let seen = Arc::new(Seen::default());
        let params = PcParams {
            configuration: RTCConfigurationBuilder::new().build(),
            on_rtt,
            extra_interceptors,
            transport: "PUBLISHER",
            events: seen.clone(),
        };
        let t = PcTransport::with_engine(params, engine).await.unwrap();
        (t, seen)
    }

    /// Connects two transports of this process; `a` offers.
    async fn connect(a: &Arc<PcTransport>, b: &Arc<PcTransport>) {
        {
            let mut i = a.inner.lock().await;
            let offer = a.pc.create_offer(None).await.unwrap();
            a.set_local(&mut i, offer).await.unwrap();
        }
        assert!(until(async || !a.is_gathering()).await);
        let offer = a.pc.local_description().await.unwrap();
        b.set_remote_description(offer).await.unwrap();
        b.create_answer().await.unwrap();
        assert!(until(async || !b.is_gathering()).await);
        let answer = b.pc.local_description().await.unwrap();
        a.set_remote_description(answer).await.unwrap();
        assert!(until(async || a.is_connected() && b.is_connected()).await);
    }

    fn audio(ssrc: u32) -> Arc<TrackLocalStaticRTP> {
        let opus = pion_audio_codecs().remove(0).rtp_codec;
        Arc::new(TrackLocalStaticRTP::new(MediaStreamTrack::new(
            "ST_test".into(),
            "TR_test".into(),
            "TR_test".into(),
            RtpCodecKind::Audio,
            vec![RTCRtpEncodingParameters {
                rtp_coding_parameters: RTCRtpCodingParameters {
                    ssrc: Some(ssrc),
                    ..Default::default()
                },
                codec: opus,
                ..Default::default()
            }],
        )))
    }

    /// The RTCP a connection receives, by kind, and the sequence number of
    /// every receiver report.
    #[derive(Default)]
    struct Rtcp {
        feedback: AtomicUsize,
        rrtr: AtomicUsize,
        highest: StdMutex<Vec<u32>>,
    }

    struct Watch(
        Arc<Rtcp>,
        std::collections::VecDeque<TaggedPacket>,
        std::collections::VecDeque<TaggedPacket>,
    );

    impl Protocol<TaggedPacket, TaggedPacket, ()> for Watch {
        type Rout = TaggedPacket;
        type Wout = TaggedPacket;
        type Eout = ();
        type Error = rtc::shared::error::Error;
        type Time = Instant;

        fn handle_read(&mut self, msg: TaggedPacket) -> Result<(), Self::Error> {
            if let Packet::Rtcp(packets) = &msg.message.packet {
                for p in packets {
                    let p = p.as_any();
                    if p.is::<TransportLayerCc>() {
                        self.0.feedback.fetch_add(1, Ordering::SeqCst);
                    } else if let Some(r) = p.downcast_ref::<ReceiverReport>() {
                        let seq = r.reports.iter().map(|r| r.last_sequence_number);
                        lock(&self.0.highest).extend(seq);
                    } else if p.is::<ExtendedReport>() {
                        self.0.rrtr.fetch_add(1, Ordering::SeqCst);
                    }
                }
            }
            self.1.push_back(msg);
            Ok(())
        }
        fn poll_read(&mut self) -> Option<TaggedPacket> {
            self.1.pop_front()
        }
        fn handle_write(&mut self, msg: TaggedPacket) -> Result<(), Self::Error> {
            self.2.push_back(msg);
            Ok(())
        }
        fn poll_write(&mut self) -> Option<TaggedPacket> {
            self.2.pop_front()
        }
    }

    impl Interceptor for Watch {
        fn bind_local_stream(&mut self, _: &StreamInfo) {}
        fn unbind_local_stream(&mut self, _: &StreamInfo) {}
        fn bind_remote_stream(&mut self, _: &StreamInfo) {}
        fn unbind_remote_stream(&mut self, _: &StreamInfo) {}
    }

    /// The chain of NewPCTransport as the other side sees it: transport-wide
    /// feedback and an XR a second about a received track, the DLRR answer
    /// that gives the subscriber its round trip, and receiver reports about
    /// the one packet that pion reads of a track nobody else reads.
    #[tokio::test]
    async fn the_interceptors_answer_a_received_track() {
        let rtcp = Arc::new(Rtcp::default());
        let watched = rtcp.clone();
        let hook: RegistryHook = Arc::new(move |r| {
            let watch = Watch(watched.clone(), Default::default(), Default::default());
            r.with(Slot::from(100), watch)
        });
        let rtts = Arc::new(AtomicUsize::new(0));
        let counted = rtts.clone();
        let on_rtt: OnRtt = Arc::new(move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
        });
        let (sender, _) = transport_with(Arc::new(|_| {}), Some(hook), setting_engine()).await;
        let (receiver, seen) = transport_with(on_rtt, None, setting_engine()).await;
        let track = audio(4242);
        sender.add_audio_track(track.clone()).await.unwrap();
        connect(&sender, &receiver).await;
        let answer = receiver.pc.local_description().await.unwrap().sdp;
        let id: u8 = answer
            .lines()
            .find(|l| l.starts_with("a=extmap:") && l.contains("transport-wide-cc"))
            .and_then(|l| l["a=extmap:".len()..].split([' ', '/']).next())
            .unwrap()
            .parse()
            .unwrap();
        let mut n = 0u16;
        let done = async || {
            let mut p = rtc::rtp::Packet {
                header: rtc::rtp::header::Header {
                    version: 2,
                    payload_type: 111,
                    // Every other packet is lost.
                    sequence_number: 1000 + n * 2,
                    timestamp: u32::from(n) * 960,
                    ssrc: 4242,
                    ..Default::default()
                },
                payload: vec![0xf8, 0xff, 0xfe].into(),
            };
            let seq = n.to_be_bytes().to_vec();
            p.header.set_extension(id, seq.into()).unwrap();
            let _ = track.write_rtp(p).await;
            n += 1;
            rtcp.feedback.load(Ordering::SeqCst) > 0
                && rtcp.rrtr.load(Ordering::SeqCst) > 0
                && rtts.load(Ordering::SeqCst) > 0
                && lock(&rtcp.highest).len() > 1
                // Many more than the one packet that is read.
                && n > 100
        };
        let all = until(done).await;
        let highest = lock(&rtcp.highest).clone();
        assert!(
            all,
            "feedback {:?} xr {:?} rtt {rtts:?} rr {highest:?}",
            rtcp.feedback, rtcp.rrtr
        );
        assert!(highest.iter().all(|h| *h == highest[0]), "{highest:?}");
        assert_eq!(seen.2.load(Ordering::SeqCst), 1, "OnTrack");
        sender.close().await;
        receiver.close().await;
    }

    async fn srtp_cipher(t: &PcTransport) -> String {
        let r = t.pc.get_stats(Instant::now(), StatsSelector::None).await;
        r.iter()
            .find_map(|e| match e {
                RTCStatsReportEntry::Transport(x) if !x.srtp_cipher.is_empty() => {
                    Some(x.srtp_cipher.clone())
                }
                _ => None,
            })
            .unwrap_or_default()
    }

    /// SettingEngine's SRTP profiles (transport.go:219-222): GCM is taken
    /// from a client that offers the other profile first, since the server's
    /// order counts (dtls findMatchingSRTPProfile), and a client without GCM
    /// gets the second.
    #[tokio::test]
    async fn srtp_profiles_are_gos() {
        use SrtpProtectionProfile::{
            Srtp_Aead_Aes_128_Gcm as Gcm, Srtp_Aes128_Cm_Hmac_Sha1_80 as Cm,
        };
        for (offered, want) in [(vec![Cm, Gcm], "GCM"), (vec![Cm], "SHA1_80")] {
            let client = SettingEngineBuilder::new()
                .with_srtp_protection_profiles(offered)
                .build();
            // The answerer is the DTLS client.
            let (server, _) = transport().await;
            let (client, _) = transport_with(Arc::new(|_| {}), None, client).await;
            let track = audio(4243);
            server.add_audio_track(track).await.unwrap();
            connect(&server, &client).await;
            let mut got = String::new();
            until(async || {
                got = srtp_cipher(&server).await;
                !got.is_empty()
            })
            .await;
            assert!(got.to_uppercase().contains(want), "{got} for {want}");
            server.close().await;
            client.close().await;
        }
    }

    /// SetICETimeouts(10 s, 5 s, 2 s) (transport.go:233): a silent peer is
    /// Disconnected 10 s after its last packet, which is up to 2 s old, and
    /// Failed after 15.
    #[tokio::test]
    async fn ice_gives_up_like_gos() {
        let (a, seen) = transport().await;
        let (b, _) = transport().await;
        a.pc.create_data_channel("x", None).await.unwrap();
        connect(&a, &b).await;
        // Past the handshake, so that the last packet is a keep-alive's.
        tokio::time::sleep(Duration::from_secs(1)).await;
        let gone = Instant::now();
        b.close().await;
        tokio::time::sleep(Duration::from_millis(17_500)).await;
        let at = |state| {
            let v = lock(&seen.1);
            v.iter()
                .find(|(t, s)| *t > gone && *s == state)
                .map(|(t, _)| (*t - gone).as_millis())
        };
        let (d, f) = (
            at(RTCIceConnectionState::Disconnected),
            at(RTCIceConnectionState::Failed),
        );
        println!("disconnected after {d:?} ms, failed after {f:?} ms");
        assert!(d.is_some_and(|d| (7_500..=11_000).contains(&d)), "{d:?}");
        assert!(f.is_some_and(|f| (12_500..=17_000).contains(&f)), "{f:?}");
        a.close().await;
    }

    /// A TCP candidate of our own does not leave (webrtc
    /// networktype.go:12-19), nor one without an address; a UDP one does.
    #[tokio::test]
    async fn tcp_candidates_are_not_sent() {
        let (t, seen) = transport().await;
        let h = Handler(t.shared.clone());
        for (protocol, address, sent) in [
            (RTCIceProtocol::Tcp, "127.0.0.1", 0),
            (RTCIceProtocol::Udp, "::", 0),
            (RTCIceProtocol::Udp, "0.0.0.0", 0),
            (RTCIceProtocol::Udp, "127.0.0.1", 1),
        ] {
            let candidate = RTCIceCandidate {
                protocol,
                foundation: "1".into(),
                address: address.into(),
                port: 9,
                component: 1,
                typ: RTCIceCandidateType::Host,
                ..Default::default()
            };
            h.on_ice_candidate(RTCPeerConnectionIceEvent {
                candidate,
                ..Default::default()
            })
            .await;
            assert_eq!(lock(&seen.0).len(), sent);
        }
        t.close().await;
    }

    /// AddTrack on a closed connection (peerconnection.go:2482-2484).
    #[tokio::test]
    async fn a_closed_connection_takes_no_track() {
        let (t, _) = transport().await;
        t.close().await;
        let e = t.add_audio_track(audio(1)).await.err();
        assert_eq!(e.as_deref(), Some("InvalidStateError: connection closed"));
    }

    type Offers = Arc<StdMutex<Vec<(Instant, String)>>>;

    /// The publisher as createPublisherPCLocked makes it.
    async fn publisher() -> (Arc<PcTransport>, Arc<Seen>, Offers) {
        let (t, seen) = transport().await;
        let offers = Offers::default();
        let o = offers.clone();
        t.on_offer(Box::new(move |sd| {
            lock(&o).push((Instant::now(), sd.sdp));
            Box::pin(async {})
        }));
        let lossy = RTCDataChannelInit {
            ordered: false,
            max_retransmits: Some(1),
            ..Default::default()
        };
        t.pc()
            .create_data_channel("_lossy", Some(lossy))
            .await
            .unwrap();
        t.pc().create_data_channel("_reliable", None).await.unwrap();
        (t, seen, offers)
    }

    async fn answer_of(remote: &PcTransport, offer: &str) -> RTCSessionDescription {
        let offer = RTCSessionDescription::offer(offer.to_string()).unwrap();
        remote.pc.set_remote_description(offer).await.unwrap();
        let a = remote.pc.create_answer(None).await.unwrap();
        remote.pc.set_local_description(a.clone()).await.unwrap();
        a
    }

    fn count(o: &Offers) -> usize {
        lock(o).len()
    }

    fn last(o: &Offers) -> String {
        lock(o).last().unwrap().1.clone()
    }

    /// Long enough for a machine that is busy with other tests.
    async fn until(mut f: impl AsyncFnMut() -> bool) -> bool {
        let end = Instant::now() + Duration::from_secs(30);
        while Instant::now() < end {
            if f().await {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        false
    }

    async fn state(t: &PcTransport) -> &'static str {
        if t.inner.lock().await.closed {
            "closed"
        } else if t.have_local_offer().await {
            "have-local-offer"
        } else {
            "stable"
        }
    }

    /// Three Negotiate calls within 20 ms: one offer, 20 ms after the last.
    #[tokio::test]
    async fn u11_debounce_matches_go() {
        let (t, _, offers) = publisher().await;
        t.negotiate();
        tokio::time::sleep(Duration::from_millis(5)).await;
        t.negotiate();
        tokio::time::sleep(Duration::from_millis(5)).await;
        let last = Instant::now();
        t.negotiate();
        assert!(until(async || count(&offers) > 0).await);
        let after = lock(&offers)[0].0 - last;
        tokio::time::sleep(Duration::from_millis(200)).await;
        let f = |i| field("neg", "debounce", i);
        assert_eq!(count(&offers).to_string(), f(3));
        assert_eq!(state(&t).await, f(4));
        assert_eq!(
            format!("after>=20ms={}", after >= NEGOTIATION_FREQUENCY),
            f(5)
        );
        t.close().await;
    }

    fn step(name: &str) -> [String; 3] {
        let l = VECTORS
            .lines()
            .map(|l| l.split('\t').collect::<Vec<_>>())
            .find(|f| f[0] == "neg" && f[2] == name)
            .unwrap_or_else(|| panic!("neg {name}"));
        [l[3].to_string(), l[4].to_string(), l[5].to_string()]
    }

    /// The offer put off until the answer, the ICE restart while an offer
    /// is out, and the offer of a closed transport.
    #[tokio::test]
    async fn u11_offer_rules_match_go() {
        let (t, seen, offers) = publisher().await;
        let (remote, _) = transport().await;
        let check = async |name: &str, extra: String| {
            assert_eq!(
                [count(&offers).to_string(), state(&t).await.into(), extra],
                step(name),
                "{name}"
            );
        };
        let renegotiate = async || format!("renegotiate={}", t.inner.lock().await.renegotiate);
        t.create_and_send_offer(false).await.unwrap();
        check("first", renegotiate().await).await;
        t.create_and_send_offer(false).await.unwrap();
        check("second-in-have-local-offer", renegotiate().await).await;
        let a = answer_of(&remote, &last(&offers)).await;
        t.set_remote_description(a).await.unwrap();
        assert!(until(async || count(&offers) == 2).await);
        check("after-answer", renegotiate().await).await;

        let a = answer_of(&remote, &last(&offers)).await;
        t.set_remote_description(a).await.unwrap();
        assert!(until(async || !t.is_gathering()).await, "gathered");
        t.create_and_send_offer(false).await.unwrap();
        check("plain-offer", String::new()).await;
        let before = attribute(&last(&offers), "ice-ufrag").unwrap().to_string();
        let err = match t.create_and_send_offer(true).await {
            Ok(()) => "nil".to_string(),
            Err(e) => e,
        };
        let changed = attribute(&last(&offers), "ice-ufrag").unwrap() != before;
        check(
            "restart-in-have-local-offer",
            format!("err={err} ufrag-changed={changed}"),
        )
        .await;
        assert!(t.is_gathering(), "a restart gathers again");
        // While it gathers, a further restart waits for the end of it
        // (transport.go:469-475, 263-275).
        let n = count(&offers);
        t.create_and_send_offer(true).await.unwrap();
        assert_eq!(count(&offers), n);
        assert!(until(async || count(&offers) == n + 1).await, "restarted");
        assert!(until(async || !t.is_gathering()).await);
        let ufrag = attribute(&last(&offers), "ice-ufrag").unwrap().to_string();
        let end = format!(" ufrag {ufrag} generation 2");
        assert!(
            lock(&seen.0).iter().any(|c| c.candidate.ends_with(&end)),
            "{:?}",
            lock(&seen.0)
        );

        t.close().await;
        let err = t.create_and_send_offer(false).await.unwrap_err();
        assert_eq!(
            [state(&t).await.into(), format!("err={err}")],
            step("offer-after-close")[1..]
        );
        assert_eq!(count(&offers), n + 1);
        remote.close().await;
    }

    /// Candidates carry the mid of the bundle's first section, as pion's
    /// do, and none is TCP; those that come before the remote description
    /// wait for it.
    #[tokio::test]
    async fn candidates_are_named_and_queued_like_go() {
        let (t, seen, offers) = publisher().await;
        t.create_and_send_offer(false).await.unwrap();
        assert!(until(async || !t.is_gathering()).await);
        let c = lock(&seen.0).clone();
        assert!(!c.is_empty());
        for c in &c {
            assert_eq!(c.sdp_mid.as_deref(), Some("0"), "{c:?}");
            assert_eq!(c.sdp_mline_index, Some(0));
            assert_eq!(c.username_fragment, None);
            assert!(c.candidate.starts_with("candidate:"), "{c:?}");
            assert!(c.candidate.contains(" udp "), "{c:?}");
            let ufrag = attribute(&last(&offers), "ice-ufrag").unwrap().to_string();
            let end = format!(" typ host ufrag {ufrag} generation 0");
            assert!(c.candidate.ends_with(&end), "{c:?}");
        }
        let (remote, _) = transport().await;
        t.add_ice_candidate(c[0].clone()).await.unwrap();
        assert_eq!(t.inner.lock().await.pending_candidates.len(), 1);
        let a = answer_of(&remote, &last(&offers)).await;
        t.set_remote_description(a).await.unwrap();
        assert!(t.inner.lock().await.pending_candidates.is_empty());
        t.close().await;
        remote.close().await;
    }

    /// What differs from one offer to the next, and pion's extmap order (a
    /// Go map's), taken out. The candidates of a description are checked by
    /// their trickle.
    fn normal(sdp: &str) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for l in sdp.lines().map(str::trim_end) {
            let masked = ["o=", "a=fingerprint:sha-256 ", "a=ice-ufrag:", "a=ice-pwd:"]
                .iter()
                .find(|p| l.starts_with(**p));
            if l.starts_with("a=candidate:") || l == "a=end-of-candidates" || l.is_empty() {
                continue;
            }
            out.push(match masked {
                Some(p) => format!("{p}*"),
                None => l.to_string(),
            });
        }
        out
    }

    fn sorted(mut v: Vec<String>) -> Vec<String> {
        v.sort();
        v
    }

    /// Lines of one that the other lacks, as multisets of whole sections'
    /// lines: (only Go's, only ours).
    fn difference(go: &[String], ours: &[String]) -> (Vec<String>, Vec<String>) {
        let mut ours = ours.to_vec();
        let mut only_go = Vec::new();
        for l in go {
            match ours.iter().position(|o| o == l) {
                Some(i) => drop(ours.remove(i)),
                None => only_go.push(l.clone()),
            }
        }
        (sorted(only_go), sorted(ours))
    }

    fn grep(v: &[String], prefixes: &[&str]) -> Vec<String> {
        v.iter()
            .filter(|l| prefixes.iter().any(|p| l.starts_with(p)))
            .cloned()
            .collect()
    }

    /// The lines whose order counts: sections, mids, codecs and feedback.
    const ORDERED: &[&str] = &["m=", "a=mid:", "a=rtpmap:", "a=fmtp:", "a=rtcp-fb:"];

    // The differences webrtc-rs leaves no setting for (parity-notes/music.md).
    const MSID: &str = "a=msid-semantic:WMS *";
    const CRYPTEX: &str = "a=cryptex";
    const MAX_MESSAGE: &str = "a=max-message-size:1073741823";
    const OUR_MAX: &str = "a=max-message-size:262144";

    fn compare(name: &str, ours: &str, only_go: &[&str], only_ours: &[&str]) {
        let (go, ours) = (normal(&go_sdp(name)), normal(ours));
        let d = difference(&go, &ours);
        println!("{name}: only Go {:#?}\nonly ours {:#?}", d.0, d.1);
        assert_eq!(d.0, only_go, "{name}: only in Go's");
        assert_eq!(d.1, only_ours, "{name}: only in ours");
        assert_eq!(grep(&go, ORDERED), grep(&ours, ORDERED), "{name}: order");
    }

    #[tokio::test]
    async fn first_offer_is_gos() {
        let (t, _, offers) = publisher().await;
        t.create_and_send_offer(false).await.unwrap();
        compare(
            "publisher-first",
            &last(&offers),
            &[MAX_MESSAGE, MSID],
            &[OUR_MAX],
        );
        t.close().await;
    }

    /// The offer after AddTrack with Opus first (localparticipant.go:
    /// 113-126).
    #[tokio::test]
    async fn audio_offer_is_gos() {
        let (t, _, offers) = publisher().await;
        let (remote, _) = transport().await;
        t.create_and_send_offer(false).await.unwrap();
        let a = answer_of(&remote, &last(&offers)).await;
        t.set_remote_description(a).await.unwrap();
        let go = go_sdp("publisher-audio");
        let msid = attribute(&go, "msid").unwrap().to_string();
        let (stream, track) = msid.split_once(' ').unwrap();
        let ssrc: u32 = attribute(&go, "ssrc")
            .and_then(|s| s.split(' ').next())
            .unwrap()
            .parse()
            .unwrap();
        let encoding = RTCRtpEncodingParameters {
            rtp_coding_parameters: RTCRtpCodingParameters {
                ssrc: Some(ssrc),
                ..Default::default()
            },
            codec: codec(
                "audio/opus",
                48000,
                2,
                "minptime=10;useinbandfec=1",
                111,
                vec![],
            )
            .rtp_codec,
            ..Default::default()
        };
        let local = Arc::new(TrackLocalStaticRTP::new(MediaStreamTrack::new(
            stream.to_string(),
            track.to_string(),
            track.to_string(),
            RtpCodecKind::Audio,
            vec![encoding],
        )));
        t.add_audio_track(local).await.unwrap();
        t.create_and_send_offer(false).await.unwrap();
        compare(
            "publisher-audio",
            &last(&offers),
            &[CRYPTEX, MAX_MESSAGE],
            &[OUR_MAX],
        );
        t.close().await;
        remote.close().await;
    }

    /// Every codec a subscriber accepts, with its payload type, feedback
    /// and extensions.
    #[tokio::test]
    async fn subscriber_codecs_are_gos() {
        let (t, _) = transport().await;
        for kind in [RtpCodecKind::Audio, RtpCodecKind::Video] {
            let init = RTCRtpTransceiverInit {
                direction: RTCRtpTransceiverDirection::Recvonly,
                streams: vec![],
                send_encodings: vec![],
            };
            t.pc()
                .add_transceiver_from_kind(kind, Some(init))
                .await
                .unwrap();
        }
        let offer = t.pc().create_offer(None).await.unwrap();
        compare("subscriber-kinds", &offer.sdp, &[CRYPTEX, MSID], &[]);
        t.close().await;
    }

    /// The gaps between the ClientHellos of a subscriber nobody answers:
    /// the peer is reached through a relay that passes STUN and drops DTLS
    /// (tools/lk-engine-vectors_lksdk.go ZZDtlsRetransmissions). Ends with `count` gaps.
    async fn hello_gaps(count: usize) -> (Vec<u128>, Vec<u8>) {
        let (peer, _) = transport().await;
        peer.pc().create_data_channel("x", None).await.unwrap();
        {
            let mut i = peer.inner.lock().await;
            let offer = peer.pc.create_offer(None).await.unwrap();
            peer.set_local(&mut i, offer).await.unwrap();
        }
        assert!(until(async || !peer.is_gathering()).await);
        let offer = peer.pc.local_description().await.unwrap().sdp;
        let target: std::net::SocketAddr = offer
            .lines()
            .filter_map(|l| l.strip_prefix("a=candidate:"))
            .map(|l| l.split(' ').collect::<Vec<_>>())
            .find(|f| f[4].parse::<std::net::Ipv4Addr>().is_ok())
            .map(|f| format!("{}:{}", f[4], f[5]).parse().unwrap())
            .expect("an IPv4 candidate");
        let bare: String = offer
            .lines()
            .filter(|l| !l.starts_with("a=candidate:") && *l != "a=end-of-candidates")
            .map(|l| format!("{l}\r\n"))
            .collect();
        let near = tokio::net::UdpSocket::bind((target.ip(), 0)).await.unwrap();
        let far = tokio::net::UdpSocket::bind((target.ip(), 0)).await.unwrap();
        let near_port = near.local_addr().unwrap().port();

        let (t, _) = transport().await;
        t.set_remote_description(RTCSessionDescription::offer(bare).unwrap())
            .await
            .unwrap();
        let answer = t.create_answer().await.unwrap();
        peer.set_remote_description(answer).await.unwrap();
        let line = format!("1 1 udp 2130706431 {} {near_port} typ host", target.ip());
        t.add_ice_candidate(CandidateInit::local(&line, "0", 0))
            .await
            .unwrap();
        let mut first = Vec::new();
        let mut hellos: Vec<Instant> = Vec::new();
        let mut bot = None;
        let (mut a, mut b) = ([0u8; 2048], [0u8; 2048]);
        let end = tokio::time::sleep(Duration::from_secs(60));
        tokio::pin!(end);
        while hellos.len() <= count {
            tokio::select! {
                _ = &mut end => break,
                Ok((n, from)) = near.recv_from(&mut a) => {
                    if (20..=63).contains(&a[0]) {
                        if first.is_empty() {
                            first = a[..n].to_vec();
                        }
                        hellos.push(Instant::now());
                        continue;
                    }
                    bot = Some(from);
                    let _ = far.send_to(&a[..n], target).await;
                }
                Ok((n, _)) = far.recv_from(&mut b) => {
                    if let Some(to) = bot && b[0] < 20 {
                        let _ = near.send_to(&b[..n], to).await;
                    }
                }
            }
        }
        t.close().await;
        peer.close().await;
        let gaps = hellos.windows(2).map(|w| (w[1] - w[0]).as_millis());
        (gaps.collect(), first)
    }

    /// The cipher suites of a ClientHello: behind the record header (13),
    /// the handshake header (12), the version, the random, the session id
    /// and the cookie.
    fn suites(hello: &[u8]) -> Vec<u16> {
        let mut i = 13 + 12 + 2 + 32;
        i += 1 + usize::from(hello[i]);
        i += 1 + usize::from(hello[i]);
        let n = usize::from(u16::from_be_bytes([hello[i], hello[i + 1]]));
        hello[i + 2..i + 2 + n]
            .chunks(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect()
    }

    fn go_gaps() -> Vec<u128> {
        VECTORS
            .lines()
            .find_map(|l| l.strip_prefix("dtls\t"))
            .unwrap()
            .split(',')
            .map(|g| g.parse().unwrap())
            .collect()
    }

    fn assert_gaps(got: &[u128], want: &[u128]) {
        println!("ClientHello gaps {got:?} ms, Go {want:?}");
        assert!(got.len() >= want.len(), "{got:?}");
        // A busy machine sends or reads late, which lengthens one gap and may
        // shorten the next; each is still nearer to its own value than to
        // its neighbours'.
        for (g, w) in got.iter().zip(want) {
            assert!(*g > w * 2 / 3 && *g < w * 3 / 2 + 50, "{got:?}");
        }
    }

    #[tokio::test]
    async fn dtls_flights_repeat_like_gos() {
        let (got, hello) = hello_gaps(3).await;
        assert_gaps(&got, &go_gaps()[..3]);
        // pion's (dtls cipher_suite.go:214-225) are these and c02c, c030.
        let want = [0xc02b, 0xc02f, 0xcca9, 0xcca8, 0xc00a, 0xc014];
        assert_eq!(suites(&hello)[..6], want);
    }

    /// Past webrtc-rs' own limit of 7 repeats, which takes 30 s.
    #[tokio::test]
    async fn dtls_flights_do_not_end() {
        let (got, _) = hello_gaps(go_gaps().len()).await;
        assert_gaps(&got, &go_gaps());
    }

    /// A remote passive TCP candidate at a routable address is not dialled,
    /// as Go's is not (`tcp-passive sdk`; pion told to use TCP does).
    #[tokio::test]
    async fn passive_tcp_is_not_dialled_like_go() {
        let ip = {
            use std::io::ErrorKind::{HostUnreachable, NetworkUnreachable};
            let s = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
            // Sends nothing: the local address of the default route.
            match s.connect("192.0.2.1:9") {
                Ok(()) => s.local_addr().unwrap().ip(),
                Err(e) if matches!(e.kind(), NetworkUnreachable | HostUnreachable) => {
                    println!("skipped: no default route, so no routable address here ({e})");
                    return;
                }
                Err(e) => panic!("{e}"),
            }
        };
        let (peer, _) = transport().await;
        peer.pc().create_data_channel("x", None).await.unwrap();
        let offer = peer.pc.create_offer(None).await.unwrap();
        let l = tokio::net::TcpListener::bind((ip, 0)).await.unwrap();
        let port = l.local_addr().unwrap().port();
        let (t, _) = transport().await;
        t.set_remote_description(offer).await.unwrap();
        t.create_answer().await.unwrap();
        let line = format!("1 1 tcp 1671430143 {ip} {port} typ host tcptype passive");
        t.add_ice_candidate(CandidateInit::local(&line, "0", 0))
            .await
            .unwrap();
        let dialled = tokio::time::timeout(Duration::from_secs(3), l.accept())
            .await
            .is_ok();
        assert_eq!(format!("dialled={dialled}"), field("tcp-passive", "sdk", 2));
        assert_eq!(field("tcp-passive", "control", 2), "dialled=true");
        t.close().await;
        peer.close().await;
    }

    #[test]
    fn credentials_and_sections() {
        let sdp = "v=0\r\na=group:BUNDLE 1 0\r\nm=audio 9 X\r\na=mid:0\r\na=ice-ufrag:u\r\n\
                   a=ice-pwd:p\r\nm=video 9 X\r\na=mid:1\r\na=ice-ufrag:u\r\na=ice-pwd:p\r\n";
        assert_eq!(ice_credential(sdp).unwrap(), "u:p");
        assert_eq!(candidate_section(sdp), Some(("1".to_string(), 1)));
        let unbundled = sdp.replace("a=group:BUNDLE 1 0\r\n", "");
        assert_eq!(candidate_section(&unbundled), Some(("0".to_string(), 0)));
        let other = sdp.replacen("a=ice-pwd:p", "a=ice-pwd:q", 1);
        assert!(ice_credential(&other).unwrap_err().contains("ice-pwd"));
        assert!(ice_credential("v=0\r\n").unwrap_err().contains("ice-ufrag"));
    }
}
