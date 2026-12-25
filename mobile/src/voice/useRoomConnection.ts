import { useEffect, useLayoutEffect, useRef } from 'react';
import { RoomEvent, type DisconnectReason, type Room } from 'livekit-client';

type Options = {
  room: Room | null;
  /** Only once the room encrypts; see useEncryptedRoomAdmission. */
  connect: boolean;
  url: string;
  token: string;
  onDisconnected: (reason?: DisconnectReason) => void;
  onError: (error: unknown) => void;
};

/** Connects a room; the admission that made the room hangs up. */
export function useRoomConnection(options: Options) {
  const { room, connect } = options;
  const latest = useRef(options);
  useLayoutEffect(() => {
    latest.current = options;
  });
  useEffect(() => {
    if (!room) return undefined;
    const ended = (reason?: DisconnectReason) => latest.current.onDisconnected(reason);
    room.on(RoomEvent.Disconnected, ended);
    return () => void room.off(RoomEvent.Disconnected, ended);
  }, [room]);
  useEffect(() => {
    if (!room || !connect) return undefined;
    let current = true;
    const { url, token } = latest.current;
    room
      .connect(url, token, {
        autoSubscribe: false,
        rtcConfig: { bundlePolicy: 'max-bundle', iceCandidatePoolSize: 1 },
      })
      .catch((error) => {
        if (current) latest.current.onError(error);
      });
    return () => {
      current = false;
    };
  }, [room, connect]);
}
