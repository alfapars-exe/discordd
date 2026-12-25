import { useCallback, useEffect, useMemo } from 'react';
import { Track, type RoomOptions } from 'livekit-client';
import { micCaptureFor, micPublishFor } from '../../../client/src/audio/micProfile';
import { microphoneSettings } from '../../../client/src/audio/microphoneSettings';
import { useE2EEKeyProvider } from '../../../client/src/hooks/useE2EEKeyProvider';
import { useEncryptedRoomAdmission } from '../../../client/src/hooks/useEncryptedRoomAdmission';
import { useVoiceAutoRejoin } from '../../../client/src/hooks/useVoiceAutoRejoin';
import { useVoiceJoinTiming } from '../../../client/src/hooks/useVoiceJoinTiming';
import { useVoiceTransportReady } from '../../../client/src/hooks/useVoiceTransportReady';
import { useChannelStore } from '../../../client/src/stores/channelStore';
import { useVoiceRecoveryStore } from '../../../client/src/stores/voiceRecoveryStore';
import { useVoiceStore } from '../../../client/src/stores/voiceStore';
import { useCallAudio } from './callAudio';
import { RoomState } from './RoomState';
import { leaveClip } from './clip';
import { ScreenShare } from './ScreenShare';
import { useRoomConnection } from './useRoomConnection';

const DEFAULT_BITRATE = 384_000;

/** The connection of the voice channel this account is in, as the web's VoiceProvider keeps it. */
export function VoiceRoom() {
  const channelId = useVoiceStore((s) => s.currentVoiceChannelId);
  const url = useVoiceStore((s) => s.livekitUrl);
  const token = useVoiceStore((s) => s.livekitToken);
  const passphrase = useVoiceStore((s) => s.e2eePassphrase);
  const keyIndex = useVoiceStore((s) => s.e2eeKeyIndex);
  const keyEpoch = useVoiceStore((s) => s.e2eeKeyEpoch);
  const keyContext = useVoiceStore((s) => s.e2eeKeyContext);
  const generation = useVoiceStore((s) => s._joinGeneration);
  const micProfile = useVoiceStore((s) => s.micProfile);
  const bitrate = useChannelStore(
    (s) =>
      s.categories.flatMap((group) => group.channels).find(({ id }) => id === channelId)?.bitrate ||
      DEFAULT_BITRATE,
  );
  const active = !!url && !!token;
  const failed = useVoiceRecoveryStore((s) => s.phase === 'failed');
  useCallAudio(active && !failed);

  // Whoever listened has changed: the camera never comes on again by itself.
  useEffect(() => () => useVoiceStore.getState().setCameraEnabled(false), [channelId]);

  const recovery = useVoiceAutoRejoin(false);
  const { handleDisconnected, handleFailure, handleConnectionError, markReady } = recovery;
  const connecting = active && !recovery.suspended;
  const encryption = useE2EEKeyProvider(passphrase, {
    onError: handleFailure,
    enabled: connecting,
    restartId: recovery.restartId,
    scope: JSON.stringify([channelId, url]),
    keyIndex,
    keyEpoch,
    keyContext,
  });
  const roomOptions = useMemo<RoomOptions>(
    () => ({
      audioCaptureDefaults: micCaptureFor({
        ...microphoneSettings(useVoiceStore.getState()),
        inputDevice: '',
      }),
      publishDefaults: { audioPreset: { maxBitrate: bitrate }, ...micPublishFor(micProfile) },
      adaptiveStream: true,
      dynacast: true,
    }),
    [bitrate, micProfile],
  );
  const allowRestore = useCallback((source: Track.Source) => {
    const { isCameraEnabled, isStreaming } = useVoiceStore.getState();
    if (source === Track.Source.Camera) return isCameraEnabled;
    if (source === Track.Source.ScreenShare || source === Track.Source.ScreenShareAudio)
      return isStreaming;
    // The microphone's own controller opens it again.
    return false;
  }, []);
  const transportReady = useVoiceTransportReady();
  const { room, connect, publishReady } = useEncryptedRoomAdmission({
    enabled: connecting && transportReady,
    token: token ?? '',
    scope: encryption.ownerScope,
    keyScope: encryption.keyScope,
    keyReady: encryption.keyReady,
    keyError: encryption.keyError,
    keyProvider: encryption.keyProvider,
    worker: encryption.e2eeWorker,
    roomOptions,
    onError: handleFailure,
    allowRestore,
  });
  useEffect(() => (room ? () => leaveClip(room) : undefined), [room]);
  useEffect(() => markReady(publishReady), [publishReady, markReady]);
  useVoiceJoinTiming(generation, room, publishReady);
  useRoomConnection({
    room,
    connect,
    url: url ?? '',
    token: token ?? '',
    onDisconnected: handleDisconnected,
    onError: handleConnectionError,
  });
  return (
    room && (
      <>
        <ScreenShare room={room} ready={publishReady} />
        {publishReady && <RoomState room={room} />}
      </>
    )
  );
}
