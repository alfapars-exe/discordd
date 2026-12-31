import type { Room } from 'livekit-client';
import { create } from 'zustand';
import type { Capture } from '../liveRoom';

type GroupRoomView = Capture & {
  /** Once its encryption is confirmed. */
  room: Room | null;
  /** The encryption cannot be proven: nobody is heard, and nothing is sent. */
  unsafe: boolean;
  wantsCamera: boolean;
  setCamera: (on: boolean) => void;
  sharing: boolean;
  setSharing: (on: boolean) => void;
};

export const noGroupRoom: GroupRoomView = {
  room: null,
  unsafe: false,
  microphoneFailed: false,
  retryMicrophone: () => {},
  wantsCamera: false,
  setCamera: () => {},
  camera: { phase: 'idle' },
  retryCamera: () => {},
  sharing: false,
  setSharing: () => {},
};

/** What the page of a group call shows of the connection that GroupCallLayer holds. */
export const useGroupRoom = create<GroupRoomView>(() => noGroupRoom);
