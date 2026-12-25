import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react';
import {
  DisconnectReason,
  RoomEvent,
  Track,
  type RemoteTrackPublication,
  type Room,
  type RoomOptions,
} from 'livekit-client';
import { getAuthSessionSnapshot } from '../../../../client/src/api/authSessionEvents';
import { privateCaptureConflict } from '../../../../client/src/audio/privateCallState';
import { useE2EEKeyProvider } from '../../../../client/src/hooks/useE2EEKeyProvider';
import { useEncryptedRoomAdmission } from '../../../../client/src/hooks/useEncryptedRoomAdmission';
import { useRoomCamera } from '../../../../client/src/hooks/useRoomCamera';
import { useVolumeSync } from '../../../../client/src/hooks/useVolumeSync';
import i18n from '../../../../client/src/i18n';
import {
  bindGroupCallAudioControl,
  releaseGroupCallAudioControl,
} from '../../../../client/src/stores/groupCallAudioControlStore';
import {
  isCurrentGroupCall,
  useGroupCallStore,
  type GroupCallSession,
} from '../../../../client/src/stores/groupCallStore';
import { useGroupDMStore } from '../../../../client/src/stores/groupDMStore';
import { useP2PCallStore } from '../../../../client/src/stores/p2pCallStore';
import { useToastStore } from '../../../../client/src/stores/toastStore';
import { useVoiceStore } from '../../../../client/src/stores/voiceStore';
import type { VoiceTokenResponse } from '../../../../client/src/types/voice';
import { useScreenShare } from '../ScreenShare';
import { useCameraInFront } from '../useMediaControls';
import { useRoomConnection } from '../useRoomConnection';
import { noGroupRoom, useGroupRoom } from './liveGroup';
import { useGroupMicrophone } from './useGroupMicrophone';

const roomOptions: RoomOptions = { adaptiveStream: true, dynacast: true };
const allowRestore = (source: Track.Source) => source !== Track.Source.Microphone;
const watchSession = (changed: () => void) => useGroupCallStore.subscribe(changed);

function encryptionFailed(error: unknown) {
  console.error('[group call] encryption', error);
  useToastStore.getState().addToast('error', i18n.t('e2ee:voiceE2eeError'));
}

/** The number of the key the members have now; it changes with who they are. */
const useKeyEpoch = (groupId: string) =>
  useGroupDMStore((s) => {
    const { ownerId, generation } = getAuthSessionSnapshot();
    if (s.ownerId !== ownerId || s.authGeneration !== generation) return undefined;
    return s.groups.find(({ id }) => id === groupId)?.key_epoch;
  });

type Props = { session: GroupCallSession; credentials: VoiceTokenResponse };

/** The connection of a group call, as the web's GroupDMCall keeps it. */
export function GroupRoom({ session, credentials }: Props) {
  const { nonce, groupId, ownerId, generation } = session;
  const current = useCallback(() => isCurrentGroupCall(nonce), [nonce]);
  const leave = () => useGroupCallStore.getState().leave(nonce);
  const encryption = useE2EEKeyProvider(credentials.e2ee_passphrase, {
    onError: encryptionFailed,
    enabled: true,
    scope: JSON.stringify([credentials.channel_id, credentials.url]),
    keyIndex: credentials.e2ee_key_index,
    keyEpoch: credentials.e2ee_key_epoch,
    keyContext: credentials.e2ee_key_context,
  });
  const newestKey = useKeyEpoch(groupId) === credentials.e2ee_key_epoch;
  const { room, connect, publishReady, error } = useEncryptedRoomAdmission({
    enabled: true,
    token: credentials.token,
    scope: encryption.ownerScope,
    keyScope: encryption.keyScope,
    keyReady: encryption.keyReady && newestKey,
    keyError: encryption.keyError,
    keyProvider: encryption.keyProvider,
    worker: encryption.e2eeWorker,
    roomOptions,
    isCurrentSource: current,
    onError: encryptionFailed,
    allowRestore,
  });
  useRoomConnection({
    room,
    connect,
    url: credentials.url,
    token: credentials.token,
    onDisconnected: (reason) => {
      // The admission hangs up itself where it fails, which the page then says.
      if (reason !== DisconnectReason.CLIENT_INITIATED && current()) leave();
    },
    onError: () => {
      if (!current()) return;
      useToastStore.getState().addToast('error', i18n.t('common:somethingWentWrong'));
      leave();
    },
  });
  useEffect(() => () => useGroupRoom.setState(noGroupRoom), []);
  useEffect(() => useGroupRoom.setState({ unsafe: !!error }), [error]);

  const [speaks, setSpeaks] = useState(!session.manualMuted);
  const [captured, setCaptured] = useState(false);
  const deafened = useVoiceStore((s) => s.isDeafened);
  // Another call takes the microphone, and only the person gives it back.
  const [blocked, setBlocked] = useState(privateCaptureConflict);
  useLayoutEffect(() => {
    const look = () => {
      setBlocked(privateCaptureConflict());
      if (privateCaptureConflict()) setSpeaks(false);
    };
    look();
    const stops = [useVoiceStore.subscribe(look), useP2PCallStore.subscribe(look)];
    return () => stops.forEach((stop) => stop());
  }, []);
  useLayoutEffect(() => {
    bindGroupCallAudioControl({
      nonce,
      callSessionNonce: nonce,
      accountId: ownerId,
      generation,
      groupId,
      manualMuted: !speaks,
      effectiveMuted: !speaks || deafened || blocked || !publishReady || !captured,
      blocked,
      toggle: () => {
        if (current() && !privateCaptureConflict()) setSpeaks((on) => !on);
      },
    });
  }, [
    nonce,
    ownerId,
    generation,
    groupId,
    speaks,
    deafened,
    blocked,
    publishReady,
    captured,
    current,
  ]);
  useLayoutEffect(() => () => releaseGroupCallAudioControl(nonce), [nonce]);

  return (
    room && (
      <>
        <Pictures room={room} admitted={publishReady} current={current} />
        {publishReady && <Sound room={room} nonce={nonce} wanted={speaks} onReady={setCaptured} />}
      </>
    )
  );
}

type SoundProps = {
  room: Room;
  nonce: string;
  wanted: boolean;
  onReady: (ready: boolean) => void;
};

/** Mounted only while the room may send. */
function Sound(props: SoundProps) {
  const { room } = props;
  useEffect(() => {
    room.setMaxListeners(30);
    useGroupRoom.setState({ room });
    return () => useGroupRoom.setState({ room: null });
  }, [room]);
  useVolumeSync(room);
  useGroupMicrophone(props);
  // After the volumes, which wait for the first sound.
  useEffect(() => {
    const receive = (publication: RemoteTrackPublication) => publication.setSubscribed(true);
    room.on(RoomEvent.TrackPublished, receive);
    for (const person of room.remoteParticipants.values()) {
      person.trackPublications.forEach(receive);
    }
    return () => void room.off(RoomEvent.TrackPublished, receive);
  }, [room]);
  return null;
}

type PicturesProps = { room: Room; admitted: boolean; current: () => boolean };

/** The own camera and screen. They wait through a short loss of the connection. */
function Pictures({ room, admitted, current }: PicturesProps) {
  const [camera, setCamera] = useState(false);
  const [sharing, setSharing] = useState(false);
  const { phase, error, retry } = useRoomCamera(
    room,
    camera,
    admitted,
    current,
    () => setCamera(false),
    watchSession,
  );
  const again = useRef(retry);
  useLayoutEffect(() => {
    again.current = retry;
  });
  useCameraInFront(camera, setCamera);
  const ended = useCallback(() => setSharing(false), []);
  useScreenShare({ room, ready: admitted, wanted: sharing, onEnd: ended });
  useEffect(() => {
    useGroupRoom.setState({
      wantsCamera: camera,
      setCamera,
      camera: { phase, error },
      retryCamera: () => again.current(() => setCamera(true)),
      sharing,
      setSharing,
    });
  }, [camera, phase, error, sharing]);
  // A new room has other listeners: nothing comes on again by itself.
  useEffect(
    () => () => {
      setCamera(false);
      setSharing(false);
    },
    [room],
  );
  return null;
}
