import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  useSyncExternalStore,
} from 'react';
import { RoomEvent, type Participant, type Room } from 'livekit-client';
import { liveMicrophone } from '../../../client/src/audio/liveMicrophone';
import { useAudioProcessor } from '../../../client/src/hooks/useAudioProcessor';
import { useConnectionQualitySync } from '../../../client/src/hooks/useConnectionQualitySync';
import { useRoomCamera } from '../../../client/src/hooks/useRoomCamera';
import { useInitialRoomSync } from '../../../client/src/hooks/useInitialRoomSync';
import { useMicSync } from '../../../client/src/hooks/useMicSync';
import { useRttPolling } from '../../../client/src/hooks/useRttPolling';
import { useTrackSubscriptions } from '../../../client/src/hooks/useTrackSubscriptions';
import { useVolumeSync } from '../../../client/src/hooks/useVolumeSync';
import { useVoiceStore } from '../../../client/src/stores/voiceStore';
import { noRoom, useLiveRoom } from './liveRoom';
import { useCameraInFront } from './useMediaControls';

/** LiveKit says who speaks, this phone included. */
function useSpeakers(room: Room) {
  useEffect(() => {
    const { setActiveSpeakers } = useVoiceStore.getState();
    const show = (speakers: Participant[]) => setActiveSpeakers(speakers.map((p) => p.identity));
    room.on(RoomEvent.ActiveSpeakersChanged, show);
    return () => {
      room.off(RoomEvent.ActiveSpeakersChanged, show);
      setActiveSpeakers([]);
    };
  }, [room]);
}

function useCamera(room: Room) {
  const wanted = useVoiceStore((s) => s.isCameraEnabled);
  const setWanted = useVoiceStore((s) => s.setCameraEnabled);
  const [join] = useState(() => {
    const { currentVoiceChannelId, _joinGeneration } = useVoiceStore.getState();
    return { currentVoiceChannelId, _joinGeneration };
  });
  const sameCall = useCallback(() => {
    const now = useVoiceStore.getState();
    return (
      now.currentVoiceChannelId === join.currentVoiceChannelId &&
      now._joinGeneration === join._joinGeneration
    );
  }, [join]);
  const { phase, error, retry } = useRoomCamera(room, wanted, true, sameCall, () =>
    setWanted(false),
  );
  const again = useRef(retry);
  useLayoutEffect(() => {
    again.current = retry;
  });
  useEffect(() => {
    useLiveRoom.setState({
      camera: { phase, error },
      retryCamera: () => again.current(() => setWanted(true)),
    });
  }, [phase, error, setWanted]);
  useCameraInFront(wanted, setWanted);
}

/** Keeps the room and the voice store the same. Mounted only while the room may send. */
export function RoomState({ room }: { room: Room }) {
  const { localParticipant } = room;
  const synced = useRef(false);
  useEffect(() => {
    room.setMaxListeners(30);
    useLiveRoom.setState({ room });
    return () => useLiveRoom.setState(noRoom);
  }, [room]);

  const microphone = liveMicrophone(localParticipant);
  const { phase } = useSyncExternalStore(microphone.subscribe, microphone.getStatus);
  useEffect(() => {
    useLiveRoom.setState({
      microphoneFailed: phase === 'failed',
      // Trying again never unmutes.
      retryMicrophone: () => {
        const { inputMode, isMuted, isServerMuted, isDeafened, isServerDeafened } =
          useVoiceStore.getState();
        const quiet = isMuted || isServerMuted || isDeafened || isServerDeafened;
        microphone.retry(inputMode !== 'push_to_talk' && !quiet).catch(() => {});
      },
    });
  }, [microphone, phase]);

  useAudioProcessor(room, localParticipant, synced);
  useSpeakers(room);
  useRttPolling(room);
  useConnectionQualitySync(room);
  useVolumeSync(room);
  useMicSync(localParticipant, synced);
  useTrackSubscriptions(room);
  // After the hooks that wait for it.
  useInitialRoomSync(room, localParticipant, synced);
  useCamera(room);
  return null;
}
