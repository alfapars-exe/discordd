/**
 * The phone's side of a call: its sound mode and, on Android, the service that
 * keeps it going in the background. Voice rooms and both kinds of calls hold
 * them together, so that one ending cannot cut off the next.
 */
import { useEffect, useSyncExternalStore } from 'react';
import { AppState, NativeModules, PermissionsAndroid, Platform } from 'react-native';
import { AndroidAudioTypePresets, AudioSession } from '@livekit/react-native';

const holders = new Set<object>();
const listeners = new Set<() => void>();
let running = false;
let work = Promise.resolve();

async function start() {
  // iOS takes and gives back its sound by itself, with the first and last track.
  if (Platform.OS !== 'android') return;
  await AudioSession.configureAudio({
    android: { audioTypeOptions: AndroidAudioTypePresets.communication },
  });
  await AudioSession.startAudioSession();
  if (Number(Platform.Version) >= 33) {
    // Without it the call goes on just the same, only without a notification.
    await PermissionsAndroid.request(PermissionsAndroid.PERMISSIONS.POST_NOTIFICATIONS);
  }
  // The person may have left while being asked.
  if (holders.size) await NativeModules.VoiceCallService.start();
}

async function stop() {
  if (Platform.OS !== 'android') return;
  await NativeModules.VoiceCallService.stop();
  await AudioSession.stopAudioSession();
}

/** One step at a time, each going by what is wanted when its turn comes. */
function settle() {
  work = work.then(async () => {
    const wanted = holders.size > 0;
    if (wanted === running) return;
    running = wanted;
    await (wanted ? start() : stop()).catch((error) => console.warn('[call audio]', error));
  });
}

/**
 * Android lets the service keep the microphone open only if it was allowed when
 * the service started. Every question of the phone, and its settings, end in
 * the app being active again.
 */
function renew() {
  work = work.then(async () => {
    if (!running || !holders.size || Platform.OS !== 'android') return;
    await NativeModules.VoiceCallService.start().catch((error: unknown) =>
      console.warn('[call audio]', error),
    );
  });
}

export function useCallAudio(active: boolean) {
  useEffect(() => {
    if (!active) return undefined;
    const holder = {};
    holders.add(holder);
    settle();
    listeners.forEach((listener) => listener());
    const watch = AppState.addEventListener('change', (state) => {
      if (state === 'active') renew();
    });
    return () => {
      watch.remove();
      holders.delete(holder);
      settle();
      listeners.forEach((listener) => listener());
    };
  }, [active]);
}

const listen = (listener: () => void) => {
  listeners.add(listener);
  return () => void listeners.delete(listener);
};

/** Whether a voice channel or a call has the sound of the phone now. */
export const useCallRuns = () => useSyncExternalStore(listen, () => holders.size > 0);
