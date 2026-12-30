/**
 * IncomingCallOverlay — Incoming call notification overlay.
 *
 * Mounted at AppLayout level, visible when incomingCall !== null.
 * 30s timeout auto-declines (handled in useP2PCall hook).
 *
 * The ringtone honours the user's sound settings (Faz E bugfix): it does not
 * start in DND / invisible mode or when join/leave sounds are turned off —
 * the overlay and its buttons still show — and its gain follows the
 * accessibility notification volume.
 */

import { useEffect, useRef } from "react";
import { useTranslation } from "react-i18next";
import { useP2PCallStore } from "../../stores/p2pCallStore";
import { useAuthStore } from "../../stores/authStore";
import { useVoiceStore } from "../../stores/voiceStore";
import { useAccessibilityStore } from "../../stores/accessibilityStore";
import { getAuthGeneration } from "../../api/client";
import { useVoiceShortcutAction } from "../../hooks/useVoiceShortcutAction";
import Avatar from "../shared/Avatar";
import { getNotificationPreferences } from "../../utils/notificationPreferences";

/** DND / invisible, the "sounds off" switch and a zero volume silence the ringtone. */
function shouldRing(): boolean {
  const notificationPrefs = getNotificationPreferences();
  if (notificationPrefs.muteAllSounds || !notificationPrefs.incomingCallSound) return false;
  const manualStatus = useAuthStore.getState().manualStatus;
  if (manualStatus === "dnd" || manualStatus === "offline") return false;
  if (useVoiceStore.getState().soundsEnabled === false) return false;
  return useAccessibilityStore.getState().notificationSoundVolume > 0;
}

/**
 * Plays a ringtone via Web Audio API oscillators (440Hz + 554Hz, 1s on / 1s off).
 * `volume01` scales the base gain (0.15). Returns a stop function to call
 * when the overlay closes.
 */
async function playRingtone(volume01: number): Promise<() => void> {
  try {
    const ctx = new AudioContext();

    if (ctx.state === "suspended") {
      await ctx.resume();
    }

    const gainNode = ctx.createGain();
    gainNode.gain.value = 0.15 * Math.min(1, Math.max(0, volume01));
    gainNode.connect(ctx.destination);

    let isPlaying = true;
    let osc1: OscillatorNode | null = null;
    let osc2: OscillatorNode | null = null;
    let timeout: ReturnType<typeof setTimeout>;

    function ring() {
      if (!isPlaying) return;

      osc1 = ctx.createOscillator();
      osc2 = ctx.createOscillator();
      osc1.frequency.value = 440;
      osc2.frequency.value = 554;
      osc1.connect(gainNode);
      osc2.connect(gainNode);
      osc1.start();
      osc2.start();

      timeout = setTimeout(() => {
        osc1?.stop();
        osc2?.stop();
        timeout = setTimeout(ring, 1000);
      }, 1000);
    }

    ring();

    return () => {
      isPlaying = false;
      clearTimeout(timeout);
      osc1?.stop();
      osc2?.stop();
      // The ringtone is already silent; a failed close only delays cleanup.
      void ctx.close().catch(() => {});
    };
  } catch {
    return () => {};
  }
}

function IncomingCallOverlay() {
  const { t } = useTranslation("common");
  const incomingCall = useP2PCallStore((s) => s.incomingCall);
  const acceptCall = useP2PCallStore((s) => s.acceptCall);
  const declineCall = useP2PCallStore((s) => s.declineCall);
  const currentUserId = useAuthStore((s) => s.user?.id);
  const stopRingtoneRef = useRef<(() => void) | null>(null);
  const pendingShortcutCallRef = useRef<string | null>(null);
  const pendingShortcutTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const authGeneration = getAuthGeneration();

  useEffect(() => {
    pendingShortcutCallRef.current = null;
    if (pendingShortcutTimerRef.current) clearTimeout(pendingShortcutTimerRef.current);
    pendingShortcutTimerRef.current = null;
    return () => {
      if (pendingShortcutTimerRef.current) clearTimeout(pendingShortcutTimerRef.current);
    };
  }, [incomingCall?.id]);

  function handleShortcutAction(action: "answer" | "reject"): boolean {
    const currentUser = useAuthStore.getState().user?.id;
    const currentCall = useP2PCallStore.getState().incomingCall;
    if (!currentUserId || currentUser !== currentUserId || getAuthGeneration() !== authGeneration ||
        !incomingCall || !currentCall || currentCall.id !== incomingCall.id || currentCall.receiver_id !== currentUser) return false;
    if (pendingShortcutCallRef.current === currentCall.id) return false;
    const { _sendWS } = useP2PCallStore.getState();
    if (!_sendWS) return false;
    pendingShortcutCallRef.current = currentCall.id;
    pendingShortcutTimerRef.current = setTimeout(() => {
      if (pendingShortcutCallRef.current === currentCall.id) pendingShortcutCallRef.current = null;
      pendingShortcutTimerRef.current = null;
    }, 3000);
    try {
      if (action === "answer") useP2PCallStore.getState().acceptCall(currentCall.id);
      else useP2PCallStore.getState().declineCall(currentCall.id);
    } catch {
      if (pendingShortcutCallRef.current === currentCall.id) pendingShortcutCallRef.current = null;
      if (pendingShortcutTimerRef.current) clearTimeout(pendingShortcutTimerRef.current);
      pendingShortcutTimerRef.current = null;
      return false;
    }
    return true;
  }

  useVoiceShortcutAction("incoming-call-answer", () => handleShortcutAction("answer"));
  useVoiceShortcutAction("incoming-call-reject", () => handleShortcutAction("reject"));

  // Start/stop ringtone. Cancelled flag prevents stale promise from writing after unmount.
  useEffect(() => {
    let cancelled = false;

    if (incomingCall && shouldRing()) {
      const pct = useAccessibilityStore.getState().notificationSoundVolume;
      playRingtone(pct / 100).then((stop) => {
        if (cancelled) {
          stop();
        } else {
          stopRingtoneRef.current = stop;
        }
      }).catch(() => {
        // Autoplay can be refused; the overlay still shows without sound.
      });
    }

    return () => {
      cancelled = true;
      if (stopRingtoneRef.current) {
        stopRingtoneRef.current();
        stopRingtoneRef.current = null;
      }
    };
  }, [incomingCall]);

  if (!incomingCall || !currentUserId) return null;

  // Only show to receiver
  if (incomingCall.caller_id === currentUserId) return null;

  const callerName = incomingCall.caller_display_name ?? incomingCall.caller_username;
  const isVideo = incomingCall.call_type === "video";

  function handleAccept() {
    acceptCall(incomingCall!.id);
  }

  function handleDecline() {
    declineCall(incomingCall!.id);
  }

  return (
    <div className="ico-overlay">
      <div className="ico-card">
        <div className="ico-avatar-wrap">
          <Avatar
            name={callerName}
            avatarUrl={incomingCall.caller_avatar ?? undefined}
            size={72}
            isCircle
          />
          <div className="ico-pulse-ring" />
        </div>

        <div className="ico-info">
          <span className="ico-caller-name">{callerName}</span>
          <span className="ico-call-type">
            {isVideo ? t("incomingVideoCall") : t("incomingCall")}
          </span>
        </div>

        <div className="ico-actions">
          <button className="ico-btn ico-btn-decline" onClick={handleDecline} title={t("declineCall")}>
            <svg width="24" height="24" viewBox="0 0 24 24" fill="currentColor">
              <path d="M12 9c-1.6 0-3.15.25-4.6.72v3.1c0 .39-.23.74-.56.9-.98.49-1.87 1.12-2.66 1.85-.18.18-.43.28-.7.28-.28 0-.53-.11-.71-.29L.29 13.08a.956.956 0 0 1-.29-.7c0-.28.11-.53.29-.71C3.34 8.78 7.46 7 12 7s8.66 1.78 11.71 4.67c.18.18.29.43.29.71 0 .28-.11.53-.29.71l-2.48 2.48c-.18.18-.43.29-.71.29-.27 0-.52-.11-.7-.28-.79-.74-1.69-1.36-2.67-1.85a1 1 0 0 1-.56-.9v-3.1C15.15 9.25 13.6 9 12 9z" />
            </svg>
          </button>
          <button className="ico-btn ico-btn-accept" onClick={handleAccept} title={t("acceptCall")}>
            <svg width="24" height="24" viewBox="0 0 24 24" fill="currentColor">
              <path d="M20.01 15.38c-1.23 0-2.42-.2-3.53-.56a.977.977 0 0 0-1.01.24l-1.57 1.97c-2.83-1.35-5.48-3.9-6.89-6.83l1.95-1.66c.27-.28.35-.67.24-1.02-.37-1.11-.56-2.3-.56-3.53 0-.54-.45-.99-.99-.99H4.19C3.65 3 3 3.24 3 3.99 3 13.28 10.73 21 20.01 21c.71 0 .99-.63.99-1.18v-3.45c0-.54-.45-.99-.99-.99z" />
            </svg>
          </button>
        </div>
      </div>
    </div>
  );
}

export default IncomingCallOverlay;
