import { useEffect } from "react";
import { Track, type LocalParticipant, type LocalVideoTrack } from "livekit-client";
import { useVoiceStore } from "../stores/voiceStore";
import { logOptionalTelemetry } from "../api/clientLog";
import { getAuthSessionSnapshot } from "../api/authSessionEvents";
import { recordScreenShareDiagnostic } from "../webrtc/screenShareDiagnostics";
import { ScreenShareSenderStats, summarizePublisherLayers, type PublisherLayerSample } from "../webrtc/screenShareSenderStats";
import type { ScreenShareLimitationReason } from "../stores/slices/voiceScreenShareSlice";

const SAMPLE_MS = 1_000;
const TELEMETRY_MS = 10_000;
const WARNING_MS = 20_000;
const ended = (raw: MediaStreamTrack | undefined) => raw?.readyState === "ended";

function activeSenders(track: LocalVideoTrack): Map<RTCRtpSender, PublisherLayerSample["role"]> {
  const result = new Map<RTCRtpSender, PublisherLayerSample["role"]>();
  if (track.sender) result.set(track.sender, "primary");
  // LiveKit's public collection includes separately negotiated backup senders.
  for (const value of track.simulcastCodecs?.values() ?? []) {
    if (value.sender && !result.has(value.sender)) result.set(value.sender, "backup");
  }
  for (const sender of result.keys()) {
    try {
      const encodings = sender.getParameters().encodings;
      if (sender.transport?.state === "closed" || (encodings?.length && encodings.every(encoding => encoding.active === false))) result.delete(sender);
    } catch { result.delete(sender); }
  }
  return result;
}

/** One-second local diagnosis, ten-second consent-gated telemetry; never adjusts encoders. */
export function useScreenShareStats(localParticipant: LocalParticipant): void {
  const isStreaming = useVoiceStore(s => s.isStreaming);

  useEffect(() => {
    useVoiceStore.getState().setScreenSharePublisherWarning(null);
    if (!isStreaming) return;
    const authScope = getAuthSessionSnapshot();
    const authCurrent = () => {
      const current = getAuthSessionSnapshot();
      return current.ownerId === authScope.ownerId && current.generation === authScope.generation;
    };
    let cancelled = false;
    let inFlight = false;
    let ownedTrack: LocalVideoTrack | undefined;
    let ownedRaw: MediaStreamTrack | undefined;
    let ownedSid: string | undefined;
    const samplers = new Map<RTCRtpSender, ScreenShareSenderStats>();
    let pendingReason: ScreenShareLimitationReason | null = null;
    let pendingSince: number | undefined;
    let lastSampleAt: number | undefined;
    let aggregate = emptyAggregate();

    function emptyAggregate() {
      return { startedAt: performance.now(), durationMs: 0, bitrateTime: 0, fpsTime: 0, fpsDurationMs: 0, framesEncoded: 0,
        nackDelta: 0, firDelta: 0, pliDelta: 0, reasons: new Set<string>() };
    }
    function reset() {
      samplers.clear();
      aggregate = emptyAggregate();
      pendingSince = undefined;
      pendingReason = null;
      lastSampleAt = undefined;
    }

    async function sample() {
      if (cancelled || inFlight || !authCurrent()) return;
      const publication = localParticipant.getTrackPublication(Track.Source.ScreenShare);
      const track = publication?.track as LocalVideoTrack | undefined;
      if (track !== ownedTrack || track?.mediaStreamTrack !== ownedRaw || publication?.trackSid !== ownedSid) {
        ownedTrack = track;
        ownedRaw = track?.mediaStreamTrack;
        ownedSid = publication?.trackSid;
        reset();
        useVoiceStore.getState().setScreenSharePublisherWarning(null);
      }
      if (!track || !ownedSid) return;
      if (ended(ownedRaw) || track.isMuted || track.isUpstreamPaused) {
        reset(); useVoiceStore.getState().setScreenSharePublisherWarning(null); return;
      }
      const senders = activeSenders(track);
      if (!senders.size) { reset(); useVoiceStore.getState().setScreenSharePublisherWarning(null); return; }
      if (samplers.size && (samplers.size !== senders.size || [...samplers.keys()].some(sender => !senders.has(sender)))) reset();
      inFlight = true;
      try {
        const results = await Promise.allSettled([...senders].map(async ([sender, role]) => ({ sender, role, report: await sender.getStats() })));
        const latest = localParticipant.getTrackPublication(Track.Source.ScreenShare);
        if (cancelled || !authCurrent() || !useVoiceStore.getState().isStreaming || latest?.track !== track || latest.trackSid !== ownedSid
          || track.mediaStreamTrack !== ownedRaw || ended(ownedRaw) || track.isMuted || track.isUpstreamPaused) return;
        const currentSenders = activeSenders(track);
        if (senders.size !== currentSenders.size || [...senders.keys()].some(sender => !currentSenders.has(sender))) { reset(); return; }
        if (results.some(result => result.status === "rejected")) { reset(); return; }
        const reports = results.flatMap(result => result.status === "fulfilled" ? [result.value] : []);
        const now = performance.now();
        const layers = reports.flatMap(({ sender, role, report }) => {
          let sampler = samplers.get(sender);
          if (!sampler) { sampler = new ScreenShareSenderStats(); samplers.set(sender, sampler); }
          return sampler.sample(report, now, role);
        });
        if (!layers.length) {
          pendingSince = undefined; lastSampleAt = undefined;
          const anyActiveVideo = reports.some(({ report }) => [...report.values()].some(stat =>
            stat.type === "outbound-rtp" && (stat.kind ?? stat.mediaType) === "video" && stat.active !== false));
          if (!anyActiveVideo) useVoiceStore.getState().setScreenSharePublisherWarning(null);
          return;
        }
        const summary = summarizePublisherLayers(layers);
        recordScreenShareDiagnostic({ direction: "publisher", trackSid: ownedSid, timestamp: now, ...summary, layers });

        // A missing poll cannot establish twenty seconds of continuous trouble.
        if (lastSampleAt !== undefined && now - lastSampleAt > SAMPLE_MS * 2.5) pendingSince = undefined;
        lastSampleAt = now;
        const reason = summary.qualityLimitationReason === "cpu" || summary.qualityLimitationReason === "bandwidth"
          ? summary.qualityLimitationReason : null;
        if (pendingSince === undefined || pendingReason !== reason) { pendingReason = reason; pendingSince = now; }
        if (now - pendingSince >= WARNING_MS && useVoiceStore.getState().screenSharePublisherWarning !== reason) {
          useVoiceStore.getState().setScreenSharePublisherWarning(reason);
        }

        aggregate.durationMs += summary.intervalMs;
        aggregate.bitrateTime += summary.kbps * summary.intervalMs;
        if (summary.fps !== undefined) { aggregate.fpsTime += summary.fps * summary.intervalMs; aggregate.fpsDurationMs += summary.intervalMs; }
        aggregate.framesEncoded += summary.framesEncoded;
        aggregate.nackDelta += summary.nackDelta;
        aggregate.firDelta += summary.firDelta;
        aggregate.pliDelta += summary.pliDelta;
        summary.limitationReasons.forEach(value => aggregate.reasons.add(value));
        if (now - aggregate.startedAt >= TELEMETRY_MS) {
          void logOptionalTelemetry("screen_share_stats", {
            trackSid: ownedSid,
            intervalSec: aggregate.durationMs / 1000,
            kbps: Math.round(aggregate.bitrateTime / aggregate.durationMs),
            fps: aggregate.fpsDurationMs ? Math.round(aggregate.fpsTime / aggregate.fpsDurationMs) : undefined,
            framesEncoded: aggregate.framesEncoded,
            qualityLimitationReason: ["cpu", "bandwidth", "other", "none"].find(value => aggregate.reasons.has(value)),
            limitationReasons: JSON.stringify([...aggregate.reasons]),
            layers: JSON.stringify(layers),
            nackDelta: aggregate.nackDelta, firDelta: aggregate.firDelta, pliDelta: aggregate.pliDelta,
          });
          aggregate = emptyAggregate();
        }
      } catch {
        // Renegotiation can invalidate getStats. Start fresh after missing data.
        if (!cancelled) reset();
      } finally { inFlight = false; }
    }

    void sample();
    const timer = setInterval(() => { void sample(); }, SAMPLE_MS);
    return () => { cancelled = true; clearInterval(timer); };
  }, [isStreaming, localParticipant]);
}
