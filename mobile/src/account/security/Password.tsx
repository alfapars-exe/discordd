import { useState } from 'react';
import { useTranslation } from 'react-i18next';
import { changePassword } from '../../../../client/src/api/auth';
import { useToastStore } from '../../../../client/src/stores/toastStore';
import type { APIResponse } from '../../../../client/src/types';
import { newPasswordError } from '../../../../client/src/utils/passwordPolicy';
import { Button } from '../../ui/controls';
import { leave, useOwner, useTask } from '../hooks';
import { Form, Note, PasswordField } from '../parts';

function problem({ code, error = '' }: APIResponse<unknown>) {
  const text = error.toLowerCase();
  if (code === 'ACCOUNT_MISMATCH') return 'securityAccountChanged';
  if (/incorrect|unauthorized/.test(text)) return 'wrongCurrentPassword';
  if (text.includes('at least 8')) return 'passwordTooShort';
  if (text.includes('at most 72')) return 'passwordTooLong';
  return 'passwordChangeError';
}

export function Password() {
  const { t } = useTranslation('settings');
  const { id, current } = useOwner();
  const toast = useToastStore((s) => s.addToast);
  const [password, setPassword] = useState('');
  const [wanted, setWanted] = useState('');
  const [again, setAgain] = useState('');
  const [error, setError] = useState('');
  const [busy, run] = useTask();

  const save = () =>
    run(async () => {
      const weak = newPasswordError(wanted);
      if (weak) return setError(t(`auth:${weak}`));
      if (wanted !== again) return setError(t('passwordMismatch'));
      setError('');
      const result = await changePassword(password, wanted, id);
      if (!current()) return;
      if (!result.success) return setError(t(problem(result)));
      toast('success', t('passwordChanged'));
      // The server has ended every sign-in, this one too.
      await leave(id);
    });

  return (
    <Form>
      <PasswordField
        label={t('currentPassword')}
        value={password}
        onChangeText={setPassword}
        testID="proof-password"
      />
      <PasswordField
        label={t('newPassword')}
        value={wanted}
        onChangeText={setWanted}
        autoComplete="new-password"
        testID="new-password"
      />
      <PasswordField
        label={t('confirmNewPassword')}
        value={again}
        onChangeText={setAgain}
        autoComplete="new-password"
        testID="new-password-again"
      />
      <Note tone="error" testID="error">
        {error}
      </Note>
      <Button
        title={t('changePassword')}
        busy={busy}
        disabled={!password || !wanted || !again}
        onPress={() => void save()}
        testID="change-password"
      />
    </Form>
  );
}
