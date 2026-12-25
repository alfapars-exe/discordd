import type { Room } from 'livekit-client';
import { create } from 'zustand';
import type { CameraStatus } from '../../../client/src/audio/ownedCamera';

type LiveRoom = {
  /** The voice room, once its encryption is confirmed. */
  room: Room | null;
  microphoneFailed: boolean;
  retryMicrophone: () => void;
  camera: CameraStatus;
  retryCamera: () => void;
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
