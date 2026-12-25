import { useTranslation } from 'react-i18next';
import { TabScreen } from '../ui/Screen';

export function InboxScreen() {
  const { t } = useTranslation('common');
  return <TabScreen title={t('shellNotifications')}>{null}</TabScreen>;
}
