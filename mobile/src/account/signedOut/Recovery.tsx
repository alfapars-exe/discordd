import { useState } from 'react';
import { useTranslation } from 'react-i18next';
import { forgotPassword, resetPassword } from '../../../../client/src/api/auth';
import { localizeAuthError } from '../../../../client/src/utils/authErrors';
import { newPasswordError } from '../../../../client/src/utils/passwordPolicy';
import { Button } from '../../ui/controls';
import type { SignedOutPage } from '../LoginScreen';
import { ExactField, Note, PasswordField, TextButton } from '../parts';
import { AuthPage } from './AuthPage';
import { linkToken } from './linkToken';

export function ForgotPassword({ open }: SignedOutPage) {
  const { t } = useTranslation('auth');
  const [name, setName] = useState('');
  const [busy, setBusy] = useState(false);
  const [sent, setSent] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const send = async () => {
    if (!name.trim() || busy) return;
    setBusy(true);
    setError(null);
    const result = await forgotPassword(name.trim());
    setBusy(false);
    if (result.success) setSent(true);
    else setError(localizeAuthError(result.error, t) ?? t('networkError'));
  };

  return (
    <AuthPage
      title={t(sent ? 'resetLinkSent' : 'forgotPasswordTitle')}
      subtitle={t(sent ? 'resetLinkSentSubtitle' : 'forgotPasswordSubtitle')}
    >
      {!sent && (
        <>
          <ExactField
            label={t('usernameOrEmail')}
            value={name}
            onChangeText={setName}
            autoComplete="username"
            onSubmitEditing={send}
            testID="forgot-name"
          />
          <Note tone="error" testID="forgot-error">
            {error}
          </Note>
          <Button
            title={t('sendResetLink')}
            busy={busy}
            disabled={!name.trim()}
            onPress={send}
            testID="forgot-submit"
          />
        </>
      )}
      <TextButton
        title={t('phone:account.haveReset')}
        onPress={() => open('reset')}
        testID="forgot-have-link"
      />
      <TextButton title={t('backToLogin')} onPress={() => open('login')} testID="back-to-login" />
    </AuthPage>
  );
}

export function ResetPassword({ open }: SignedOutPage) {
  const { t } = useTranslation('auth');
  const [link, setLink] = useState('');
  const [password, setPassword] = useState('');
  const [again, setAgain] = useState('');
  const [busy, setBusy] = useState(false);
  const [done, setDone] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const send = async () => {
    const token = linkToken(link);
    if (!token || !password || !again || busy) return;
    const weak = newPasswordError(password);
    if (password !== again) return setError(t('passwordsDoNotMatch'));
    if (weak) return setError(t(weak));
    setBusy(true);
    setError(null);
    const result = await resetPassword(token, password);
    setBusy(false);
    if (result.success) {
      setPassword('');
      setAgain('');
      setDone(true);
    } else setError(localizeAuthError(result.error, t) ?? t('resetPasswordError'));
  };

  if (done) {
    return (
      <AuthPage title={t('resetSuccess')} subtitle={t('resetSuccessSubtitle')}>
        <Button title={t('goToLogin')} onPress={() => open('login')} testID="back-to-login" />
      </AuthPage>
    );
  }
  return (
    <AuthPage title={t('resetPasswordTitle')} subtitle={t('phone:account.resetHint')}>
      <ExactField
        label={t('phone:account.emailedLink')}
        value={link}
        onChangeText={setLink}
        testID="reset-link"
      />
      <PasswordField
        label={t('newPassword')}
        value={password}
        onChangeText={setPassword}
        autoComplete="new-password"
        testID="reset-password"
      />
      <PasswordField
        label={t('confirmNewPassword')}
        value={again}
        onChangeText={setAgain}
        autoComplete="new-password"
        onSubmitEditing={send}
        testID="reset-again"
      />
      <Note tone="error" testID="reset-error">
        {error}
      </Note>
      <Button
        title={t('resetPassword')}
        busy={busy}
        disabled={!link.trim() || !password || !again}
        onPress={send}
        testID="reset-submit"
      />
      <TextButton title={t('backToLogin')} onPress={() => open('login')} testID="back-to-login" />
    </AuthPage>
  );
}
