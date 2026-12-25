/**
 * Stands in for client/src/utils/nativePlugins.ts, the native parts of the
 * Capacitor app. Calls run in JavaScript here, on iOS too, so of its own voice
 * and screen sharing connections nothing is left.
 */
import { NativeModules, PermissionsAndroid, Platform } from 'react-native';
import { App } from './capacitorApp';
import { ensureFreshToken } from '../../../client/src/api/client';

export const APP_RESUME_EVENT = 'mqvi:app-resume';

/** Keeps a call going while the app is in the background. iOS does so by itself. */
export async function startVoiceCallService(): Promise<void> {
  if (Platform.OS !== 'android') return;
  if (Number(Platform.Version) >= 33) {
    // Without it the call goes on just the same, only without a notification.
    await PermissionsAndroid.request(PermissionsAndroid.PERMISSIONS.POST_NOTIFICATIONS);
  }
  await NativeModules.VoiceCallService.start();
}

export async function stopVoiceCallService(): Promise<void> {
  if (Platform.OS === 'android') await NativeModules.VoiceCallService.stop();
}

export async function initAppLifecycle(): Promise<void> {
  await App.addListener('appStateChange', async ({ isActive }) => {
    if (!isActive) return;
    // Offline this fails; the WebSocket keeps trying on its own.
    await ensureFreshToken().catch(() => {});
    window.dispatchEvent(new CustomEvent(APP_RESUME_EVENT));
  });
}

export const isNativeVoice = () => false;
export const nativeVoiceConnect = async () => false;
export async function nativeVoiceDisconnect() {}
export async function nativeVoiceSetMic() {}
export async function nativeVoiceSetDeafened() {}
export const onNativeVoiceDisconnected = async () => () => {};

export const startNativeScreenShare = async () => false;
export async function stopNativeScreenShare() {}
export const isNativeScreenShareActive = async () => false;
export const onNativeScreenShareStopped = async () => () => {};
