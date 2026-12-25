import { useEffect, useRef } from 'react';
import { Dimensions, PixelRatio } from 'react-native';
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

const pixels = () => {
  const { width, height } = Dimensions.get('screen');
  const [long, short] = [Math.max(width, height), Math.min(width, height)];
  return {
    width: PixelRatio.getPixelSizeForLayoutSize(long),
    height: PixelRatio.getPixelSizeForLayoutSize(short),
    refreshRate: 60,
  };
};

/** The phone asks for consent itself, every time. It gives the picture only, no sound. */
export function shareScreen(participant: LocalParticipant) {
  const { screenShareCapture, screenSharePublish } = resolveScreenSharePublishDefaults(
    useVoiceStore.getState(),
    pixels(),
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

/**
 * Shares the screen for as long as the voice store says so. A short loss of the
 * connection only pauses it (see useEncryptedRoomAdmission): asking for consent
 * again each time would be worse.
 */
export function ScreenShare({ room, ready }: { room: Room; ready: boolean }) {
  const wanted = useVoiceStore((s) => s.isStreaming);
  const started = useRef(false);

  useEffect(() => {
    if (!wanted || !ready || started.current) return;
    started.current = true;
    shareScreen(room.localParticipant).then(
      () => {
        if (started.current) report(true);
        // Stopped again while the phone was still asking.
        else room.localParticipant.setScreenShareEnabled(false).catch(() => {});
      },
      (error) => {
        if (!started.current) return;
        started.current = false;
        ended();
        // Refusing the phone's own question is an answer, not a failure.
        if (error?.name !== 'NotAllowedError') {
          useToastStore.getState().addToast('error', i18n.t('voice:screenShareFailed'));
        }
      },
    );
  }, [room, wanted, ready]);

  useEffect(() => {
    if (!wanted) return undefined;
    // The person can also stop it from the phone's own notification.
    const gone = (publication: LocalTrackPublication) => {
      if (publication.source === Track.Source.ScreenShare) ended();
    };
    room.on(RoomEvent.LocalTrackUnpublished, gone);
    return () => {
      room.off(RoomEvent.LocalTrackUnpublished, gone);
      started.current = false;
      room.localParticipant.setScreenShareEnabled(false).catch(() => {});
    };
  }, [room, wanted]);
  useEffect(() => ended, [room]);
  return null;
}
