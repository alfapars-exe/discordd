import { useCallback, useEffect } from 'react';
import { useP2PCall } from '../../../../client/src/hooks/useP2PCall';
import { useP2PCallStore } from '../../../../client/src/stores/p2pCallStore';
import {
  ownVoicePeerValue,
  voicePeerVolume,
} from '../../../../client/src/stores/voicePreferenceMaps';
import { useVoiceStore } from '../../../../client/src/stores/voiceStore';
import { useCallAudio } from '../callAudio';
import { stopAsking } from '../screenCapture';
import { useCameraInFront } from '../useMediaControls';
import { closePages } from './closePages';
import { IncomingCall } from './IncomingCall';
import { peerOf } from './peer';

type Volume = { _setVolume: (volume: number) => void };

/** How loud the other person and their shared sound are; the web does it with an <audio>. */
function applyVolume() {
  const { activeCall, remoteMicrophoneStream, remoteScreenAudioStream } =
    useP2PCallStore.getState();
  if (!activeCall) return;
  const { id } = peerOf(activeCall);
  const voice = useVoiceStore.getState();
  const silent = voice.isDeafened || !!ownVoicePeerValue(voice.localMutedUsers, id);
  const set = (stream: MediaStream | null, volumes: Record<string, number>) => {
    const volume = silent ? 0 : (voice.masterVolume * voicePeerVolume(volumes, id)) / 10_000;
    for (const track of stream?.getAudioTracks() ?? []) {
      (track as unknown as Volume)._setVolume(volume);
    }
  };
  set(remoteMicrophoneStream, voice.userVolumes);
  set(remoteScreenAudioStream, voice.screenShareVolumes);
}

function CallCamera() {
  const video = useP2PCallStore((s) => s.isVideoOn);
  const setVideo = useCallback((on: boolean) => {
    const { activeCall, isVideoOn, toggleVideo } = useP2PCallStore.getState();
    if (activeCall && isVideoOn !== on) toggleVideo();
  }, []);
  useCameraInFront(video, setVideo);

  // A phone that refuses only the camera of a video call still gives the microphone.
  const blind = useP2PCallStore(
    (s) => s.isVideoOn && !!s.peerConnection && s.localStream?.getVideoTracks().length === 0,
  );
  useEffect(() => {
    if (blind) setVideo(false);
  }, [blind, setVideo]);
  return null;
}

/** Holds the call between two people above the navigator, so that it outlives its page. */
export function CallLayer() {
  // Before useP2PCall, which listens for the same change.
  useEffect(
    () =>
      useP2PCallStore.subscribe((now, before) => {
        if (before.activeCall && !now.activeCall) closePages('Call');
      }),
    [],
  );
  useP2PCall();

  const active = useP2PCallStore((s) => s.activeCall?.status === 'active');
  useCallAudio(active);

  useEffect(() => {
    const stops = [
      useP2PCallStore.subscribe((now, before) => {
        if (
          now.remoteMicrophoneStream !== before.remoteMicrophoneStream ||
          now.remoteScreenAudioStream !== before.remoteScreenAudioStream
        ) {
          applyVolume();
        }
      }),
      useVoiceStore.subscribe(applyVolume),
    ];
    return () => stops.forEach((stop) => stop());
  }, []);

  // Signed out: nothing may go on without its account.
  useEffect(
    () => () => {
      const { activeCall, endCall } = useP2PCallStore.getState();
      if (activeCall) endCall();
    },
    [],
  );
  const id = useP2PCallStore((s) => s.activeCall?.id);
  // A question about sharing the screen ends with its call.
  useEffect(() => (id ? stopAsking : undefined), [id]);
  return (
    <>
      {!!id && <CallCamera key={id} />}
      <IncomingCall />
    </>
  );
}
