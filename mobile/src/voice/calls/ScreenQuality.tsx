import { useTranslation } from 'react-i18next';
import { useVoiceStore } from '../../../../client/src/stores/voiceStore';
import { SwitchRow } from '../../ui/controls';
import { SelectRow } from '../../ui/inputs';

/** How the own screen is shared; also takes effect on a running share. */
export function ScreenQuality() {
  const { t } = useTranslation(['voice', 'settings']);
  const quality = useVoiceStore((s) => s.screenShareQuality);
  const fps = useVoiceStore((s) => s.screenShareFps);
  const mode = useVoiceStore((s) => s.screenShareMode);
  const lowLatency = useVoiceStore((s) => s.screenShareLowLatency);
  const { setScreenShareQuality, setScreenShareFps, setScreenShareMode, setScreenShareLowLatency } =
    useVoiceStore.getState();
  return (
    <>
      <SelectRow
        title={t('privateScreenQuality')}
        value={quality}
        choices={[
          { value: '720p', title: '720p' },
          { value: '1080p', title: '1080p' },
          { value: '1440p', title: '1440p' },
          { value: 'native', title: t('privateScreenNative') },
        ]}
        onChange={setScreenShareQuality}
        testID="screen-quality"
      />
      <SelectRow
        title={t('privateScreenFps')}
        value={fps}
        choices={[
          { value: 30, title: '30' },
          { value: 60, title: '60' },
          { value: 120, title: '120' },
          ...(fps === -1 ? [{ value: -1 as const, title: t('privateScreenNativeRate') }] : []),
        ]}
        onChange={setScreenShareFps}
        testID="screen-fps"
      />
      <SelectRow
        title={t('settings:screenShareMode')}
        value={mode}
        choices={[
          { value: 'motion', title: t('settings:screenShareModeMotion') },
          { value: 'detail', title: t('settings:screenShareModeDetail') },
        ]}
        onChange={setScreenShareMode}
        testID="screen-mode"
      />
      <SwitchRow
        title={t('settings:screenShareLowLatency')}
        value={lowLatency}
        onChange={setScreenShareLowLatency}
        testID="screen-low-latency"
      />
    </>
  );
}
