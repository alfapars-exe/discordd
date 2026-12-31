import { useEffect, useRef } from 'react';
import {
  RoomEvent,
  Track,
  type LocalParticipant,
  type LocalTrackPublication,
  type LocalVideoTrack,
  type Room,
} from 'livekit-client';
import i18n from '../../../client/src/i18n';
import { useToastStore } from '../../../client/src/stores/toastStore';
import { useVoiceStore } from '../../../client/src/stores/voiceStore';
import { resolveScreenSharePublishDefaults } from '../../../client/src/utils/screenShareProfile';
import {
  isScreenShareReconfiguring,
  LiveKitScreenShareUpdater,
  type ScreenShareUpdate,
} from '../../../client/src/webrtc/livekitScreenShareUpdate';
import { prepareScreenCapture, screenPixels, stopAsking } from './screenCapture';

/** What the share settings of this person come to now. */
function profile(): ScreenShareUpdate {
  const settings = useVoiceStore.getState();
  const display = screenPixels();
  const { screenShareCapture, screenSharePublish } = resolveScreenSharePublishDefaults(
    settings,
    display,
  );
  return {
    settings,
    display,
    contentHint: screenShareCapture.contentHint,
    // Every phone has VP8; an encrypted track can have no second codec to fall back on.
    publish: { ...screenSharePublish, videoCodec: 'vp8', backupCodec: false },
  };
}

/** The phone asks for consent itself, every time. It gives the picture only, no sound. */
async function shareScreen(participant: LocalParticipant) {
  prepareScreenCapture();
  const now = profile();
  const { contentHint, publish } = now;
  const publication = await participant.setScreenShareEnabled(
    true,
    { contentHint, audio: false },
    publish,
  );
  return { now, track: publication?.track as LocalVideoTrack | undefined };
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
  const updater = useRef<LiveKitScreenShareUpdater | undefined>(undefined);

  useEffect(() => {
    if (!wanted || !ready || started.current) return;
    started.current = true;
    shareScreen(room.localParticipant).then(
      ({ now, track }) => {
        // Stopped again while the phone was still asking.
        if (!started.current) {
          room.localParticipant.setScreenShareEnabled(false).catch(() => {});
          return;
        }
        if (track) {
          updater.current = new LiveKitScreenShareUpdater(
            room.localParticipant,
            track,
            () => started.current,
            now,
          );
        }
        onStart?.();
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
      if (publication.source !== Track.Source.ScreenShare) return;
      // Published anew for another quality, not stopped.
      if (!isScreenShareReconfiguring(publication.track)) onEnd();
    };
    room.on(RoomEvent.LocalTrackUnpublished, gone);
    return () => {
      room.off(RoomEvent.LocalTrackUnpublished, gone);
      started.current = false;
      stopAsking();
      updater.current?.dispose();
      updater.current = undefined;
      room.localParticipant.setScreenShareEnabled(false).catch(() => {});
    };
  }, [room, wanted, onEnd]);

  // Another quality reaches a running share, without asking for consent again.
  const quality = useVoiceStore((s) => s.screenShareQuality);
  const fps = useVoiceStore((s) => s.screenShareFps);
  const mode = useVoiceStore((s) => s.screenShareMode);
  const lowLatency = useVoiceStore((s) => s.screenShareLowLatency);
  useEffect(() => {
    if (!wanted || !ready) return undefined;
    const timer = setTimeout(() => {
      const share = updater.current;
      if (!share) return;
      // Back after a loss of the connection.
      if (share.isSuspended) share.resume(() => started.current);
      share.update(profile()).catch(() => {
        useToastStore.getState().addToast('error', i18n.t('voice:screenShareQualityFailed'));
      });
    }, 200);
    return () => clearTimeout(timer);
  }, [wanted, ready, quality, fps, mode, lowLatency]);
}

const began = () => report(true);

/** The screen shared in a voice channel, as the voice store says. */
export function ScreenShare({ room, ready }: { room: Room; ready: boolean }) {
  const wanted = useVoiceStore((s) => s.isStreaming);
  useScreenShare({ room, ready, wanted, onStart: began, onEnd: ended });
  useEffect(() => ended, [room]);
  return null;
}
