import { useTranslation } from 'react-i18next';
import { getAccountStatus } from '../../../../client/src/api/accountStatus';
import { formatDateTime } from '../../../../client/src/utils/dateFormat';
import { Button, Heading } from '../../ui/controls';
import { useLoad, useOwner, useTask } from '../hooks';
import { Form, Loaded, Note } from '../parts';

const firstPage = (owner: string, isCurrent: () => boolean) =>
  getAccountStatus(owner, 0, isCurrent);

export function AccountStatus() {
  const { t } = useTranslation('settings');
  const { id, current } = useOwner();
  const { data, setData, loading, failed, refresh } = useLoad(firstPage);
  const [busy, run] = useTask();
  const when = (seconds: number) => formatDateTime(seconds * 1000);

  const more = (offset: number) =>
    run(async () => {
      const result = await getAccountStatus(id, offset, current);
      if (!current()) return;
      if (!result.success || !result.data) return refresh();
      const next = result.data;
      setData((shown) => {
        const all = [...(shown?.restrictions ?? []), ...next.restrictions];
        const byKey = new Map(all.map((one) => [`${one.kind}:${one.server_id}`, one]));
        return { ...next, restrictions: [...byKey.values()] };
      });
    });

  return (
    <>
      <Form>
        <Note>{t('accountStatus.description')}</Note>
        {data && (
          <>
            <Note tone={data.platform_banned ? 'error' : 'good'} testID="platform-state">
              {t(
                data.platform_banned
                  ? 'accountStatus.platformBanned'
                  : 'accountStatus.platformAllowed',
              )}
              {!!data.platform_reason && `\n${data.platform_reason}`}
            </Note>
            <Note>{`${t('accountStatus.checked')}: ${when(data.checked_at)}`}</Note>
          </>
        )}
        <Loaded
          loading={loading}
          failed={failed}
          error={t('accountStatus.loadError')}
          refresh={t('accountStatus.refresh')}
          onRefresh={() => void refresh()}
        />
      </Form>
      {data && <Heading>{t('accountStatus.restrictions')}</Heading>}
      <Form>
        {data && !data.restrictions.length && <Note>{t('accountStatus.none')}</Note>}
        {data?.restrictions.map((one) => (
          <Note key={`${one.kind}:${one.server_id}`} testID={`restriction-${one.server_id}`}>
            {[
              `${one.server_name} · ${t(`accountStatus.${one.kind}`)}`,
              one.reason || t('accountStatus.noReason'),
              `${t('accountStatus.applied')}: ${when(one.created_at)}`,
              `${t('accountStatus.until')}: ${
                one.expires_at ? when(one.expires_at) : t('accountStatus.permanent')
              }`,
            ].join('\n')}
          </Note>
        ))}
        {data?.next_offset != null && (
          <Button
            title={t('accountStatus.more')}
            kind="plain"
            busy={busy}
            onPress={() => void more(data.next_offset!)}
            testID="more"
          />
        )}
      </Form>
    </>
  );
}
