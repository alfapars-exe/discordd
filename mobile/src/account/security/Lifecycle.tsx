import { useState } from 'react';
import { useTranslation } from 'react-i18next';
import { disableAccount } from '../../../../client/src/api/accountLifecycle';
import { mfaErrorKey } from '../../../../client/src/components/settings/mfaErrorKey';
import { useConfirm } from '../../../../client/src/hooks/useConfirm';
import { Button } from '../../ui/controls';
import { leave, useOwner, useTask } from '../hooks';
import { Form, Note, Proof } from '../parts';

export function Lifecycle() {
  const { t } = useTranslation('settings');
  const confirm = useConfirm();
  const { id, current } = useOwner();
  const [password, setPassword] = useState('');
  const [code, setCode] = useState('');
  const [error, setError] = useState('');
  const [busy, run] = useTask();

  const disable = () =>
    run(async () => {
      const sure = await confirm({
        title: t('lifecycle.disableTitle'),
        message: t('lifecycle.confirm'),
        confirmLabel: t('lifecycle.disable'),
        cancelLabel: t('sessions.cancel'),
        danger: true,
      });
      if (!sure || !current()) return;
      setError('');
      const result = await disableAccount(id, password, code.trim(), current);
      if (!current()) return;
      if (result.success && result.data?.disabled) return leave(id);
      setError(t(mfaErrorKey(result.code) ?? 'lifecycle.error'));
    });

  return (
    <Form>
      <Note>{t('lifecycle.description')}</Note>
      <Proof password={password} code={code} onPassword={setPassword} onCode={setCode} />
      <Note tone="error" testID="error">
        {error}
      </Note>
      <Button
        title={t('lifecycle.disable')}
        kind="danger"
        busy={busy}
        disabled={!password}
        onPress={() => void disable()}
        testID="disable-account"
      />
    </Form>
  );
}
