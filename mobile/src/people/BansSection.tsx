import { useCallback, useEffect, useState } from 'react';
import { useTranslation } from 'react-i18next';
import type { Ban } from '../../../client/src/types';
import * as memberApi from '../../../client/src/api/members';
import { useConfirm } from '../../../client/src/hooks/useConfirm';
import { useNowTick } from '../../../client/src/hooks/useNowTick';
import { useToastStore } from '../../../client/src/stores/toastStore';
import { showApiError } from '../../../client/src/utils/apiError';
import { formatDate, formatFullDateTime } from '../../../client/src/utils/dateFormat';
import { Button, Row } from '../ui/controls';
import { Sheet } from '../ui/Sheet';
import { useMembers } from './access';
import { useBusy } from './actions';
import { Some } from './FriendsScreen';
import { memberName } from './names';
import { Note } from './Person';

/** Who may not come back, why and until when. */
export function BansSection({ serverId }: { serverId: string }) {
  const { t, i18n } = useTranslation('settings');
  const confirm = useConfirm();
  const { busy, run } = useBusy();
  const members = useMembers(serverId);
  const now = useNowTick(10_000);
  const [bans, setBans] = useState<Ban[]>();
  const [failed, setFailed] = useState(false);
  const [opened, setOpened] = useState<Ban>();
  const load = useCallback(async () => {
    const answer = await memberApi.getBans(serverId);
    setFailed(!answer.success);
    if (answer.success) setBans(answer.data ?? []);
  }, [serverId]);
  useEffect(() => void load(), [load]);

  const unban = async (ban: Ban) => {
    setOpened(undefined);
    const sure = await confirm({
      message: t('confirmUnban', { name: ban.username }),
      confirmLabel: t('unban'),
    });
    if (!sure) return;
    const answer = await memberApi.unbanMember(serverId, ban.user_id);
    if (!answer.success) return showApiError(answer, { fallbackKey: 'settings:memberUnbanError' });
    useToastStore.getState().addToast('success', t('memberUnbanned'));
    setBans((all) => all?.filter(({ user_id }) => user_id !== ban.user_id));
  };

  if (failed) return <Note text={t('phone:people.bansError')} onRetry={() => void load()} />;
  if (!bans) return <Note text={t('common:loading')} />;
  // The server lets them back by itself; the list follows.
  const current = bans.filter((ban) => !ban.expires_at || Date.parse(ban.expires_at) > now);
  const by = members.find(({ id }) => id === opened?.banned_by);
  const until = (ban: Ban) =>
    ban.expires_at ? formatFullDateTime(ban.expires_at, i18n.language) : t('banPermanentLabel');
  return (
    <>
      {current.length === 0 && <Note text={t('noBannedMembers')} />}
      <Some
        people={current}
        render={(ban) => (
          <Row
            key={ban.user_id}
            title={ban.username}
            detail={[until(ban), ban.reason].filter(Boolean).join(' · ')}
            icon="lock"
            disabled={busy}
            onPress={() => setOpened(ban)}
            testID={`ban-${ban.user_id}`}
          />
        )}
      />
      {opened && (
        <Sheet open onClose={() => setOpened(undefined)} title={opened.username}>
          <Row
            title={t('bannedOn', { date: formatDate(opened.created_at) })}
            detail={`${t('bannedBy')}: ${by ? memberName(by) : opened.banned_by}`}
          />
          <Row title={t('banReason')} detail={opened.reason || t('noReasonProvided')} />
          <Row title={t('banExpiresAt')} detail={until(opened)} />
          <Button title={t('unban')} onPress={() => void run(() => unban(opened))} testID="unban" />
        </Sheet>
      )}
    </>
  );
}
