import { useState } from 'react';
import { useTranslation } from 'react-i18next';
import { changeEmail } from '../../../../client/src/api/auth';
import { useAuthStore } from '../../../../client/src/stores/authStore';
import { useToastStore } from '../../../../client/src/stores/toastStore';
import type { APIResponse } from '../../../../client/src/types';
import { Button } from '../../ui/controls';
import { useOwner, useTask } from '../hooks';
import { ExactField, Form, Note, PasswordField } from '../parts';

function problem({ code, error = '' }: APIResponse<unknown>) {
  const text = error.toLowerCase();
  if (code === 'ACCOUNT_MISMATCH') return 'securityAccountChanged';
  if (/incorrect|unauthorized/.test(text)) return 'wrongCurrentPassword';
  if (/already in use|exists/.test(text)) return 'emailAlreadyExists';
  if (text.includes('invalid email')) return 'emailInvalid';
  if (text.includes('same as current')) return 'emailSameAsCurrent';
  return 'emailChangeError';
}

export function Email() {
  const { t } = useTranslation('settings');
  const { id, current } = useOwner();
  const address = useAuthStore((s) => s.user?.email);
  const updateUser = useAuthStore((s) => s.updateUser);
  const toast = useToastStore((s) => s.addToast);
  const [email, setEmail] = useState('');
  const [password, setPassword] = useState('');
  const [error, setError] = useState('');
  const [busy, run] = useTask();

  const save = () =>
    run(async () => {
      const wanted = email.trim();
      if (!/^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(wanted)) return setError(t('emailInvalid'));
      if (!password) return setError(t('emailPasswordRequired'));
      setError('');
      const result = await changeEmail(password, wanted, id);
      if (!current()) return;
      if (!result.success) return setError(t(problem(result)));
      updateUser({ email: result.data?.email ?? null });
      setEmail('');
      setPassword('');
      toast('success', t('emailChanged'));
    });

  return (
    <Form>
      <Note testID="current-email">{`${t('currentEmail')}: ${address || t('noEmail')}`}</Note>
      <ExactField
        label={t('newEmail')}
        value={email}
        onChangeText={setEmail}
        placeholder={t('emailPlaceholder')}
        keyboardType="email-address"
        autoComplete="email"
        testID="new-email"
      />
      <PasswordField
        label={t('currentPassword')}
        value={password}
        onChangeText={setPassword}
        testID="proof-password"
      />
      <Note tone="error" testID="error">
        {error}
      </Note>
      <Button
        title={t('changeEmail')}
        busy={busy}
        disabled={!email.trim()}
        onPress={() => void save()}
        testID="change-email"
      />
    </Form>
  );
}
