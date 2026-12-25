import { useTranslation } from 'react-i18next';
import { dismissWelcome } from '../../../client/src/api/auth';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { Button } from '../ui/controls';
import { Sheet } from '../ui/Sheet';
import { Form, Note } from './parts';

const features = ['welcomeFeature1', 'welcomeFeature2', 'welcomeFeature3', 'welcomeFeature4'];

/** What the app can do, once after the first sign-in to a new account. */
export function Welcome() {
  const { t } = useTranslation('auth');
  const seen = useAuthStore((s) => s.user?.has_seen_welcome);
  const close = () => {
    useAuthStore.getState().updateUser({ has_seen_welcome: true });
    void dismissWelcome();
  };
  return (
    <Sheet open={seen === false} onClose={close} title={t('welcomeTitle')}>
      <Form>
        <Note>{t('welcomeDesc')}</Note>
        {features.map((feature) => (
          <Note key={feature}>{`• ${t(feature)}`}</Note>
        ))}
        <Button title={t('welcomeGotIt')} onPress={close} testID="welcome-close" />
      </Form>
    </Sheet>
  );
}
