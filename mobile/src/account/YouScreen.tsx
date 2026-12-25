import { useTranslation } from 'react-i18next';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { Row } from '../ui/controls';
import { TabScreen } from '../ui/Screen';

export function YouScreen() {
  const { t } = useTranslation(['common', 'auth']);
  const user = useAuthStore((s) => s.user);
  const logout = useAuthStore((s) => s.logout);
  return (
    <TabScreen title={user?.display_name || user?.username || ''}>
      <Row title={t('auth:logout')} danger onPress={() => void logout()} testID="logout" />
    </TabScreen>
  );
}
