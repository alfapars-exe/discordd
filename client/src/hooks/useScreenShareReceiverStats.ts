import { useEffect } from "react";
import { ConnectionState, RoomEvent, Track, type Participant, type TrackPublication, type RemoteParticipant, type RemoteTrack, type RemoteTrackPublication, type RemoteVideoTrack, type Room } from "livekit-client";
import { logOptionalTelemetry } from "../api/clientLog";
import { getAuthSessionSnapshot, subscribeAuthGenerationChanges, subscribeAuthOwnerChanges } from "../api/authSessionEvents";
import { useVoiceStore } from "../stores/voiceStore";
import { resolveUserId } from "../utils/constants";
import type { ScreenShareQualityGrade } from "../stores/slices/voiceScreenShareSlice";
import { recordScreenShareDiagnostic } from "../webrtc/screenShareDiagnostics";
import { getVideoVisibilityDiagnostics, setScreenShareDeliveryCap } from "../video/videoVisibilityCoordinator";
import { getVideoPresentationDiagnostics } from "../video/videoPresentationDiagnostics";
import { captureReceiverBaseline, calculateReceiverDeltas, receiverCountersReset, summariseReceiverReport, type ReceiverStatsBaseline } from "./screenShareReceiverSample";

const SAMPLE_INTERVAL_MS = 1000;
const TELEMETRY_INTERVAL_MS = 10_000;
type Baseline = {
  track: RemoteVideoTrack;
  raw: MediaStreamTrack;
  receiver: RTCRtpReceiver;
  reportIdentity: string;
  visibilityGeneration: string;
  counters: ReceiverStatsBaseline;
  telemetry: ReceiverStatsBaseline;
  presentationGeneration?: number;
  presentedFrames?: number;
  decodeStallMs: number;
  presentationStallMs: number;
};
type Outage = {
  track: RemoteVideoTrack;
  raw: MediaStreamTrack;
  receiver: RTCRtpReceiver;
  visibilityGeneration: string;
  lastSampleAt: number;
  lastTelemetryAt: number;
  transportMutedMs: number;
  transportMutedSince?: number;
  streamPausedMs: number;
  streamPausedSince?: number;
  deliveryCapActive: boolean;
  deliveryRecoverySince?: number;
  cleanup: () => void;
};

/** Low traffic is normal on a static screen. Only actual loss, freeze/drop or
 * downstream progress failures affect the quality badge. */
export function receiverQualityGrade({ packetLossPct, freezeMs, dDecoded, dDropped, decodeStallMs, presentationStallMs, transportMutedMs = 0, streamPausedMs = 0 }: {
  packetLossPct: number; freezeMs: number; dDecoded: number; dDropped: number; decodeStallMs: number; presentationStallMs: number;
  transportMutedMs?: number;
  streamPausedMs?: number;
}): ScreenShareQualityGrade {
  const dropRatio = dDecoded + dDropped > 0 ? dDropped / (dDecoded + dDropped) : 0;
  if (packetLossPct > 3 || freezeMs > 500 || dropRatio > 0.1 || decodeStallMs >= 2000 || presentationStallMs >= 2000 || transportMutedMs >= 2000 || streamPausedMs >= 2000) return "poor";
  if (packetLossPct > 1 || freezeMs > 100 || dropRatio > 0.03) return "fair";
  return "good";
}

function visibility(publication: RemoteTrackPublication, track: RemoteVideoTrack) {
  const presentation = getVideoPresentationDiagnostics(publication, track.mediaStreamTrack);
  const coordinated = getVideoVisibilityDiagnostics(publication);
  return { ...presentation, visible: coordinated ? coordinated.visible : presentation.visible,
    visibilityGeneration: `${coordinated?.visibilityGeneration ?? "adaptive"}:${presentation.visibilityGeneration}` };
}

/** One-second local samples; consent-gated remote summaries remain ten seconds. */
export function useScreenShareReceiverStats(room: Room): void {
  useEffect(() => {
    const baselines = new Map<RemoteTrackPublication, Baseline>();
    const sampling = new Map<RemoteTrackPublication, symbol>();
    const outages = new Map<RemoteTrackPublication, Outage>();
    const sampleOwners = new Map<RemoteTrackPublication, RemoteParticipant>();
    const auth = getAuthSessionSnapshot();
    let cancelled = false;

    function reset(publication: RemoteTrackPublication, participant: RemoteParticipant) {
      sampling.delete(publication);
      sampleOwners.delete(publication);
      const outage = outages.get(publication);
      if (outage?.deliveryCapActive) setScreenShareDeliveryCap(publication, null);
      outage?.cleanup();
      const hadOutage = outages.delete(publication);
      if ((baselines.delete(publication) || hadOutage) && publication.source === Track.Source.ScreenShare) {
        useVoiceStore.getState().clearScreenShareQualityGrade(resolveUserId(participant.identity));
      }
    }
    function attached(participant: RemoteParticipant, publication: RemoteTrackPublication, track: RemoteVideoTrack) {
      const currentAuth = getAuthSessionSnapshot();
      return !cancelled && auth.ownerId === currentAuth.ownerId && auth.generation === currentAuth.generation
        && room.state === ConnectionState.Connected && room.remoteParticipants.get(participant.identity) === participant
        && participant.trackPublications.get(publication.trackSid) === publication && publication.track === track;
    }
    function active(participant: RemoteParticipant, publication: RemoteTrackPublication, track: RemoteVideoTrack) {
      const raw = track.mediaStreamTrack;
      return attached(participant, publication, track) && publication.isSubscribed && publication.isEnabled !== false
        && !publication.isMuted && !track.isMuted && raw.readyState !== "ended" && raw.enabled !== false
        && visibility(publication, track).visible;
    }
    function reconcileDeliveryCap(publication: RemoteTrackPublication, outage: Outage, grade: ScreenShareQualityGrade | undefined, now: number) {
      if (grade === "poor") {
        outage.deliveryRecoverySince = undefined;
        if (!outage.deliveryCapActive && setScreenShareDeliveryCap(publication, { width: 1280, height: 720, fps: 30 })) outage.deliveryCapActive = true;
        return;
      }
      if (!outage.deliveryCapActive) return;
      if (grade !== "good") { outage.deliveryRecoverySince = undefined; return; }
      outage.deliveryRecoverySince ??= now;
      if (now - outage.deliveryRecoverySince >= 10_000) {
        setScreenShareDeliveryCap(publication, null);
        outage.deliveryCapActive = false;
        outage.deliveryRecoverySince = undefined;
      }
    }

    async function sampleOne(participant: RemoteParticipant, publication: RemoteTrackPublication) {
      if (cancelled || publication.source !== Track.Source.ScreenShare) return;
      const track = publication.track as RemoteVideoTrack | undefined;
      if (!track || !active(participant, publication, track)) { reset(publication, participant); return; }
      const receiver = track.receiver;
      if (!receiver) { reset(publication, participant); return; }
      if (sampling.has(publication)) return;
      const raw = track.mediaStreamTrack;
      const token = Symbol();
      sampling.set(publication, token);
      sampleOwners.set(publication, participant);
      let report: RTCStatsReport | undefined;
      try {
        try { report = await receiver.getStats(); } catch { /* Transport status remains meaningful when stats are unavailable. */ }
        if (sampling.get(publication) !== token || !active(participant, publication, track) || track.mediaStreamTrack !== raw || track.receiver !== receiver) return;
      }
      finally { if (sampling.get(publication) === token) sampling.delete(publication); }

      const now = performance.now();
      const presented = visibility(publication, track);
      let outage = outages.get(publication);
      const sameOutage = outage?.track === track && outage.raw === raw && outage.receiver === receiver && outage.visibilityGeneration === presented.visibilityGeneration;
      if (outage && sameOutage && now <= outage.lastSampleAt) return;
      if (outage && sameOutage && now - outage.lastSampleAt > SAMPLE_INTERVAL_MS * 3) { reset(publication, participant); return; }
      if (!outage || !sameOutage) {
        if (outage?.deliveryCapActive) setScreenShareDeliveryCap(publication, null);
        outage?.cleanup(); baselines.delete(publication);
        const unmuted = () => { const current = outages.get(publication); if (current?.raw === raw) { current.transportMutedSince = undefined; current.transportMutedMs = 0; } };
        raw.addEventListener?.("unmute", unmuted);
        outage = { track, raw, receiver, visibilityGeneration: presented.visibilityGeneration, lastSampleAt: now, lastTelemetryAt: now,
          transportMutedMs: 0, streamPausedMs: 0, deliveryCapActive: false,
          cleanup: () => raw.removeEventListener?.("unmute", unmuted) };
        outages.set(publication, outage);
      }
      const intervalMs = now - outage.lastSampleAt;
      outage.lastSampleAt = now;
      const streamPaused = track.streamState === Track.StreamState.Paused;
      outage.transportMutedSince = raw.muted ? outage.transportMutedSince ?? now : undefined;
      outage.streamPausedSince = streamPaused ? outage.streamPausedSince ?? now : undefined;
      outage.transportMutedMs = outage.transportMutedSince === undefined ? 0 : now - outage.transportMutedSince;
      outage.streamPausedMs = outage.streamPausedSince === undefined ? 0 : now - outage.streamPausedSince;
      const realUserId = resolveUserId(participant.identity);
      const snap = report ? summariseReceiverReport(report) : null;
      if (!snap) {
        // Do not turn missing RTP into invented zero FPS/bitrate, or discard
        // a real visible transport outage before the first packet has arrived.
        baselines.delete(publication);
        const grade = outage.transportMutedMs >= 2000 || outage.streamPausedMs >= 2000 ? "poor" : undefined;
        reconcileDeliveryCap(publication, outage, grade, now);
        if (grade) useVoiceStore.getState().setScreenShareQualityGrade(realUserId, grade);
        else useVoiceStore.getState().clearScreenShareQualityGrade(realUserId);
        const status = { statsUnavailable: true, transportMuted: raw.muted, transportMutedMs: outage.transportMutedMs, streamPaused, streamPausedMs: outage.streamPausedMs };
        recordScreenShareDiagnostic({ direction: "receiver", trackSid: publication.trackSid, timestamp: now, intervalMs, visible: true, ...status, grade });
        if (now - outage.lastTelemetryAt >= TELEMETRY_INTERVAL_MS) {
          void logOptionalTelemetry("screen_share_receiver_stats", { publisherId: participant.identity, trackSid: publication.trackSid,
            intervalSec: Math.round((now - outage.lastTelemetryAt) / 1000), ...status, quality: grade });
          outage.lastTelemetryAt = now;
        }
        return;
      }
      const previous = baselines.get(publication);
      if (!previous || previous.track !== track || previous.raw !== raw || previous.receiver !== receiver
        || previous.reportIdentity !== snap.reportIdentity || previous.visibilityGeneration !== presented.visibilityGeneration || receiverCountersReset(snap, previous.counters)) {
        const counters = captureReceiverBaseline(snap, now);
        baselines.set(publication, { track, raw, receiver, reportIdentity: snap.reportIdentity, visibilityGeneration: presented.visibilityGeneration, counters, telemetry: counters,
          presentationGeneration: presented.presentationGeneration, presentedFrames: presented.presentedFrames,
          decodeStallMs: 0, presentationStallMs: 0 });
        return;
      }
      if (intervalMs <= 0) return;
      const delta = calculateReceiverDeltas(snap, previous.counters);
      const presentedDelta = presented.presentationGeneration !== undefined && presented.presentationGeneration === previous.presentationGeneration
        && presented.presentedFrames !== undefined && previous.presentedFrames !== undefined && presented.presentedFrames >= previous.presentedFrames
        ? presented.presentedFrames - previous.presentedFrames : undefined;
      previous.decodeStallMs = delta.dReceived !== undefined && delta.dReceived > 0 && delta.dDecoded === 0 ? previous.decodeStallMs + intervalMs : 0;
      previous.presentationStallMs = delta.dDecoded > 0 && presentedDelta === 0 ? previous.presentationStallMs + intervalMs : 0;
      const grade = receiverQualityGrade({ ...delta, freezeMs: delta.dFreezeMs, decodeStallMs: previous.decodeStallMs, presentationStallMs: previous.presentationStallMs, transportMutedMs: outage.transportMutedMs, streamPausedMs: outage.streamPausedMs });
      reconcileDeliveryCap(publication, outage, grade, now);
      const kbps = Math.round(delta.dBytes * 8 / intervalMs);
      const fps = Math.round(delta.dDecoded * 1000 / intervalMs);
      useVoiceStore.getState().setScreenShareQualityGrade(realUserId, grade);
      recordScreenShareDiagnostic({ direction: "receiver", trackSid: publication.trackSid, timestamp: now, intervalMs, visible: true,
        statsUnavailable: false, transportMuted: raw.muted, transportMutedMs: outage.transportMutedMs,
        streamPaused, streamPausedMs: outage.streamPausedMs,
        kbps, fps, frameWidth: snap.frameWidth, frameHeight: snap.frameHeight, framesDecoded: delta.dDecoded, framesReceived: delta.dReceived,
        framesDropped: delta.dDropped, freezeCount: delta.dFreezeCount, freezeMs: delta.dFreezeMs, pauseCount: delta.dPauseCount, pauseMs: delta.dPauseMs,
        jitterBufferDelayMs: delta.jitterBufferDelayMs, packetLossPct: delta.packetLossPct, nackDelta: delta.dNack, firDelta: delta.dFir, pliDelta: delta.dPli,
        decodeMsPerFrame: delta.decodeMsPerFrame, presentedFrames: presentedDelta, presentedFps: presentedDelta === undefined ? undefined : Math.round(presentedDelta * 1000 / intervalMs),
        mediaRttMs: snap.mediaRttMs, candidateProtocol: snap.candidateProtocol, candidateType: snap.candidateType, grade,
        inboundProgress: delta.dBytes > 0, decodedProgress: delta.dDecoded > 0, presentedProgress: presentedDelta === undefined ? undefined : presentedDelta > 0 });
      previous.counters = captureReceiverBaseline(snap, now);
      previous.presentationGeneration = presented.presentationGeneration;
      previous.presentedFrames = presented.presentedFrames;

      const telemetryIntervalMs = now - previous.telemetry.timestamp;
      if (telemetryIntervalMs < TELEMETRY_INTERVAL_MS || now - outage.lastTelemetryAt < TELEMETRY_INTERVAL_MS) return;
      const summary = calculateReceiverDeltas(snap, previous.telemetry);
      previous.telemetry = captureReceiverBaseline(snap, now);
      outage.lastTelemetryAt = now;
      const summaryKbps = Math.round(summary.dBytes * 8 / telemetryIntervalMs);
      const summaryGrade = receiverQualityGrade({ ...summary, freezeMs: summary.dFreezeMs, decodeStallMs: previous.decodeStallMs, presentationStallMs: previous.presentationStallMs, transportMutedMs: outage.transportMutedMs, streamPausedMs: outage.streamPausedMs });
      useVoiceStore.getState().pushScreenShareQualityHistoryPoint(realUserId, { t: Date.now(), grade: summaryGrade, kbps: summaryKbps });
      void logOptionalTelemetry("screen_share_receiver_stats", {
        publisherId: participant.identity, publisherName: participant.name || participant.identity, trackSid: publication.trackSid,
        intervalSec: Math.round(telemetryIntervalMs / 1000), kbps: summaryKbps, fps: Math.round(summary.dDecoded * 1000 / telemetryIntervalMs),
        frameWidth: snap.frameWidth, frameHeight: snap.frameHeight, framesDropped: summary.dDropped, freezeCount: summary.dFreezeCount,
        freezeMs: Math.round(summary.dFreezeMs), pauseCount: summary.dPauseCount, pauseMs: Math.round(summary.dPauseMs), jitterBufferDelayMs: summary.jitterBufferDelayMs,
        packetLossPct: summary.packetLossPct, nackDelta: summary.dNack, firDelta: summary.dFir, pliDelta: summary.dPli, quality: summaryGrade,
        decodeMsPerFrame: summary.decodeMsPerFrame, mediaRttMs: snap.mediaRttMs, candidateProtocol: snap.candidateProtocol, candidateType: snap.candidateType,
        transportMuted: raw.muted,
        streamPaused,
        statsUnavailable: false,
      });
    }
    function sampleAll() { room.remoteParticipants.forEach(participant => participant.trackPublications.forEach(publication => { void sampleOne(participant, publication); })); }
    function unsubscribed(_track: RemoteTrack, publication: RemoteTrackPublication, participant: RemoteParticipant) { reset(publication, participant); }
    function disconnected(participant: RemoteParticipant) {
      for (const [publication, owner] of sampleOwners) if (owner === participant) reset(publication, participant);
      useVoiceStore.getState().clearScreenShareQualityGrade(resolveUserId(participant.identity));
    }
    function trackChanged(publication: TrackPublication, participant: Participant) {
      if (publication.isLocal || participant.isLocal) return;
      const remote = room.remoteParticipants.get(participant.identity);
      if (remote === participant) reset(publication as RemoteTrackPublication, remote);
    }
    function connectionChanged() {
      for (const [publication, participant] of sampleOwners) reset(publication, participant);
      sampling.clear(); baselines.clear(); sampleOwners.clear(); outages.clear();
    }
    function streamChanged(publication: RemoteTrackPublication, state: Track.StreamState) {
      const outage = outages.get(publication);
      if (outage && state === Track.StreamState.Active) { outage.streamPausedSince = undefined; outage.streamPausedMs = 0; }
    }
    room.on(RoomEvent.TrackUnsubscribed, unsubscribed);
    room.on(RoomEvent.ParticipantDisconnected, disconnected);
    room.on(RoomEvent.TrackMuted, trackChanged);
    room.on(RoomEvent.TrackUnmuted, trackChanged);
    room.on(RoomEvent.TrackStreamStateChanged, streamChanged);
    room.on(RoomEvent.ConnectionStateChanged, connectionChanged);
    const offAuthOwner = subscribeAuthOwnerChanges(connectionChanged);
    const offAuthGeneration = subscribeAuthGenerationChanges(connectionChanged);
    sampleAll();
    const handle = setInterval(sampleAll, SAMPLE_INTERVAL_MS);
    return () => {
      cancelled = true; clearInterval(handle); connectionChanged(); offAuthOwner(); offAuthGeneration();
      room.off(RoomEvent.TrackUnsubscribed, unsubscribed);
      room.off(RoomEvent.ParticipantDisconnected, disconnected);
      room.off(RoomEvent.TrackMuted, trackChanged);
      room.off(RoomEvent.TrackUnmuted, trackChanged);
      room.off(RoomEvent.TrackStreamStateChanged, streamChanged);
      room.off(RoomEvent.ConnectionStateChanged, connectionChanged);
    };
  }, [room]);
}
