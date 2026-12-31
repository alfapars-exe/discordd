import { useEffect, useState } from 'react';
import { useTranslation } from 'react-i18next';
import {
  getEmailVerification,
  requestEmailVerification,
} from '../../../../client/src/api/emailVerification';
import { Button } from '../../ui/controls';
import { useLoad, useOwner, useTask } from '../hooks';
import { Form, Loaded, Note } from '../parts';

const problems: Record<string, string> = {
  EMAIL_DELIVERY_UNAVAILABLE: 'verification.unavailable',
  EMAIL_STATE_CHANGED: 'verification.changed',
  EMAIL_VERIFICATION_COOLDOWN: 'verification.cooldown',
};

export function EmailVerification() {
  const { t } = useTranslation('settings');
  const { id, current } = useOwner();
  const { data, loading, failed, refresh } = useLoad(getEmailVerification);
  const [busy, run] = useTask();
  const [wait, setWait] = useState(0);
  const [accepted, setAccepted] = useState(false);
  const [error, setError] = useState('');

  useEffect(() => setWait(data?.retry_after ?? 0), [data]);
  useEffect(() => {
    if (wait <= 0) return;
    const timer = setTimeout(() => setWait(wait - 1), 1000);
    return () => clearTimeout(timer);
  }, [wait]);

  const send = () =>
    run(async () => {
      if (!data) return;
      setAccepted(false);
      setError('');
      const result = await requestEmailVerification(id, data.generation, current);
      if (!current()) return;
      if (result.success && result.data?.accepted) setAccepted(true);
      else setError(t(problems[result.code ?? ''] ?? 'verification.sendError'));
      await refresh();
    });

  const open = data?.email && !data.verified && !failed;
  return (
    <Form>
      <Note>{t('verification.description')}</Note>
      {data && !failed && (
        <Note tone={data.verified ? 'good' : 'plain'} testID="verification-state">
          {data.email && `${data.email}\n`}
          {t(
            !data.email
              ? 'verification.noEmail'
              : data.verified
              ? 'verification.verified'
              : 'verification.unverified',
          )}
        </Note>
      )}
      {open && !data.delivery_available && <Note>{t('verification.unavailable')}</Note>}
      {accepted && <Note tone="good">{t('verification.accepted')}</Note>}
      <Note tone="error" testID="error">
        {error}
      </Note>
      {open && wait > 0 && <Note>{t('verification.retryAfter', { count: wait })}</Note>}
      {open && (
        <Button
          title={t('verification.send')}
          busy={busy}
          disabled={!data.delivery_available || wait > 0 || loading}
          onPress={() => void send()}
          testID="send-verification"
        />
      )}
      <Loaded
        loading={loading}
        failed={failed}
        error={t('verification.loadError')}
        refresh={t('verification.refresh')}
        onRefresh={() => void refresh()}
      />
    </Form>
  );
}
