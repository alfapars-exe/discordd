import { useState } from 'react';
import { useTranslation } from 'react-i18next';
import { useAuthStore } from '../../../../client/src/stores/authStore';
import { Button, SwitchRow } from '../../ui/controls';
import type { SignedOutPage } from '../LoginScreen';
import { ExactField, Note, PasswordField, TextButton } from '../parts';
import { AuthPage } from './AuthPage';
import { useSignIn } from './useSignIn';

export function Login({ open }: SignedOutPage) {
  const { t } = useTranslation('auth');
  const login = useAuthStore((s) => s.login);
  const busy = useAuthStore((s) => s.isLoading);
  const mfaRequired = useAuthStore((s) => s.mfaRequired);
  const disabled = useAuthStore((s) => s.accountDisabled);
  const [name, setName] = useState('');
  const [password, setPassword] = useState('');
  const [code, setCode] = useState('');
  const [restore, setRestore] = useState(false);
  const { submit, edited, error, waiting } = useSignIn(() =>
    login(name.trim(), password, code.trim() || undefined, restore || undefined),
  );
  const ready =
    !!name.trim() &&
    !!password &&
    (!mfaRequired || !!code.trim()) &&
    (!disabled || restore) &&
    !busy &&
    !waiting;
  const send = () => {
    if (ready) submit();
  };

  return (
    <AuthPage title={t('welcomeBack')} subtitle={t('excitedToSeeYou')}>
      <ExactField
        label={t('usernameOrEmail')}
        testID="login-name"
        value={name}
        onChangeText={(value) => {
          setName(value);
          setCode('');
          setRestore(false);
          edited();
        }}
        autoComplete="username"
      />
      <PasswordField
        label={t('password')}
        testID="login-password"
        value={password}
        onChangeText={(value) => {
          setPassword(value);
          setRestore(false);
          edited();
        }}
        onSubmitEditing={send}
      />
      {(mfaRequired || !!code) && (
        <>
          {!error && <Note>{t('mfaRequired')}</Note>}
          <ExactField
            label={t('mfaCode')}
            testID="login-code"
            value={code}
            onChangeText={setCode}
            autoComplete="one-time-code"
            maxLength={64}
            onSubmitEditing={send}
          />
        </>
      )}
      {disabled && (
        <>
          <Note tone="error">{t('accountDisabled')}</Note>
          <SwitchRow
            title={t('restoreAccountConsent')}
            value={restore}
            onChange={setRestore}
            testID="login-restore"
          />
        </>
      )}
      <Note tone="error" testID="login-error">
        {error}
      </Note>
      <Note testID="login-waiting">{waiting}</Note>
      <Button
        title={t('login')}
        busy={busy}
        disabled={!ready}
        onPress={send}
        testID="login-submit"
      />
      <TextButton
        title={t('forgotPassword')}
        onPress={() => open('forgot')}
        testID="login-forgot"
      />
      <TextButton
        title={`${t('needAccount')} ${t('registerLink')}`}
        onPress={() => open('register')}
        testID="login-register"
      />
      <TextButton
        title={t('phone:account.haveVerification')}
        onPress={() => open('verify')}
        testID="login-verify"
      />
    </AuthPage>
  );
}
