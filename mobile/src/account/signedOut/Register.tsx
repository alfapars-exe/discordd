import { useState } from 'react';
import { useTranslation } from 'react-i18next';
import { useAuthStore } from '../../../../client/src/stores/authStore';
import { newPasswordError } from '../../../../client/src/utils/passwordPolicy';
import { Button, Field, SwitchRow } from '../../ui/controls';
import type { SignedOutPage } from '../LoginScreen';
import { ExactField, Note, PasswordField, TextButton } from '../parts';
import { AuthPage } from './AuthPage';
import { Legal, type LegalText } from './Legal';
import { useSignIn } from './useSignIn';

export function Register({ open }: SignedOutPage) {
  const { t } = useTranslation('auth');
  const register = useAuthStore((s) => s.register);
  const busy = useAuthStore((s) => s.isLoading);
  const [username, setUsername] = useState('');
  const [displayName, setDisplayName] = useState('');
  const [email, setEmail] = useState('');
  const [password, setPassword] = useState('');
  const [again, setAgain] = useState('');
  const [agreed, setAgreed] = useState(false);
  const [problem, setProblem] = useState('');
  const [legal, setLegal] = useState<LegalText>();
  const { submit, edited, error, waiting } = useSignIn(() =>
    register(username, password, displayName.trim() || undefined, email.trim()),
  );
  const ready =
    !!username && !!email.trim() && !!password && !!again && agreed && !busy && !waiting;

  const edit = (set: (value: string) => void) => (value: string) => {
    set(value);
    setProblem('');
    edited();
  };
  const send = () => {
    if (!ready) return;
    const weak = newPasswordError(password);
    if (!/^\w{3,32}$/.test(username)) setProblem(t('phone:account.usernameRule'));
    else if (!/^[^\s@]+@[^\s@]+$/.test(email.trim())) setProblem(t('invalidEmail'));
    else if (password !== again) setProblem(t('passwordsDoNotMatch'));
    else if (weak) setProblem(t(weak));
    else submit();
  };

  return (
    <AuthPage title={t('createAccount')}>
      <ExactField
        label={t('username')}
        value={username}
        onChangeText={edit(setUsername)}
        autoComplete="username-new"
        maxLength={32}
        testID="register-name"
      />
      <Field
        label={t('displayName')}
        value={displayName}
        onChangeText={edit(setDisplayName)}
        maxLength={32}
        testID="register-display-name"
      />
      <ExactField
        label={t('email')}
        value={email}
        onChangeText={edit(setEmail)}
        placeholder={t('emailPlaceholder')}
        keyboardType="email-address"
        autoComplete="email"
        testID="register-email"
      />
      <PasswordField
        label={t('password')}
        value={password}
        onChangeText={edit(setPassword)}
        autoComplete="new-password"
        testID="register-password"
      />
      <PasswordField
        label={t('confirmPassword')}
        value={again}
        onChangeText={edit(setAgain)}
        autoComplete="new-password"
        onSubmitEditing={send}
        testID="register-again"
      />
      <SwitchRow
        title={[
          t('agreeToTermsPre'),
          t('termsLink'),
          t('agreeToTermsMid'),
          t('privacyLink'),
          t('agreeToTermsPost'),
        ].join('')}
        value={agreed}
        onChange={setAgreed}
        testID="register-agree"
      />
      <TextButton
        title={t('termsLink')}
        onPress={() => setLegal('terms')}
        testID="register-terms"
      />
      <TextButton
        title={t('privacyLink')}
        onPress={() => setLegal('privacy')}
        testID="register-privacy"
      />
      <Note tone="error" testID="register-error">
        {problem || error}
      </Note>
      <Note>{waiting}</Note>
      <Button
        title={t('register')}
        busy={busy}
        disabled={!ready}
        onPress={send}
        testID="register-submit"
      />
      <TextButton
        title={`${t('alreadyHaveAccount')} ${t('loginLink')}`}
        onPress={() => open('login')}
        testID="back-to-login"
      />
      <Legal text={legal} onClose={() => setLegal(undefined)} />
    </AuthPage>
  );
}
