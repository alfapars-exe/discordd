import { useEffect, useRef } from 'react';
import { Platform } from 'react-native';
import {
  RoomEvent,
  Track,
  type LocalParticipant,
  type LocalTrackPublication,
  type Room,
} from 'livekit-client';
import i18n from '../../../client/src/i18n';
import { useToastStore } from '../../../client/src/stores/toastStore';
import { useVoiceStore } from '../../../client/src/stores/voiceStore';
import { resolveScreenSharePublishDefaults } from '../../../client/src/utils/screenShareProfile';
import { screenPixels } from './screenCapture';

/** On an iPhone it takes a part of the app that is not there yet (see the voice notes). */
export const canShareScreen = () => Platform.OS === 'android';

/** The phone asks for consent itself, every time. It gives the picture only, no sound. */
export function shareScreen(participant: LocalParticipant) {
  const { screenShareCapture, screenSharePublish } = resolveScreenSharePublishDefaults(
    useVoiceStore.getState(),
    screenPixels(),
  );
  return participant.setScreenShareEnabled(
    true,
    { ...screenShareCapture, audio: false },
    // Every phone has VP8; an encrypted track can have no second codec to fall back on.
    { ...screenSharePublish, videoCodec: 'vp8', backupCodec: false },
  );
}

const report = (on: boolean) =>
  useVoiceStore.getState()._wsSend?.('voice_state_update_request', { is_streaming: on });

function ended() {
  const { isStreaming, setStreaming, currentVoiceChannelId } = useVoiceStore.getState();
  if (!isStreaming) return;
  setStreaming(false);
  if (currentVoiceChannelId) report(false);
}

type Share = {
  room: Room;
  ready: boolean;
  wanted: boolean;
  onStart?: () => void;
  /** Refused, failed, or stopped from the phone's own notification. */
  onEnd: () => void;
};

/**
 * Shares the screen for as long as it is wanted. A short loss of the connection
 * only pauses it (see useEncryptedRoomAdmission): asking for consent again each
 * time would be worse.
 */
export function useScreenShare({ room, ready, wanted, onStart, onEnd }: Share) {
  const started = useRef(false);

  useEffect(() => {
    if (!wanted || !ready || started.current) return;
    started.current = true;
    shareScreen(room.localParticipant).then(
      () => {
        if (started.current) onStart?.();
        // Stopped again while the phone was still asking.
        else room.localParticipant.setScreenShareEnabled(false).catch(() => {});
      },
      (error) => {
        if (!started.current) return;
        started.current = false;
        onEnd();
        // Refusing the phone's own question is an answer, not a failure.
        if (error?.name !== 'NotAllowedError') {
          useToastStore.getState().addToast('error', i18n.t('voice:screenShareFailed'));
        }
      },
    );
  }, [room, wanted, ready, onStart, onEnd]);

  useEffect(() => {
    if (!wanted) return undefined;
    const gone = (publication: LocalTrackPublication) => {
      if (publication.source === Track.Source.ScreenShare) onEnd();
    };
    room.on(RoomEvent.LocalTrackUnpublished, gone);
    return () => {
      room.off(RoomEvent.LocalTrackUnpublished, gone);
      started.current = false;
      room.localParticipant.setScreenShareEnabled(false).catch(() => {});
    };
  }, [room, wanted, onEnd]);
}

const began = () => report(true);

/** The screen shared in a voice channel, as the voice store says. */
export function ScreenShare({ room, ready }: { room: Room; ready: boolean }) {
  const wanted = useVoiceStore((s) => s.isStreaming);
  useScreenShare({ room, ready, wanted, onStart: began, onEnd: ended });
  useEffect(() => ended, [room]);
  return null;
}
