import { useTranslation } from 'react-i18next';
import { useDeveloperSettingsStore } from '../../../client/src/stores/developerSettingsStore';
import { SwitchRow } from '../ui/controls';
import { Note } from './parts';

export function Developer() {
  const { t } = useTranslation('settings');
  const on = useDeveloperSettingsStore((s) => s.developerMode);
  const setOn = useDeveloperSettingsStore((s) => s.setDeveloperMode);
  return (
    <>
      <Note>{t('developer.description')}</Note>
      <SwitchRow
        title={t('developer.mode')}
        detail={t('developer.modeDescription')}
        value={on}
        onChange={setOn}
        testID="developer-mode"
      />
    </>
  );
}
