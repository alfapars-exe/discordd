import { useCallback, useRef, useState } from 'react';
import { StackActions, useFocusEffect, useNavigation } from '@react-navigation/native';
import { useTranslation } from 'react-i18next';
import { deleteAccount, getDeletionStatus } from '../../../../client/src/api/accountDeletion';
import { mfaErrorKey } from '../../../../client/src/components/settings/mfaErrorKey';
import { useConfirm } from '../../../../client/src/hooks/useConfirm';
import { Button, Row, SwitchRow } from '../../ui/controls';
import { leave, useLoad, useOwner, useTask } from '../hooks';
import { ExactField, Form, Loaded, Note, Proof } from '../parts';

const firstPage = (owner: string, isCurrent: () => boolean) =>
  getDeletionStatus(owner, 0, isCurrent);
const changed = /^ACCOUNT_(OWNS_SERVERS|OWNS_APPLICATIONS|IS_PLATFORM_ADMIN)$/;

export function Deletion() {
  const { t } = useTranslation('settings');
  const confirm = useConfirm();
  const navigation = useNavigation();
  const { id, current } = useOwner();
  const { data, setData, loading, failed, refresh } = useLoad(firstPage);
  const [password, setPassword] = useState('');
  const [code, setCode] = useState('');
  const [typed, setTyped] = useState('');
  const [agreed, setAgreed] = useState(false);
  const [error, setError] = useState('');
  const [busy, run] = useTask();

  // Something may have been handed over on the page this one opened.
  const opened = useRef(false);
  useFocusEffect(
    useCallback(() => {
      if (opened.current) void refresh();
      opened.current = true;
    }, [refresh]),
  );

  const status = failed ? undefined : data;
  const free = !!status && !loading && !status.platform_admin && status.owned_count === 0;

  const more = (offset: number) =>
    run(async () => {
      const result = await getDeletionStatus(id, offset, current);
      if (!current()) return;
      const next = result.data;
      if (!result.success || !next || next.owned_count !== status?.owned_count) return refresh();
      const all = [...status.resources, ...next.resources];
      setData({
        ...next,
        resources: [...new Map(all.map((one) => [`${one.kind}:${one.id}`, one])).values()],
      });
    });

  const remove = () =>
    run(async () => {
      const sure = await confirm({
        title: t('deletion.title'),
        message: t('deletion.finalConfirm'),
        confirmLabel: t('deletion.remove'),
        cancelLabel: t('sessions.cancel'),
        danger: true,
      });
      if (!sure || !current()) return;
      setError('');
      const result = await deleteAccount(id, password, code.trim(), typed, current);
      if (!current()) return;
      if (result.success && result.data?.deleted === true) return leave(id);
      setData(undefined);
      setError(
        t(
          changed.test(result.code ?? '')
            ? 'deletion.changed'
            : mfaErrorKey(result.code) ?? 'deletion.error',
        ),
      );
    });

  return (
    <>
      <Form>
        <Note>{t('deletion.description')}</Note>
        <Note>{t('deletion.retention')}</Note>
        {status?.platform_admin && <Note tone="error">{t('deletion.admin')}</Note>}
        {status && (
          <Note tone={status.owned_count ? 'error' : 'plain'} testID="owned">
            {t('deletion.owned', { count: status.owned_count })}
          </Note>
        )}
        {!!status?.owned_count && <Note>{t('deletion.handoff')}</Note>}
      </Form>
      {status?.resources.map((one) => (
        <Row
          key={`${one.kind}:${one.id}`}
          title={one.name}
          detail={t(one.kind === 'server' ? 'ownership.open' : 'applications.title')}
          icon={one.kind === 'server' ? 'servers' : 'settings'}
          onPress={() =>
            one.kind === 'server'
              ? navigation.navigate('TransferServer', { serverId: one.id })
              : navigation.dispatch(StackActions.push('Settings', { section: 'applications' }))
          }
          testID={`owned-${one.id}`}
        />
      ))}
      <Form>
        {status?.next_offset != null && (
          <Button
            title={t('deletion.more')}
            kind="plain"
            busy={busy}
            onPress={() => void more(status.next_offset!)}
            testID="more"
          />
        )}
        <Loaded
          loading={loading}
          failed={failed}
          error={t('deletion.loadError')}
          refresh={t('deletion.refresh')}
          onRefresh={() => void refresh()}
        />
      </Form>
      {free && (
        <>
          <Form>
            <Proof password={password} code={code} onPassword={setPassword} onCode={setCode} />
            <ExactField
              label={t('deletion.type')}
              value={typed}
              onChangeText={setTyped}
              testID="type-delete"
            />
          </Form>
          <SwitchRow
            title={t('deletion.consent')}
            value={agreed}
            onChange={setAgreed}
            testID="agree-delete"
          />
        </>
      )}
      <Form>
        <Note tone="error" testID="error">
          {error}
        </Note>
        <Button
          title={t('deletion.remove')}
          kind="danger"
          busy={busy}
          disabled={!free || !password || typed !== 'DELETE' || !agreed}
          onPress={() => void remove()}
          testID="delete-account"
        />
      </Form>
    </>
  );
}
