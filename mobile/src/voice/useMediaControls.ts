import { useEffect, useState } from 'react';
import { AppState } from 'react-native';
import { Track, type LocalTrack, type Room } from 'livekit-client';

/** Between the front and the back camera, without a new track. */
export async function flipCamera(track: MediaStreamTrack) {
  const { facingMode, width, height, frameRate } = track.getSettings();
  await track.applyConstraints({
    // Left out, they would go back to the package's own.
    width,
    height,
    frameRate,
    facingMode: facingMode === 'environment' ? 'user' : 'environment',
  });
}

export const cameraOf = (room: Room | null): LocalTrack | undefined =>
  room?.localParticipant.getTrackPublication(Track.Source.Camera)?.track;

/**
 * A phone gives no camera to an app in the background: it goes off with the
 * page and comes back with it, if it was on.
 */
export function useCameraInFront(enabled: boolean, setEnabled: (on: boolean) => void) {
  const [paused, setPaused] = useState(false);
  useEffect(() => {
    if (!enabled && !paused) return undefined;
    const watch = AppState.addEventListener('change', (state) => {
      if (state === 'background' && enabled) {
        setPaused(true);
        setEnabled(false);
      } else if (state === 'active' && paused) {
        setPaused(false);
        setEnabled(true);
      }
    });
    return () => watch.remove();
  }, [enabled, paused, setEnabled]);
}
