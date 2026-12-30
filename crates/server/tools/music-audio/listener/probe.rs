//! The listener's own tone (`speak`): a mono Opus track "probe" with the
//! room's frame encryption and the audio level in every packet, by which
//! the server knows a speaker. The bot sends no level; without this track
//! "the bot never speaks" would also pass in a room that reports nobody.

use super::keys::KeyRing;
use crate::lk::e2ee::{GcmFrameEncryptor, OsIv};
use crate::lk::engine::Engine;
use crate::lk::pc::PcTransport;
use crate::lk::proto;
use crate::signal::RATE;
use rtc::media_stream::MediaStreamTrack;
use rtc::rtp::extension::HeaderExtension;
use rtc::rtp::extension::audio_level_extension::AudioLevelExtension;
use rtc::rtp_transceiver::rtp_sender::{
    RTCRtpCodec, RTCRtpCodingParameters, RTCRtpEncodingParameters, RtpCodecKind,
};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use webrtc::media_stream::track_local::TrackLocal;
use webrtc::media_stream::track_local::static_rtp::TrackLocalStaticRTP;
use webrtc::rtp_transceiver::RtpSender;

const FRAME: usize = 960;

/// RFC 6464's level of a frame: -dBov, 0 the loudest and 127 digital
/// silence, with the voice flag for anything a server should count.
pub fn audio_level(pcm: &[i16]) -> AudioLevelExtension {
    let mean = pcm
        .iter()
        .map(|&s| (f64::from(s) / 32768.0).powi(2))
        .sum::<f64>()
        / pcm.len().max(1) as f64;
    let level = if mean == 0.0 {
        127
    } else {
        (-10.0 * mean.log10()).round().clamp(0.0, 127.0) as u8
    };
    AudioLevelExtension {
        level,
        voice: level < 127,
    }
}

/// 20 ms of the tone: 440 Hz at amplitude 0.35.
pub fn tone_frame(n: u64) -> Vec<i16> {
    let w = 2.0 * std::f64::consts::PI * 440.0 / f64::from(RATE);
    (0..FRAME as u64)
        .map(|i| (0.35 * (w * (n * FRAME as u64 + i) as f64).sin() * 32767.0) as i16)
        .collect()
}

/// How long the answer and the connection may take, in steps of 10 ms.
const PATIENCE: usize = 1000;

/// The answer to the offer with `sender`'s track is applied.
async fn answered(publisher: &PcTransport, sender: &Arc<dyn RtpSender>) -> bool {
    use rtc::rtp_transceiver::RTCRtpTransceiverDirection::{Sendonly, Sendrecv};
    for t in publisher.pc().get_transceivers().await {
        if matches!(t.sender().await, Ok(Some(s)) if s.id() == sender.id()) {
            return matches!(t.current_direction().await, Ok(Sendonly | Sendrecv));
        }
    }
    false
}

/// Publishes the tone for `ms` and takes the track away again.
pub async fn speak(engine: &Arc<Engine>, keys: Arc<KeyRing>, ms: u64) -> Result<(), String> {
    let e = |e: webrtc::error::Error| e.to_string();
    let publisher = engine.publisher().await.ok_or("no publisher")?;
    let encryptor = GcmFrameEncryptor::new(keys, Arc::new(OsIv))?;
    let mut b = [0u8; 10];
    getrandom::fill(&mut b).map_err(|e| e.to_string())?;
    let ssrc = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
    let mut sequence = u16::from_le_bytes([b[4], b[5]]);
    let mut timestamp = u32::from_le_bytes([b[6], b[7], b[8], b[9]]);
    let cid = format!("probe-{ssrc:08x}");
    let track = Arc::new(TrackLocalStaticRTP::new(MediaStreamTrack::new(
        format!("probe-stream-{ssrc:08x}"),
        cid.clone(),
        cid.clone(),
        RtpCodecKind::Audio,
        vec![RTCRtpEncodingParameters {
            rtp_coding_parameters: RTCRtpCodingParameters {
                ssrc: Some(ssrc),
                ..Default::default()
            },
            codec: RTCRtpCodec {
                mime_type: "audio/opus".into(),
                clock_rate: RATE,
                channels: 2,
                sdp_fmtp_line: "minptime=10;useinbandfec=1".into(),
                rtcp_feedback: vec![],
            },
            ..Default::default()
        }],
    )));
    let sender = publisher.add_audio_track(track.clone()).await?;
    let rtcp = {
        let track = track.clone();
        tokio::spawn(async move { while track.poll().await.is_some() {} })
    };
    let published = engine.register_track_published(&cid);
    let request = proto::AddTrackRequest {
        name: "probe".to_string(),
        stereo: false,
        ..proto::AddTrackRequest::music(&cid)
    };
    engine.signal().send(&proto::add_track(&request)).await?;
    publisher.negotiate();
    tokio::time::timeout(Duration::from_secs(10), published)
        .await
        .map_err(|_| "timed out publishing the probe".to_string())?
        .map_err(|_| "the engine is gone".to_string())?;

    // Until the answer has the track and the connection is up.
    let mut steps = 0;
    while !(answered(&publisher, &sender).await
        && engine.gate().publisher_connected.load(Ordering::SeqCst))
    {
        steps += 1;
        if steps > PATIENCE {
            return Err("timed out waiting for the probe's answer".to_string());
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let payload_type = sender
        .get_parameters()
        .await
        .map_err(e)?
        .rtp_parameters
        .codecs
        .iter()
        .find(|c| c.rtp_codec.mime_type.eq_ignore_ascii_case("audio/opus"))
        .map(|c| c.payload_type)
        .ok_or("the answer has no Opus")?;

    let mut opus = opus2::Encoder::new(RATE, opus2::Channels::Mono, opus2::Application::Audio)
        .map_err(|e| e.to_string())?;
    let mut tick = tokio::time::interval(Duration::from_millis(20));
    for n in 0..ms / 20 {
        tick.tick().await;
        let pcm = tone_frame(n);
        let packet = opus.encode_vec(&pcm, 4000).map_err(|e| e.to_string())?;
        let mut p = rtc::rtp::Packet::default();
        p.header.version = 2;
        p.header.ssrc = ssrc;
        p.header.payload_type = payload_type;
        p.header.sequence_number = sequence;
        p.header.timestamp = timestamp;
        p.header.marker = n == 0;
        p.payload = encryptor.encrypt_frame(&packet)?.into();
        sequence = sequence.wrapping_add(1);
        timestamp = timestamp.wrapping_add(FRAME as u32);
        track
            .write_rtp_with_extensions(p, &[HeaderExtension::AudioLevel(audio_level(&pcm))])
            .await
            .map_err(e)?;
    }
    rtcp.abort();
    publisher.pc().remove_track(&sender).await.map_err(e)?;
    publisher.negotiate();
    Ok(())
}
