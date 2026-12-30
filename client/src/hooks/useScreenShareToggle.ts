import { runScreenShareRestart } from "../webrtc/screenShareRestartController";
import { createDesktopScreenShareController } from "../webrtc/desktopScreenShareController";
import { ScreenShareLifecycleController } from "../webrtc/screenShareLifecycleController";
import { createNativeScreenShareController } from "../webrtc/nativeScreenShareController";
/**
 * useScreenShareToggle — drive LiveKit screen share from voiceStore.isStreaming
 * and reflect external stops back into the store.
 *
 * Four effects, all part of the same lifecycle:
 *
 *   1. Forward sync (`toggleScreenShare`): when `isStreaming` flips, start or
 *      stop sharing. Three execution paths:
 *      - Capacitor (iOS/Android): native plugin via a separate LiveKit
 *        connection (ReplayKit on iOS, MediaProjection on Android). Token is
 *        fetched from the server first.
 *      - Electron + audio: video via getDisplayMedia, audio via the native
 *        `audio-capture.exe` WASAPI helper that excludes our own process tree
 *        (this is what prevents screen-share echo). The captured audio track
 *        is then re-published as Track.Source.ScreenShareAudio.
 *      - Browser / Electron-no-audio: standard getDisplayMedia with optional
 *        audio.
 *      If anything throws while starting, we roll the store back to
 *      isStreaming=false AND notify the server via _wsSend so other clients
 *      don't see a phantom share.
 *
 *   2. Capacitor external-stop listener: ReplayKit / MediaProjection allow
 *      the user to stop sharing from the OS UI. We listen for that event and
 *      sync the store + server.
 *
 *   3. LocalTrackUnpublished listener: the desktop "Stop sharing" dialog
 *      (and SFU drops, reconnects) tear the screen-share track down outside
 *      our control. By the time this event fires, the track is already gone,
 *      so it's safe to send is_streaming=false to the server — no phantom
 *      share window for other clients. Suppressed during programmatic
 *      restarts via `isRestartingRef`.
 *
 *   4. Apply resolution, FPS, codec and content-profile changes to the owned
 *      capture. Video-only republishing rebuilds SDK encoding state without
 *      reopening the picker or stopping screen audio.
 *
 * The hook also calls `useSystemAudioCapture()` and holds it in a latest-ref
 * — that consumer was inline in VoiceStateManager.tsx.
 */

import { useEffect, useLayoutEffect, useRef } from "react";
import {
  RoomEvent,
  Track,
  type LocalParticipant,
  type LocalTrackPublication,
  type LocalVideoTrack,
  type Room,
} from "livekit-client";

import {
  useVoiceStore,
  type ScreenShareQuality,
  type ScreenShareFps,
} from "../stores/voiceStore";
import { useServerStore } from "../stores/serverStore";
import { useToastStore } from "../stores/toastStore";
import { useSystemAudioCapture } from "./useSystemAudioCapture";
import { useDisplayInfo } from "./useDisplayInfo";
import { resolveScreenSharePublishDefaults, type ScreenSharePublishDefaults } from "../utils/screenShareProfile";
import { isScreenShareReconfiguring, LiveKitScreenShareUpdater } from "../webrtc/livekitScreenShareUpdate";
import { parkedScreenShareAudio, parkScreenShare, takeParkedScreenShare } from "../webrtc/parkedScreenShare";
import { captureAdmissionSuspended } from "../audio/microphoneAdmission";
import {
  isDesktopShell,
  isCapacitor,
  isMobileBrowser,
  canBrowserScreenShare,
} from "../utils/constants";
import {
  startNativeScreenShare,
  stopNativeScreenShare,
  onNativeScreenShareStopped,
} from "../utils/nativePlugins";
import { getScreenShareToken } from "../api/voice";
import { logToServer } from "../api/clientLog";
import i18n from "../i18n";

function notifyServerStopped() {
  const { _wsSend } = useVoiceStore.getState();
  useVoiceStore.getState().setStreaming(false);
  _wsSend?.("voice_state_update_request", { is_streaming: false });
}

// Symmetric counterpart fired AFTER setScreenShareEnabled succeeds, so the
// is_streaming flag reaches other clients only once an actual track is
// publishable. Does not touch the store — isStreaming was already flipped
// to true at click time so the local hooks could start the publish flow.
function notifyServerStarted() {
  const { _wsSend } = useVoiceStore.getState();
  _wsSend?.("voice_state_update_request", { is_streaming: true });
}

/**
 * Read width/height from a video track. `dimensions` is declared on
 * LocalVideoTrack / RemoteVideoTrack but not on the base Track, so we
 * narrow via kind first and then read the property defensively (in case a
 * future SDK version moves it). Returns null for audio tracks or anything
 * without a populated dimensions object.
 */
function trackDimensions(
  track: Track | null | undefined,
): { width: number; height: number } | null {
  if (!track || track.kind !== Track.Kind.Video) return null;
  const dims = (track as unknown as { dimensions?: { width: number; height: number } }).dimensions;
  if (!dims || typeof dims.width !== "number" || typeof dims.height !== "number") {
    return null;
  }
  return { width: dims.width, height: dims.height };
}

/**
 * Inspect the published ScreenShare track and emit diagnostic rows so the
 * admin panel can tell "publish succeeded with real content" from "publish
 * succeeded with a black/empty capture". Two emissions:
 *
 *   1. Immediate: trackSid, mimeType, muted, current dimensions. At this
 *      point dimensions are typically still 0×0 — the first frame hasn't
 *      arrived yet. The row exists to confirm a TrackPublication was
 *      actually created (a missing row is itself a signal).
 *   2. Deferred (~1500 ms): re-inspect dimensions. Real captures populate
 *      within a few hundred ms; still 0×0 by 1.5 s means the OS returned a
 *      source but no frames flow — common with Windows HW-overlay anti-cheat
 *      (CS2/VAC, Valorant/Vanguard) when WGC isn't enabled, or when the
 *      chosen source is a protected surface (DRM video, secure-input field).
 *
 * All failures swallowed — diagnostic emission must never break the publish.
 */
function logPublishedTrackDetails(
  localParticipant: LocalParticipant,
  branch: ShareBranch,
): void {
  try {
    const pub = localParticipant.getTrackPublication(Track.Source.ScreenShare);
    if (!pub) {
      void logToServer("warn", "screen_share_publish_missing", { branch });
      return;
    }
    const track = pub.track;
    const dims = trackDimensions(track);
    void logToServer("info", "screen_share_publish_details", {
      branch,
      trackSid: pub.trackSid ?? "",
      mimeType: pub.mimeType ?? "",
      muted: track?.isMuted ?? null,
      width: dims?.width ?? 0,
      height: dims?.height ?? 0,
      simulcasted: pub.simulcasted ?? null,
    });

    // Deferred re-check — gives the capture pipeline time to deliver the
    // first frame. 1500 ms picked to be longer than the typical first-frame
    // latency (~300 ms on Windows GDI) but shorter than the user's
    // attention span if they're staring at "why isn't anyone seeing this".
    setTimeout(() => {
      try {
        const laterPub = localParticipant.getTrackPublication(Track.Source.ScreenShare);
        const laterTrack = laterPub?.track;
        const laterDims = trackDimensions(laterTrack);
        const w = laterDims?.width ?? 0;
        const h = laterDims?.height ?? 0;
        const level = w === 0 || h === 0 ? "warn" : "info";
        const message =
          w === 0 || h === 0
            ? "screen_share_publish_no_frames"
            : "screen_share_publish_first_frame";
        void logToServer(level, message, {
          branch,
          trackSid: laterPub?.trackSid ?? "",
          muted: laterTrack?.isMuted ?? null,
          width: w,
          height: h,
        });
      } catch {
        /* swallow — diagnostic only */
      }
    }, 1500);
  } catch (err) {
    void logToServer("warn", "screen_share_publish_inspect_failed", {
      branch,
      error: err instanceof Error ? err.message : String(err),
    });
  }
}

/**
 * Inspect the published ScreenShareAudio track ~1.5 s after publish (once SDP
 * negotiation has settled) and emit the NEGOTIATED Opus parameters. This is the
 * proof-of-fix for "yayın sesi kalitesiz": we want to SEE stereo + DTX-off on
 * the wire, not just request them. Pairs with screen_share_publish_details
 * (video) on the same share session.
 *
 * Key fields:
 *   - opusChannels: 2 ⇒ stereo negotiated (fix working); 1 ⇒ still mono.
 *   - sdpFmtpLine: should contain "stereo=1;sprop-stereo=1" and "usedtx=0".
 *   - settingsChannelCount: what the source MediaStreamTrack reports — often 0
 *     for the Electron WebAudio track, which is exactly why we force stereo at
 *     publish instead of relying on auto-detection.
 *
 * All failures swallowed — diagnostics must never break a publish.
 */
function logPublishedAudioTrackDetails(
  localParticipant: LocalParticipant,
  branch: ShareBranch,
): void {
  setTimeout(() => {
    try {
      const pub = localParticipant.getTrackPublication(Track.Source.ScreenShareAudio);
      const track = pub?.track;
      if (!pub || !track) {
        void logToServer("warn", "screen_share_audio_publish_missing", { branch });
        return;
      }
      // `sender` is on the LocalTrack wrapper but not in the public type — same
      // `as any` escape hatch the receiver-stats and playout hooks use.
      // eslint-disable-next-line @typescript-eslint/no-explicit-any
      const sender = (track as any).sender as RTCRtpSender | undefined;
      const params = sender?.getParameters();
      const opus = params?.codecs?.find((c) => /opus/i.test(c.mimeType));
      const settings = track.mediaStreamTrack?.getSettings?.() as
        | { channelCount?: number }
        | undefined;
      void logToServer("info", "screen_share_audio_publish_details", {
        branch,
        trackSid: pub.trackSid ?? "",
        mimeType: opus?.mimeType ?? pub.mimeType ?? "",
        opusChannels: opus?.channels ?? 0,
        sdpFmtpLine: opus?.sdpFmtpLine ?? "",
        maxBitrate: params?.encodings?.[0]?.maxBitrate ?? 0,
        settingsChannelCount: settings?.channelCount ?? 0,
      });
    } catch (err) {
      void logToServer("warn", "screen_share_audio_publish_inspect_failed", {
        branch,
        error: err instanceof Error ? err.message : String(err),
      });
    }
  }, 1500);
}

/**
 * Which start/stop branch a given screen-share lifecycle should take.
 * Pulled out of the toggle effect so the restart watcher can recompute
 * the branch at restart time without duplicating the if/else cascade.
 */
type ShareBranch = "capacitor" | "electron-audio" | "browser";

function computeShareBranch(): ShareBranch {
  if (isCapacitor()) return "capacitor";
  // The picker can change audio intent while video capture is pending.
  if (isDesktopShell()) return "electron-audio";
  return "browser";
}

export function useScreenShareToggle(
  room: Room,
  localParticipant: LocalParticipant,
  initialSyncDoneRef: React.RefObject<boolean>,
): void {
  const isStreaming = useVoiceStore((s) => s.isStreaming);
  // Subscribed so Effect 4 re-runs when the user picks a new value in the
  // ScreenShareQualityPopup. Effect 1 doesn't depend on these — they're
  // read fresh from getState() at start time.
  const screenShareQuality = useVoiceStore((s) => s.screenShareQuality);
  const screenShareFps = useVoiceStore((s) => s.screenShareFps);
  const screenShareLowLatency = useVoiceStore((s) => s.screenShareLowLatency);
  const screenShareMode = useVoiceStore((s) => s.screenShareMode);

  // Monitor metrics — used to resolve the "native"/-1 sentinels in
  // (quality, fps) into concrete numbers at publish time. Held in a ref
  // so the toggle effect picks up the latest value without re-subscribing.
  const display = useDisplayInfo();
  const displayRef = useRef(display);
  useLayoutEffect(() => {
    displayRef.current = display;
  });

  const screenUpdaterRef = useRef<LiveKitScreenShareUpdater | null>(null);
  const lifecycleRef = useRef(new ScreenShareLifecycleController());
  const nativeControllerRef = useRef<ReturnType<typeof createNativeScreenShareController> | null>(null);

  // Native Electron audio capture — excludes our own process tree to prevent
  // screen-share echo. Held in a latest-ref so the toggle effect doesn't
  // re-register on every mount of the underlying capture hook.
  const systemAudioCapture = useSystemAudioCapture(localParticipant);
  const systemAudioCaptureRef = useRef(systemAudioCapture);
  useLayoutEffect(() => {
    systemAudioCaptureRef.current = systemAudioCapture;
  });

  // The publication of the WASAPI-captured audio track (Electron path only).
  const customAudioPubRef = useRef<LocalTrackPublication | null>(null);

  // Restart machinery — see Effect 4 and `runRestart`.
  //   prevSettingsRef: last (q, fps) we observed. null on first mount so we
  //     can distinguish "initial hydration from localStorage" from a real
  //     user change.
  //   restartGenRef: monotonic counter bumped on every quality/fps change.
  //     Every async branch inside `runRestart` bails out if its captured gen
  //     is stale, so a newer change supersedes an in-flight restart cleanly.
  //   restartTimerRef: pending debounce timer id, or null.
  //   isRestartingRef: true while a programmatic stop+start cycle is in
  //     flight. Read by Effect 3 to suppress the LocalTrackUnpublished →
  //     notifyServerStopped path during our own stop call.
  const prevSettingsRef = useRef<{
    q: ScreenShareQuality;
    fps: ScreenShareFps;
  } | null>(null);
  const restartGenRef = useRef(0);
  const restartTimerRef = useRef<number | null>(null);
  const isRestartingRef = useRef(false);

  function retireRestart() {
    ++restartGenRef.current;
    isRestartingRef.current = false;
  }

  function updatePublishedShare(updater: LiveKitScreenShareUpdater) {
    const state = useVoiceStore.getState();
    const settings = isMobileBrowser()
      ? { ...state, screenShareQuality: "720p", screenShareFps: 30 }
      : state;
    // A remounted owner has no metrics until they reload. Resolving "Max"/"native"
    // without them would republish an adopted share at the wrong rate and size.
    const display = displayRef.current ?? updater.display;
    const opts = resolveScreenSharePublishDefaults(settings, display);
    return updater.update({ settings, publish: opts.screenSharePublish,
      contentHint: opts.screenShareCapture.contentHint, display }).then(applied => {
        if (screenUpdaterRef.current === updater && !updater.active && useVoiceStore.getState().isStreaming) notifyServerStopped();
        return applied;
      });
  }

  function reportUpdateFailure(updater: LiveKitScreenShareUpdater, error: unknown) {
    if (screenUpdaterRef.current !== updater) return;
    void logToServer("warn", "screen_share_update_failed", { error: error instanceof Error ? error.message : String(error) });
    useToastStore.getState().addToast("error", i18n.t("screenShareQualityFailed", { ns: "voice" }), 6000);
    if (!updater.active) notifyServerStopped();
  }

  function ownPublishedShare(
    q: ScreenShareQuality, fps: ScreenShareFps, opts: ScreenSharePublishDefaults, shouldCancel: () => boolean,
  ) {
    const track = localParticipant.getTrackPublication(Track.Source.ScreenShare)?.track as LocalVideoTrack | undefined;
    if (!track || shouldCancel() || track.mediaStreamTrack.readyState === "ended") return false;
    if (screenUpdaterRef.current?.track === track) return true;
    const state = useVoiceStore.getState();
    const channelId = state.currentVoiceChannelId;
    const updater: LiveKitScreenShareUpdater = new LiveKitScreenShareUpdater(localParticipant, track,
      (): boolean => !shouldCancel() && screenUpdaterRef.current === updater && useVoiceStore.getState().isStreaming
        && useVoiceStore.getState().currentVoiceChannelId === channelId,
      { settings: { ...state, screenShareQuality: q, screenShareFps: fps },
        publish: { ...opts.screenSharePublish, source: Track.Source.ScreenShare, stream: track.publishOptions?.stream },
        contentHint: opts.screenShareCapture.contentHint, display: displayRef.current });
    screenUpdaterRef.current = updater;
    track.mediaStreamTrack.addEventListener("ended", () => {
      if (screenUpdaterRef.current === updater && useVoiceStore.getState().isStreaming) notifyServerStopped();
    }, { once: true });
    // Apply preferences changed while the source picker or publication was pending.
    void updatePublishedShare(updater).catch(error => reportUpdateFailure(updater, error));
    return true;
  }

  function desktopController() {
    return createDesktopScreenShareController({
      localParticipant,
      getSettings: () => useVoiceStore.getState(),
      getDisplay: () => displayRef.current,
      isMobileBrowser,
      canBrowserScreenShare,
      ownPublishedShare,
      startAudio: current => systemAudioCaptureRef.current.start(current),
      setAudioPublication: publication => { customAudioPubRef.current = publication; },
      releaseOwnedShare: () => {
        const updater = screenUpdaterRef.current;
        screenUpdaterRef.current = null;
        updater?.dispose();
        const audio = customAudioPubRef.current ?? localParticipant.getTrackPublication(Track.Source.ScreenShareAudio);
        customAudioPubRef.current = null;
        return audio;
      },
      stopAudio: () => systemAudioCaptureRef.current.stop(),
      unsupported: () => useToastStore.getState().addToast("error", i18n.t("screenShareNotSupported", { ns: "voice" }), 6000),
      started: notifyServerStarted,
      stopped: notifyServerStopped,
      logVideo: branch => logPublishedTrackDetails(localParticipant, branch),
      logAudio: branch => logPublishedAudioTrackDetails(localParticipant, branch),
      log: logToServer,
    });
  }
  // ──────────────────────────────────────────────────────────────────────
  // Shared start/stop helpers used by Effect 1 AND `runRestart`.
  //
  // Defined as inner functions so they close over the latest-refs above.
  // They throw on failure; the caller is responsible for catching and
  // surfacing user feedback via handleStartFailure().
  // ──────────────────────────────────────────────────────────────────────

  async function startShareInternal(
    branch: ShareBranch,
    ssq: ScreenShareQuality,
    ssFps: ScreenShareFps,
    shouldCancel: () => boolean,
  ): Promise<void> {
    if (shouldCancel()) return;
    const streamName = `screenshare-${crypto.randomUUID()}`;
    // Diagnostic — record the publish attempt with every input that
    // could influence the encode path. Captured BEFORE the branch so a
    // crash mid-branch still has the attempt row to correlate against.
    const ss = useVoiceStore.getState();
    const attemptStart = Date.now();
    void logToServer("info", "screen_share_attempt", {
      branch,
      quality: ssq,
      fps: ssFps,
      audio: ss.screenShareAudio,
      lowLatency: ss.screenShareLowLatency,
      codec: ss.screenShareLowLatency ? "h264" : "vp9",
      showCursor: ss.screenShareShowCursor,
      displayWidth: displayRef.current?.width ?? 0,
      displayHeight: displayRef.current?.height ?? 0,
      refreshRate: displayRef.current?.refreshRate ?? 0,
      monitorCount: displayRef.current?.monitorCount ?? 0,
    });

    // Diagnostic — survive-the-tick check. Yield the event loop once and
    // emit a second log. If `attempt` reaches the server but `attempt_post`
    // never does, the renderer died inside the picker IPC queue (the
    // documented Windows-elevated-process hang path in screen-picker.ts)
    // before getDisplayMedia even returned. If both rows land but
    // `publish_details` doesn't, the crash is inside setScreenShareEnabled.
    await new Promise<void>((resolve) => setTimeout(resolve, 0));
    if (shouldCancel()) return;
    void logToServer("info", "screen_share_attempt_post", {
      branch,
      msSinceAttempt: Date.now() - attemptStart,
    });

    if (branch === "capacitor") {
      const controller = createNativeScreenShareController({
        getServerId: () => useServerStore.getState().activeServerId,
        getChannelId: () => useVoiceStore.getState().currentVoiceChannelId,
        getToken: getScreenShareToken,
        start: startNativeScreenShare,
        stop: stopNativeScreenShare,
        tokenFailed: error => {
          console.error("[useScreenShareToggle] Failed to get screen share token:", error);
          void logToServer("warn", "screen_share_token_failed", { branch, error: error ?? "unknown" });
          notifyServerStopped();
        },
        channelChanged: () => {
          console.warn("[useScreenShareToggle] Discarding screen share token — voice channel changed during fetch");
        },
        started: () => {
          notifyServerStarted();
          void logToServer("info", "screen_share_success", { branch, durationMs: Date.now() - attemptStart });
        },
      });
      nativeControllerRef.current = controller;
      await controller.start(shouldCancel);
    } else {
      await desktopController().start(branch, ssq, ssFps, streamName, attemptStart, ss.screenShareAudio, shouldCancel);
    }
  }

  async function stopShareInternal(branch: ShareBranch): Promise<void> {
    if (branch === "capacitor") {
      const controller = nativeControllerRef.current;
      nativeControllerRef.current = null;
      if (controller) await controller.stop();
      else await stopNativeScreenShare();
    } else {
      await desktopController().stop();
    }
  }

  function handleStartFailure(err: unknown): void {
    // NotAllowedError = user cancelled the browser permission prompt.
    // That's a normal "I changed my mind" path — no toast, just
    // rollback the streaming flag silently.
    const isCancellation =
      err instanceof Error &&
      (err.name === "NotAllowedError" || err.name === "AbortError");
    if (!isCancellation) {
      useToastStore.getState().addToast(
        "error",
        i18n.t("screenShareFailed", { ns: "voice" }),
        6000,
      );
    }
    // Failure log — pair against the attempt log via userId + timestamp
    // on the admin side. Cancellations are info-level since they're
    // not a bug; everything else is warn so it stands out.
    const errName = err instanceof Error ? err.name : typeof err;
    const errMsg = err instanceof Error ? err.message : String(err);
    const errStack =
      err instanceof Error && err.stack ? err.stack.slice(0, 1024) : "";
    void logToServer(isCancellation ? "info" : "warn", "screen_share_failure", {
      isCancellation,
      errorName: errName,
      errorMessage: errMsg,
      errorStack: errStack,
    });
    notifyServerStopped();
  }

  /** Owner teardown. A share interrupted only by an admission suspension
   * (SDK reconnect, E2EE key rotation) keeps its captured source for the
   * remounted owner; every other teardown stops it. */
  function releaseOrParkShare() {
    const updater = screenUpdaterRef.current;
    screenUpdaterRef.current = null;
    const state = useVoiceStore.getState();
    const channelId = state.currentVoiceChannelId;
    const park = !!updater && updater.isSuspended && state.isStreaming && captureAdmissionSuspended(localParticipant)
      && localParticipant.getTrackPublication(Track.Source.ScreenShare)?.track === updater.track;
    // Electron native audio retires with admission and is republished on adoption.
    const nativeAudio = customAudioPubRef.current;
    const audio = nativeAudio ?? localParticipant.getTrackPublication(Track.Source.ScreenShareAudio);
    customAudioPubRef.current = null;
    systemAudioCaptureRef.current.stop();
    const keepAudio = park && !nativeAudio && audio?.track ? audio : null;
    if (park) {
      parkScreenShare(localParticipant, updater, keepAudio, {
        wanted: () => { const current = useVoiceStore.getState(); return current.isStreaming && current.currentVoiceChannelId === channelId; },
        subscribe: changed => useVoiceStore.subscribe(changed),
        lost: () => {
          const current = useVoiceStore.getState();
          if (current.isStreaming && current.currentVoiceChannelId === channelId) notifyServerStopped();
        },
      });
    } else {
      updater?.dispose();
    }
    // Video may already be temporarily unpublished. Stop its audio explicitly;
    // the SDK's setScreenShareEnabled(false) only finds audio via a video pub.
    // A second cleanup of the same unmount must not retire audio it just parked.
    if (audio?.track && audio !== keepAudio && audio !== parkedScreenShareAudio(localParticipant)) {
      audio.track.mediaStreamTrack.enabled = false;
      audio.track.stop();
      void localParticipant.unpublishTrack(audio.track).catch(() => {});
    }
  }

  // Effect 0: adopt a share parked by the previous owner. Runs before the
  // forward sync so a still-requested share is never re-picked.
  useEffect(() => {
    const parked = takeParkedScreenShare(localParticipant);
    if (!parked) return;
    const { updater } = parked;
    const state = useVoiceStore.getState();
    const channelId = state.currentVoiceChannelId;
    const adopted = state.isStreaming
      && localParticipant.getTrackPublication(Track.Source.ScreenShare)?.track === updater.track
      && updater.resume(() => screenUpdaterRef.current === updater && useVoiceStore.getState().isStreaming
        && useVoiceStore.getState().currentVoiceChannelId === channelId);
    if (!adopted) {
      updater.dispose();
      if (state.isStreaming) notifyServerStopped();
      return;
    }
    screenUpdaterRef.current = updater;
    updater.track.mediaStreamTrack.addEventListener("ended", () => {
      if (screenUpdaterRef.current === updater && useVoiceStore.getState().isStreaming) notifyServerStopped();
    }, { once: true });
    // The server may have cleared is_streaming while this client reconnected.
    notifyServerStarted();
    void logToServer("info", "screen_share_resumed", { branch: computeShareBranch() });
    void updatePublishedShare(updater).catch(error => reportUpdateFailure(updater, error));
    const stream = updater.track.publishOptions?.stream;
    if (computeShareBranch() === "electron-audio" && stream) {
      void desktopController().resumeAudio(stream, () => screenUpdaterRef.current !== updater || !updater.active)
        .catch(error => logToServer("warn", "screen_share_audio_resume_failed", { error: error instanceof Error ? error.message : String(error) }));
    }
    return releaseOrParkShare;
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [localParticipant]);

  // Effect 1: forward sync — drive LiveKit from store.isStreaming.
  useEffect(() => {
    if (!initialSyncDoneRef.current) return;

    const transition = lifecycleRef.current.transition({
      streaming: isStreaming,
      start: async shouldCancel => {
        const { screenShareQuality: ssq, screenShareFps: ssFps } = useVoiceStore.getState();
        await startShareInternal(computeShareBranch(), ssq, ssFps, shouldCancel);
      },
      stop: () => stopShareInternal(computeShareBranch()),
      failed: (err: unknown) => {
        console.error("[useScreenShareToggle] Failed to toggle screen share:", err);
        if (isStreaming) handleStartFailure(err);
      },
    });

    return () => {
      transition.cancel();
      releaseOrParkShare();
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [isStreaming, localParticipant, initialSyncDoneRef]);

  // Effect 2: Capacitor — listen for native-side external stops.
  // Track is already torn down by the native side at this point, so the
  // server notification is safe (no phantom-share window).
  useEffect(() => {
    if (!isCapacitor()) return;

    let removeListener: (() => void) | null = null;
    let retired = false;

    void onNativeScreenShareStopped(() => {
      if (retired) return;
      const { isStreaming: currentlyStreaming } = useVoiceStore.getState();
      if (currentlyStreaming) {
        notifyServerStopped();
      }
    }).then((cleanup) => {
      if (retired) cleanup();
      else removeListener = cleanup;
    }).catch(() => {
      console.warn("[screenShare] Could not listen for native screen share stops");
    });

    return () => {
      retired = true;
      removeListener?.();
    };
  }, []);

  // Effect 3: detect external stops on desktop/browser.
  // The OS-level "Stop sharing" dialog, SFU drops, reconnects — all surface
  // here as LocalTrackUnpublished. Track is already gone by the time the
  // event fires, so notifying the server is safe.
  //
  // Suppressed during programmatic restarts: when `runRestart` calls
  // setScreenShareEnabled(false) the SDK fires LocalTrackUnpublished, which
  // would otherwise race the start phase and flip `isStreaming` to false.
  useEffect(()=>{
    if(systemAudioCapture.isCapturing)return;
    const publication=customAudioPubRef.current;
    if(!publication)return;
    customAudioPubRef.current=null;
    if(publication.track)void localParticipant.unpublishTrack(publication.track).catch(()=>{});
  },[systemAudioCapture.isCapturing,localParticipant]);
  useEffect(() => {
    function handleLocalTrackUnpublished(pub: LocalTrackPublication) {
      if(pub.source===Track.Source.ScreenShareAudio){
        if(customAudioPubRef.current===pub){customAudioPubRef.current=null;systemAudioCaptureRef.current.stop();}
        return;
      }
      if (pub.source !== Track.Source.ScreenShare) return;
      if (isScreenShareReconfiguring(pub.track)) return;
      if (isRestartingRef.current) return;
      // An old cancelled picker may finish while a newer start is queued.
      // Its cleanup must never flip the new share's requested state off.
      if (!screenUpdaterRef.current || screenUpdaterRef.current.track !== pub.track) return;
      const { isStreaming: streaming } = useVoiceStore.getState();
      if (streaming) {
        notifyServerStopped();
      }
    }

    room.on(RoomEvent.LocalTrackUnpublished, handleLocalTrackUnpublished);
    return () => {
      room.off(RoomEvent.LocalTrackUnpublished, handleLocalTrackUnpublished);
    };
  }, [room]);

  async function runRestart(
    myGen: number,
    oldVals: { q: ScreenShareQuality; fps: ScreenShareFps },
    newVals: { q: ScreenShareQuality; fps: ScreenShareFps },
  ): Promise<void> {
    const branch = computeShareBranch();
    await runScreenShareRestart({
      isCurrent: () => myGen === restartGenRef.current,
      isStreaming: () => useVoiceStore.getState().isStreaming,
      getChannelId: () => useVoiceStore.getState().currentVoiceChannelId,
      setRestarting: value => { isRestartingRef.current = value; },
      beforeRestart: () => {
        void logToServer("info", "screen_share_restart", {
          trigger: oldVals.q !== newVals.q ? "quality" : "fps",
          oldQuality: oldVals.q, newQuality: newVals.q,
          oldFps: oldVals.fps, newFps: newVals.fps, branch,
        });
      },
      stop: () => stopShareInternal(branch),
      start: shouldCancel => startShareInternal(branch, newVals.q, newVals.fps, shouldCancel),
      failed: err => {
        console.error("[useScreenShareToggle] Restart failed:", err);
        handleStartFailure(err);
      },
    });
  }
  // Effect 4: restart watcher.
  //
  // Fires when screenShareQuality or screenShareFps changes. Debounces 350 ms
  // so a 720p→1080p→1440p click run results in ONE restart with the final
  // values rather than three nested restarts. Skips:
  //   - first run (initial hydration from localStorage)
  //   - changes while the user isn't currently sharing
  //   - changes that match the previous value (defensive)
  //
  // Cancellation: `restartGenRef` is bumped on every change. The async body
  // re-checks the generation after every await and bails if a newer change
  // has landed — so rapid clicks don't pile up restart bodies.
  useEffect(() => {
    if (!initialSyncDoneRef.current) return;

    if (!isCapacitor()) {
      const updater = screenUpdaterRef.current;
      if (!updater || !useVoiceStore.getState().isStreaming) return;
      const timer = window.setTimeout(() => {
        void updatePublishedShare(updater).catch(error => reportUpdateFailure(updater, error));
      }, 200);
      return () => window.clearTimeout(timer);
    }

    // First mount: record the current (q, fps) without triggering a restart.
    // This skips the "load from localStorage" hydration path.
    if (prevSettingsRef.current === null) {
      prevSettingsRef.current = { q: screenShareQuality, fps: screenShareFps };
      return;
    }

    const prev = prevSettingsRef.current;
    if (prev.q === screenShareQuality && prev.fps === screenShareFps) return;

    const next: { q: ScreenShareQuality; fps: ScreenShareFps } = {
      q: screenShareQuality,
      fps: screenShareFps,
    };
    prevSettingsRef.current = next;

    // Only restart if the user is actively sharing right now.
    if (!useVoiceStore.getState().isStreaming) return;

    // Bump generation so any in-flight restart from the previous click bails
    // at its next await checkpoint.
    const myGen = ++restartGenRef.current;

    if (restartTimerRef.current !== null) {
      window.clearTimeout(restartTimerRef.current);
      restartTimerRef.current = null;
    }

    restartTimerRef.current = window.setTimeout(() => {
      restartTimerRef.current = null;
      void runRestart(myGen, prev, next);
    }, 350);

    return () => {
      retireRestart();
      if (restartTimerRef.current !== null) {
        window.clearTimeout(restartTimerRef.current);
        restartTimerRef.current = null;
      }
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [screenShareQuality, screenShareFps, screenShareLowLatency, screenShareMode, display, localParticipant, initialSyncDoneRef]);
}
