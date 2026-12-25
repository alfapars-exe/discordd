import { AppState, Dimensions, NativeModules, PixelRatio, Platform } from 'react-native';

/** The screen in pixels, held sideways as a shared picture usually is. */
export const screenPixels = () => {
  const { width, height } = Dimensions.get('screen');
  return {
    width: PixelRatio.getPixelSizeForLayoutSize(Math.max(width, height)),
    height: PixelRatio.getPixelSizeForLayoutSize(Math.min(width, height)),
    refreshRate: 60,
  };
};

/** How long an iPhone may take to begin once its question is gone; it counts down from 3. */
const COUNTDOWN = 5_000;
const NO_ANSWER = 60_000;

/**
 * On an iPhone another part of the app records the screen (ios/HiChatBroadcast),
 * and only the person can start it. iOS does not say when they close the question
 * instead: that shows as the app being in front again with nothing recorded.
 */
async function startBroadcast() {
  const timers = [setTimeout(stopAsking, NO_ANSWER)];
  const watch = AppState.addEventListener('change', (state) => {
    if (state === 'active') timers.push(setTimeout(stopAsking, COUNTDOWN));
  });
  try {
    await NativeModules.ScreenBroadcast.start();
  } catch (error) {
    if ((error as { code?: string }).code !== 'cancelled') throw error;
    // The name a browser uses for a refusal.
    throw new DOMException('Screen sharing was not started', 'NotAllowedError');
  } finally {
    timers.forEach(clearTimeout);
    watch.remove();
  }
}

/** Takes back a question that is still open; nothing is captured after it. */
export function stopAsking() {
  if (Platform.OS === 'ios') NativeModules.ScreenBroadcast?.cancel();
}

let ready = false;

/**
 * What the shared screen sharing expects of a browser: the size of the screen, a
 * picture that comes only after the person agreed, and whose constraints can be
 * changed. A phone always records its whole screen, and refuses constraints; the
 * limits of the quality setting are put on the sender, which works.
 */
export function prepareScreenCapture() {
  Object.assign(window, { screen: screenPixels() });
  if (ready) return;
  ready = true;
  const { mediaDevices } = navigator;
  const capture = mediaDevices.getDisplayMedia.bind(mediaDevices);
  mediaDevices.getDisplayMedia = async (options) => {
    if (Platform.OS === 'ios') await startBroadcast();
    const stream = await capture(options);
    for (const track of stream.getVideoTracks()) track.applyConstraints = async () => {};
    return stream;
  };
}
