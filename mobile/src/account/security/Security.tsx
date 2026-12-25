import { StackActions, useNavigation } from '@react-navigation/native';
import { useTranslation } from 'react-i18next';
import { Row, SwitchRow } from '../../ui/controls';
import { setPrivacy, usePrivacy } from '../privacy';
import { securityPages } from '../sections';

export function Security() {
  const { t } = useTranslation('settings');
  const navigation = useNavigation();
  const { clipVoiceConsent = false } = usePrivacy();
  return (
    <>
      {securityPages.map(({ id, title, icon }) => (
        <Row
          key={id}
          title={t(title)}
          icon={icon}
          danger={id === 'security-deletion'}
          onPress={() => navigation.dispatch(StackActions.push('Settings', { section: id }))}
          testID={`section-${id}`}
        />
      ))}
      <SwitchRow
        title={t('privacyControls.clipVoiceConsent')}
        detail={t('privacyControls.clipVoiceConsentHint')}
        value={clipVoiceConsent}
        onChange={(value) => setPrivacy(() => ({ clipVoiceConsent: value }))}
        testID="clip-consent"
      />
    </>
  );
}
