import { useState } from 'react';
import { useTranslation } from 'react-i18next';
import { getSessions, revokeSession, type AuthSession } from '../../../../client/src/api/sessions';
import { mfaErrorKey } from '../../../../client/src/components/settings/mfaErrorKey';
import { useConfirm } from '../../../../client/src/hooks/useConfirm';
import { formatDateTime } from '../../../../client/src/utils/dateFormat';
import { Button, Heading } from '../../ui/controls';
import { leave, useLoad, useOwner, useTask } from '../hooks';
import { Form, Loaded, Note, Proof } from '../parts';

const clients: Record<string, string> = { electron: 'sessions.desktop', web: 'sessions.web' };

export function Sessions() {
  const { t } = useTranslation('settings');
  const confirm = useConfirm();
  const { id: owner, current } = useOwner();
  const { data, setData, loading, failed, refresh } = useLoad(getSessions);
  const [password, setPassword] = useState('');
  const [code, setCode] = useState('');
  const [error, setError] = useState('');
  const [revoked, setRevoked] = useState(0);
  const [busy, run] = useTask();
  const sessions = data?.sessions ?? [];
  const off = busy || !password;

  /** One session, or all but this one. */
  const revoke = (session: AuthSession | 'others') =>
    run(async () => {
      const others = session === 'others';
      const sure = await confirm({
        title: t(others ? 'sessions.revokeOthers' : 'sessions.revoke'),
        message: t(
          others
            ? 'sessions.confirmOthers'
            : session.current
            ? 'sessions.confirmSelf'
            : 'sessions.confirmOne',
        ),
        confirmLabel: t('sessions.revoke'),
        cancelLabel: t('sessions.cancel'),
        danger: true,
      });
      if (!sure || !current()) return;
      setError('');
      setRevoked(0);
      const target = others ? 'others' : session.id;
      const result = await revokeSession(owner, target, password, code.trim(), current);
      if (!current()) return;
      if (!result.success || !result.data) {
        setError(t(mfaErrorKey(result.code) ?? 'sessions.revokeError'));
        return;
      }
      setPassword('');
      setCode('');
      if (result.data.current_revoked) return leave(owner);
      setData(
        data && {
          ...data,
          sessions: sessions.filter((one) => (others ? one.current : one.id !== target)),
        },
      );
      setRevoked(result.data.revoked_count);
      await refresh();
    });

  return (
    <>
      <Form>
        <Note>{t('sessions.description')}</Note>
        <Proof password={password} code={code} onPassword={setPassword} onCode={setCode} />
        <Note tone="error" testID="error">
          {error}
        </Note>
        {revoked > 0 && (
          <Note tone="good" testID="revoked">
            {t('sessions.revoked', { count: revoked })}
          </Note>
        )}
        <Button
          title={t('sessions.revokeOthers')}
          kind="danger"
          disabled={off || !sessions.some((one) => !one.current)}
          onPress={() => void revoke('others')}
          testID="revoke-others"
        />
        <Loaded
          loading={loading}
          failed={failed}
          error={t('sessions.loadError')}
          refresh={t('sessions.refresh')}
          onRefresh={() => void refresh()}
        />
        {data && !sessions.length && <Note>{t('sessions.empty')}</Note>}
      </Form>
      {sessions.map((one) => (
        <Form key={one.id}>
          <Heading>
            {[
              t(clients[one.client_type] ?? 'sessions.unknown'),
              one.current && t('sessions.current'),
            ]
              .filter(Boolean)
              .join(' · ')}
          </Heading>
          <Note>
            {[
              one.user_agent,
              ...(
                [
                  ['created', one.created_at],
                  ['lastActive', one.last_active_at],
                  ['expires', one.expires_at],
                ] as const
              ).map(([key, at]) => `${t(`sessions.${key}`)}: ${formatDateTime(at * 1000)}`),
            ]
              .filter(Boolean)
              .join('\n')}
          </Note>
          <Button
            title={t(one.current ? 'sessions.revokeCurrent' : 'sessions.revoke')}
            kind="plain"
            disabled={off}
            onPress={() => void revoke(one)}
            testID={`revoke-${one.id}`}
          />
        </Form>
      ))}
    </>
  );
}
