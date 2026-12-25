import { useCallback, useEffect, useLayoutEffect, useState } from 'react';
import type { Room } from 'livekit-client';
import { liveMicrophone, releaseLiveMicrophone } from '../../../../client/src/audio/liveMicrophone';
import { invalidateCaptureAdmission } from '../../../../client/src/audio/microphoneAdmission';
import { microphoneSettings, settingsEqual } from '../../../../client/src/audio/microphoneSettings';
import { privateCaptureConflict } from '../../../../client/src/audio/privateCallState';
import {
  isCurrentGroupCall,
  useGroupCallStore,
} from '../../../../client/src/stores/groupCallStore';
import {
  clearPrivateCaptureFailure,
  latchPrivateCaptureFailure,
  useMicrophoneCaptureViewStore,
} from '../../../../client/src/stores/microphoneCaptureViewStore';
import { useP2PCallStore } from '../../../../client/src/stores/p2pCallStore';
import { useVoiceStore } from '../../../../client/src/stores/voiceStore';
import { useGroupRoom } from './liveGroup';

type Options = {
  room: Room;
  nonce: string;
  wanted: boolean;
  onReady: (ready: boolean) => void;
};

/**
 * The microphone of a group call, as the web's GroupDMCallAudio keeps it. Its
 * own mute never touches another call, and another call silences it for good.
 * Used only while the room may send.
 */
export function useGroupMicrophone({ room, nonce, wanted, onReady }: Options) {
  const failed = useMicrophoneCaptureViewStore((s) => s.privateFailure?.nonce === nonce);
  const [attempt, setAttempt] = useState(0);
  const retry = useCallback(() => {
    clearPrivateCaptureFailure(nonce);
    setAttempt((count) => count + 1);
  }, [nonce]);
  useEffect(() => {
    useGroupRoom.setState({ microphoneFailed: failed, retryMicrophone: retry });
  }, [failed, retry]);

  useLayoutEffect(() => {
    const participant = room.localParticipant;
    const microphone = liveMicrophone(participant, 'private');
    const { ownerId, generation } = useGroupCallStore.getState().session!;
    let active = true;
    let pressed = false;
    const fail = () => {
      if (active) latchPrivateCaptureFailure(nonce, ownerId, generation);
    };
    const release = () => {
      active = false;
      microphone.setEnabled(false).catch(() => {});
      void releaseLiveMicrophone(participant, microphone);
    };
    const apply = () => {
      if (!active) return;
      const { isDeafened, inputMode } = useVoiceStore.getState();
      const quiet = failed || isDeafened || privateCaptureConflict();
      if (quiet || inputMode !== 'push_to_talk') pressed = false;
      const open = wanted && !quiet && (inputMode !== 'push_to_talk' || pressed);
      microphone.setEnabled(open).catch(fail);
    };
    const talk = (event: Event) => {
      const { inputMode, pttKey } = useVoiceStore.getState();
      if (inputMode !== 'push_to_talk' || (event as KeyboardEvent).code !== pttKey) return;
      pressed = event.type === 'keydown';
      apply();
    };
    const stops = [
      microphone.subscribe(() => {
        const { phase } = microphone.getStatus();
        if (phase === 'failed') fail();
        onReady(phase === 'ready');
      }),
      useVoiceStore.subscribe((now, before) => {
        if (!settingsEqual(microphoneSettings(now), microphoneSettings(before))) {
          microphone.refresh().catch(fail);
        }
        if (
          now.isDeafened !== before.isDeafened ||
          now.inputMode !== before.inputMode ||
          now.currentVoiceChannelId !== before.currentVoiceChannelId
        ) {
          apply();
        }
      }),
      useP2PCallStore.subscribe((now, before) => {
        if (now.activeCall !== before.activeCall) apply();
      }),
      useGroupCallStore.subscribe(() => {
        if (!active || isCurrentGroupCall(nonce)) return;
        invalidateCaptureAdmission(participant);
        release();
      }),
    ];
    // The button of the page speaks through the shared key of push to talk.
    document.addEventListener('keydown', talk);
    document.addEventListener('keyup', talk);
    apply();
    return () => {
      stops.forEach((stop) => stop());
      document.removeEventListener('keydown', talk);
      document.removeEventListener('keyup', talk);
      onReady(false);
      release();
    };
  }, [room, nonce, wanted, failed, attempt, onReady]);
}
