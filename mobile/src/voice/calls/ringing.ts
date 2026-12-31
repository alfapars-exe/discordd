import { Vibration } from 'react-native';
import { useAccessibilityStore } from '../../../../client/src/stores/accessibilityStore';
import { useAuthStore } from '../../../../client/src/stores/authStore';
import { useVoiceStore } from '../../../../client/src/stores/voiceStore';
import { getNotificationPreferences } from '../../../../client/src/utils/notificationPreferences';

/** The web's two notes, a second on and a second off. */
function sound(volume: number): () => void {
  const context = new AudioContext();
  const gain = context.createGain();
  gain.gain.value = 0.15 * Math.min(1, volume / 100);
  gain.connect(context.destination);
  const once = () => {
    const now = context.currentTime;
    for (const frequency of [440, 554]) {
      const note = context.createOscillator();
      note.frequency.value = frequency;
      note.connect(gain);
      note.start(now);
      note.stop(now + 1);
    }
  };
  once();
  const again = setInterval(once, 2000);
  return () => {
    clearInterval(again);
    context.close().catch(() => {});
  };
}

/** Rings as this person's settings say. Returns how to stop. */
export function ring(): () => void {
  const { muteAllSounds, incomingCallSound } = getNotificationPreferences();
  const status = useAuthStore.getState().manualStatus;
  const quiet = muteAllSounds || !incomingCallSound || status === 'dnd' || status === 'offline';
  if (quiet) return () => {};
  Vibration.vibrate([0, 1000, 1000], true);
  let silence = () => {};
  const volume = useAccessibilityStore.getState().notificationSoundVolume;
  if (useVoiceStore.getState().soundsEnabled && volume > 0) {
    try {
      silence = sound(volume);
    } catch (error) {
      // The call is still shown, and the phone vibrates.
      console.warn('[ringing]', error);
    }
  }
  return () => {
    Vibration.cancel();
    silence();
  };
}
