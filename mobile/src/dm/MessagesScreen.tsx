import { useTranslation } from 'react-i18next';
import { TabScreen } from '../ui/Screen';

export function MessagesScreen() {
  const { t } = useTranslation('common');
  return <TabScreen title={t('messages')}>{null}</TabScreen>;
}
