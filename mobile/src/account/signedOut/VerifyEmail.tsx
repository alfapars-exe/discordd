import { useState } from 'react';
import { useTranslation } from 'react-i18next';
import { verifyEmail } from '../../../../client/src/api/emailVerification';
import { Button } from '../../ui/controls';
import type { SignedOutPage } from '../LoginScreen';
import { ExactField, Note, TextButton } from '../parts';
import { AuthPage } from './AuthPage';
import { linkToken } from './linkToken';

const problems: Record<string, string> = {
  EMAIL_VERIFICATION_INVALID: 'verificationInvalid',
  EMAIL_VERIFICATION_RATE_LIMITED: 'verificationRateLimited',
};

export function VerifyEmail({ open }: SignedOutPage) {
  const { t } = useTranslation('auth');
  const [link, setLink] = useState('');
  const [busy, setBusy] = useState(false);
  const [done, setDone] = useState(false);
  const [error, setError] = useState('');

  const send = async () => {
    const token = linkToken(link);
    if (!/^[a-f0-9]{64}$/i.test(token)) return setError(t('verificationInvalid'));
    setBusy(true);
    setError('');
    const result = await verifyEmail(token);
    setBusy(false);
    if (result.success && result.data?.verified) setDone(true);
    else setError(t(problems[result.code ?? ''] ?? 'verificationError'));
  };

  return (
    <AuthPage title={t('verificationTitle')} subtitle={t('verificationDescription')}>
      {done ? (
        <Note tone="good" testID="verify-done">
          {t('verificationSuccess')}
        </Note>
      ) : (
        <>
          <ExactField
            label={t('phone:account.emailedLink')}
            value={link}
            onChangeText={setLink}
            testID="verify-link"
          />
          <Note tone="error" testID="verify-error">
            {error}
          </Note>
          <Button
            title={t('verificationConfirm')}
            busy={busy}
            disabled={!link.trim()}
            onPress={send}
            testID="verify-submit"
          />
        </>
      )}
      <TextButton title={t('backToLogin')} onPress={() => open('login')} testID="back-to-login" />
    </AuthPage>
  );
}
