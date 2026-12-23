/**
 * In-room voice control bar for the redesigned shell.
 *
 * Same actions as the dock (mic, deafen, camera, screen share, noise
 * reduction, leave) through the same handlers, so the dock and this bar
 * never disagree. Rendered inside the voice stage; CSS decides the layout:
 * below the tiles when nobody shows video, over the bottom of the video
 * otherwise. While video shows, the bar fades out after 3 s without
 * pointer or keyboard activity in the room (pointer devices only, never
 * while a control has focus).
 */

import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { useVoiceStore } from "../../stores/voiceStore";
import { useMicrophoneCaptureViewStore } from "../../stores/microphoneCaptureViewStore";

export const CONTROLS_IDLE_MS = 3000;

export type VoiceRoomControlHandlers = {
  onToggleMute: () => void;
  onToggleDeafen: () => void;
  onToggleScreenShare: () => void;
  onDisconnect: () => void;
};

const icon = { width: 20, height: 20, viewBox: "0 0 24 24", fill: "none", stroke: "currentColor", strokeWidth: 2, strokeLinecap: "round" as const, strokeLinejoin: "round" as const, "aria-hidden": true };

export default function VoiceRoomControls({ onToggleMute, onToggleDeafen, onToggleScreenShare, onDisconnect }: VoiceRoomControlHandlers) {
  const { t } = useTranslation("voice");
  const ref = useRef<HTMLDivElement>(null);
  const [idle, setIdle] = useState(false);

  const channelId = useVoiceStore((s) => s.currentVoiceChannelId);
  const joinGeneration = useVoiceStore((s) => s._joinGeneration ?? 0);
  const isMuted = useVoiceStore((s) => s.isMuted);
  const isDeafened = useVoiceStore((s) => s.isDeafened);
  const muteBeforeDeafen = useVoiceStore((s) => s.muteBeforeDeafen);
  const isStreaming = useVoiceStore((s) => s.isStreaming);
  const isCameraEnabled = useVoiceStore((s) => s.isCameraEnabled);
  const setCameraEnabled = useVoiceStore((s) => s.setCameraEnabled);
  const noiseReduction = useVoiceStore((s) => s.noiseReduction);
  const setNoiseReduction = useVoiceStore((s) => s.setNoiseReduction);
  const captureView = useMicrophoneCaptureViewStore((s) => s.view);

  // Same mute state and wording as the dock (server voice only; group-call
  // controls never reach a server voice room).
  const captureFailed = captureView?.channelId === channelId && captureView.joinGeneration === joinGeneration && captureView.failed;
  const muted = isMuted || captureFailed;
  const muteLabel = isDeafened
    ? t((muteBeforeDeafen ?? true) ? "unmuteAfterUndeafen" : "muteAfterUndeafen")
    : t(isMuted ? "unmute" : "mute");

  // Any activity in the room wakes the bar and restarts the idle timer.
  useEffect(() => {
    const stage = ref.current?.parentElement;
    if (!stage) return;
    let timer = window.setTimeout(() => setIdle(true), CONTROLS_IDLE_MS);
    const wake = () => {
      setIdle(false);
      window.clearTimeout(timer);
      timer = window.setTimeout(() => setIdle(true), CONTROLS_IDLE_MS);
    };
    const events = ["pointermove", "pointerdown", "keydown", "focusin"] as const;
    for (const name of events) stage.addEventListener(name, wake);
    return () => {
      window.clearTimeout(timer);
      for (const name of events) stage.removeEventListener(name, wake);
    };
  }, []);

  return (
    <div ref={ref} className={`voice-room-controls${idle ? " is-idle" : ""}`} role="toolbar" aria-label={t("voiceRoomControls")}>
      <button type="button" className={`vrc-btn${muted ? " is-off" : ""}`} onClick={onToggleMute} aria-pressed={muted} aria-label={muteLabel} title={muteLabel}>
        <svg {...icon}><rect x="9" y="2" width="6" height="12" rx="3" /><path d="M5 10a7 7 0 0 0 14 0M12 17v4" />{muted && <path d="m3 3 18 18" />}</svg>
      </button>
      <button type="button" className={`vrc-btn${isDeafened ? " is-off" : ""}`} onClick={onToggleDeafen} aria-pressed={isDeafened} aria-label={t(isDeafened ? "undeafen" : "deafen")} title={t(isDeafened ? "undeafen" : "deafen")}>
        <svg {...icon}><path d="M3 18v-6a9 9 0 0 1 18 0v6" /><path d="M21 19a2 2 0 0 1-2 2h-1v-6h3zM3 19a2 2 0 0 0 2 2h1v-6H3z" />{isDeafened && <path d="m3 3 18 18" />}</svg>
      </button>
      <button type="button" className={`vrc-btn${isCameraEnabled ? " is-on" : ""}`} onClick={() => setCameraEnabled(!isCameraEnabled)} aria-pressed={isCameraEnabled} aria-label={t(isCameraEnabled ? "cameraOff" : "cameraOn")} title={t(isCameraEnabled ? "cameraOff" : "cameraOn")}>
        <svg {...icon}><rect x="2" y="6" width="14" height="12" rx="2" /><path d="m16 10 6-3v10l-6-3" />{!isCameraEnabled && <path d="m2 2 20 20" />}</svg>
      </button>
      <button type="button" className={`vrc-btn${isStreaming ? " is-on" : ""}`} onClick={onToggleScreenShare} aria-pressed={isStreaming} aria-label={t(isStreaming ? "stopScreenShare" : "screenShare")} title={t(isStreaming ? "stopScreenShare" : "screenShare")}>
        <svg {...icon}><rect x="3" y="4" width="18" height="12" rx="2" /><path d="M8 20h8M12 16v4" /></svg>
      </button>
      <button type="button" className="vrc-btn vrc-text" onClick={() => setNoiseReduction(!noiseReduction)} role="switch" aria-checked={noiseReduction} title={t(noiseReduction ? "noiseReductionOn" : "noiseReductionOff")}>
        {t("noiseReduction")}
      </button>
      <button type="button" className="vrc-btn vrc-leave" onClick={onDisconnect} aria-label={t("endCall")} title={t("endCall")}>
        <svg {...icon}><path d="M3 3l18 18" /><path d="M10.7 13.3a10 10 0 0 1-2.2-3.1l1.8-1.8-2-5H5a2 2 0 0 0-2 2 17 17 0 0 0 4.5 10" /></svg>
      </button>
    </div>
  );
}
