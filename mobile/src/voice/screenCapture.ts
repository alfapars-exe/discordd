import { Dimensions, PixelRatio } from 'react-native';

/** The screen in pixels, held sideways as a shared picture usually is. */
export const screenPixels = () => {
  const { width, height } = Dimensions.get('screen');
  return {
    width: PixelRatio.getPixelSizeForLayoutSize(Math.max(width, height)),
    height: PixelRatio.getPixelSizeForLayoutSize(Math.min(width, height)),
    refreshRate: 60,
  };
};

let ready = false;

/**
 * What the shared screen sharing of private calls expects of a browser: the size
 * of the screen, and a picture whose constraints can be changed. A phone always
 * records its whole screen, and refuses constraints; the limits of the quality
 * setting are put on the sender, which works.
 */
export function prepareScreenCapture() {
  Object.assign(window, { screen: screenPixels() });
  if (ready) return;
  ready = true;
  const { mediaDevices } = navigator;
  const capture = mediaDevices.getDisplayMedia.bind(mediaDevices);
  mediaDevices.getDisplayMedia = async (options) => {
    const stream = await capture(options);
    for (const track of stream.getVideoTracks()) track.applyConstraints = async () => {};
    return stream;
  };
}
