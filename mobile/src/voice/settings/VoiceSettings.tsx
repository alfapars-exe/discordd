import { useState } from 'react';
import { useTranslation } from 'react-i18next';
import { useVoiceStore } from '../../../../client/src/stores/voiceStore';
import { Note } from '../../preferences/parts';
import { Heading, Row, SwitchRow } from '../../ui/controls';
import { SelectRow, Slider } from '../../ui/inputs';
import { useCallRuns } from '../callAudio';
import { ScreenQuality } from '../calls/ScreenQuality';
import { OutputSheet } from '../OutputSheet';
import { CameraSettings } from './CameraSettings';
import { MicrophoneLevel } from './MicrophoneLevel';
import { SoundPreviews } from './SoundPreviews';

const percent = (value: number) => `${value}%`;

/** The voice settings of the web client that a phone can follow. */
export function VoiceSettings() {
  const { t } = useTranslation(['settings', 'phone']);
  const inputMode = useVoiceStore((s) => s.inputMode);
  const noiseReduction = useVoiceStore((s) => s.noiseReduction);
  const micProfile = useVoiceStore((s) => s.micProfile);
  const masterVolume = useVoiceStore((s) => s.masterVolume);
  const sounds = useVoiceStore((s) => s.soundsEnabled);
  const calling = useCallRuns();
  const [outputs, setOutputs] = useState(false);
  const { setInputMode, setNoiseReduction, setMicProfile, setMasterVolume, setSoundsEnabled } =
    useVoiceStore.getState();
  const music = micProfile === 'muzik';
  return (
    <>
      <Heading>{t('phone:voice.microphone')}</Heading>
      <SelectRow
        title={t('voiceInputMode')}
        value={inputMode}
        choices={[
          { value: 'voice_activity', title: t('voiceActivity') },
          { value: 'push_to_talk', title: t('pushToTalk') },
        ]}
        onChange={setInputMode}
        testID="voice-input-mode"
      />
      <Note>
        {t(inputMode === 'push_to_talk' ? 'phone:voice.pushToTalkHint' : 'voiceActivityDesc')}
      </Note>
      <SwitchRow
        title={t('noiseReduction')}
        detail={t('phone:voice.noiseHint')}
        // The music profile leaves the sound as it is.
        value={noiseReduction && !music}
        disabled={music}
        onChange={setNoiseReduction}
        testID="voice-noise"
      />
      <SelectRow
        title={t('micProfile')}
        value={micProfile}
        choices={[
          { value: 'konusma', title: t('micProfileSpeech') },
          { value: 'muzik', title: t('micProfileMusic') },
        ]}
        onChange={setMicProfile}
        testID="voice-profile"
      />
      <Note>{t(music ? 'micProfileMusicWarning' : 'micProfileSpeechDesc')}</Note>
      <MicrophoneLevel />

      <Heading>{t('phone:voice.sound')}</Heading>
      <Slider
        title={t('masterVolume')}
        value={masterVolume}
        min={0}
        max={100}
        show={percent}
        onDone={setMasterVolume}
        testID="voice-master-volume"
      />
      <Row
        title={t('phone:voice.output')}
        detail={calling ? undefined : t('phone:voice.outputLater')}
        icon="headphones"
        onPress={calling ? () => setOutputs(true) : undefined}
        testID="voice-settings-output"
      />
      <SwitchRow
        title={t('joinLeaveSounds')}
        detail={t('joinLeaveSoundsDesc')}
        value={sounds}
        onChange={setSoundsEnabled}
        testID="voice-sounds"
      />
      <SoundPreviews />

      <CameraSettings />

      <Heading>{t('phone:voice.screen')}</Heading>
      <ScreenQuality />
      <OutputSheet open={outputs} onClose={() => setOutputs(false)} />
    </>
  );
}
