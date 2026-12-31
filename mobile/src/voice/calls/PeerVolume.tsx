import { useTranslation } from 'react-i18next';
import {
  VOICE_PEER_VOLUME_RANGE,
  voicePeerVolume,
} from '../../../../client/src/stores/voicePreferenceMaps';
import { useVoiceStore } from '../../../../client/src/stores/voiceStore';
import { Slider } from '../../ui/inputs';

const percent = (value: number) => `${value}%`;

/** How loud someone in a private call is to this person; remembered for the next one. */
export function PeerVolume({ id, shares }: { id: string; shares: boolean }) {
  const { t } = useTranslation('voice');
  const voices = useVoiceStore((s) => s.userVolumes);
  const screens = useVoiceStore((s) => s.screenShareVolumes);
  const { setUserVolume, setScreenShareVolume } = useVoiceStore.getState();
  const [min, max] = VOICE_PEER_VOLUME_RANGE;
  const range = { min, max, step: 5, show: percent };
  return (
    <>
      <Slider
        {...range}
        title={t('p2pMicrophoneVolume')}
        value={voicePeerVolume(voices, id)}
        onDone={(value) => setUserVolume(id, value)}
        testID="call-volume"
      />
      {shares && (
        <Slider
          {...range}
          title={t('p2pScreenAudioVolume')}
          value={voicePeerVolume(screens, id)}
          onDone={(value) => setScreenShareVolume(id, value)}
          testID="call-screen-volume"
        />
      )}
    </>
  );
}
