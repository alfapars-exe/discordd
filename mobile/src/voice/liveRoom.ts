import type { Room } from 'livekit-client';
import { create } from 'zustand';
import type { CameraStatus } from '../../../client/src/audio/ownedCamera';

export type Capture = {
  microphoneFailed: boolean;
  retryMicrophone: () => void;
  camera: CameraStatus;
  retryCamera: () => void;
};

type LiveRoom = Capture & {
  /** The voice room, once its encryption is confirmed. */
  room: Room | null;
};

export const noRoom: LiveRoom = {
  room: null,
  microphoneFailed: false,
  retryMicrophone: () => {},
  camera: { phase: 'idle' },
  retryCamera: () => {},
};

/** What the pages show of the connection that VoiceLayer holds. */
export const useLiveRoom = create<LiveRoom>(() => noRoom);
