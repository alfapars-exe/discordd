import { useCallback, useEffect, useState } from 'react';
import { View } from 'react-native';
import { useTranslation } from 'react-i18next';
import { useConfirm } from '../../../client/src/hooks/useConfirm';
import { useInviteStore } from '../../../client/src/stores/inviteStore';
import type { Invite } from '../../../client/src/types';
import { getInviteUrl } from '../../../client/src/utils/constants';
import { Permissions } from '../../../client/src/utils/permissions';
import { Button, IconButton, Row } from '../ui/controls';
import { SelectRow } from '../ui/inputs';
import { space, themed } from '../ui/theme';
import { copy, Notice, tell, usePermission } from './shared';

/** Seven days, in minutes. */
export const defaultExpiry = 10080;
const expiries = [
  [30, 'expiry30min'],
  [60, 'expiry1h'],
  [360, 'expiry6h'],
  [720, 'expiry12h'],
  [1440, 'expiry1d'],
  [defaultExpiry, 'expiry7d'],
  [0, 'expiryNever'],
] as const;

export function useInviteLimits() {
  const { t } = useTranslation('settings');
  return {
    expiries: expiries.map(([value, key]) => ({ value: value as number, title: t(key) })),
    uses: [0, 1, 5, 10, 25, 50, 100].map((value) => ({
      value,
      title: t(value ? `uses${value}` : 'usesNoLimit'),
    })),
  };
}

export function InvitesSection({ serverId }: { serverId: string }) {
  const styles = useStyles();
  const { t } = useTranslation('settings');
  const confirm = useConfirm();
  const limits = useInviteLimits();
  const allowed = usePermission(serverId, Permissions.ManageInvites);
  const [expiry, setExpiry] = useState(defaultExpiry);
  const [uses, setUses] = useState(0);
  const [busy, setBusy] = useState(false);
  const [now] = useState(Date.now);
  const [failed, setFailed] = useState(false);
  const invites = useInviteStore((s) => s.invites);
  const loading = useInviteStore((s) => s.isLoading);
  const store = useInviteStore.getState();

  const load = useCallback(async () => {
    setFailed(!(await useInviteStore.getState().fetchInvites(serverId)));
  }, [serverId]);
  useEffect(() => {
    if (allowed) void load();
  }, [allowed, load]);
  if (!allowed) return <Notice text={t('noPermission')} />;

  const copyLink = (code: string) =>
    copy(getInviteUrl(code), t('inviteLinkCopied'), t('inviteCopyError'));
  const create = async () => {
    setBusy(true);
    const invite = await store.createInvite(serverId, uses, expiry);
    setBusy(false);
    tell(!!invite, t('inviteCreated'), t('inviteCreateError'));
    if (invite) await copyLink(invite.code);
  };
  const remove = async ({ code }: Invite) => {
    const title = t('inviteDelete');
    if (!(await confirm({ title, message: code, confirmLabel: title, danger: true }))) return;
    tell(await store.deleteInvite(serverId, code), t('inviteDeleted'), t('inviteDeleteError'));
  };
  const ends = ({ expires_at }: Invite) => {
    if (!expires_at) return t('expiryNever');
    const minutes = Math.floor((Date.parse(expires_at) - now) / 60000);
    if (minutes <= 0) return t('inviteExpired');
    if (minutes >= 1440) return t('inviteExpiresInDays', { count: Math.floor(minutes / 1440) });
    if (minutes >= 60) return t('inviteExpiresInHours', { count: Math.floor(minutes / 60) });
    return t('inviteExpiresInMinutes', { count: minutes });
  };

  return (
    <>
      <SelectRow
        title={t('inviteExpiry')}
        value={expiry}
        choices={limits.expiries}
        onChange={setExpiry}
        testID="invite-expiry"
      />
      <SelectRow
        title={t('inviteMaxUses')}
        value={uses}
        choices={limits.uses}
        onChange={setUses}
        testID="invite-uses"
      />
      <View style={styles.form}>
        <Button title={t('inviteCreate')} busy={busy} onPress={create} testID="create-invite" />
      </View>
      {invites.map((invite) => (
        <View key={invite.code} style={styles.line}>
          <View style={styles.grow}>
            <Row
              title={invite.code}
              detail={[
                `${invite.uses}/${invite.max_uses || '∞'} ${t('inviteUsesLabel')}`,
                ends(invite),
                invite.creator_display_name || invite.creator_username,
              ]
                .filter(Boolean)
                .join(' · ')}
              onPress={() => void copyLink(invite.code)}
              testID={`invite-${invite.code}`}
            />
          </View>
          <IconButton
            icon="trash"
            label={`${t('inviteDelete')}, ${invite.code}`}
            onPress={() => void remove(invite)}
            testID={`delete-invite-${invite.code}`}
          />
        </View>
      ))}
      {!invites.length &&
        (loading ? (
          <Notice busy />
        ) : failed ? (
          <Notice text={t('common:somethingWentWrong')} onRetry={load} />
        ) : (
          <Notice text={t('noInvites')} />
        ))}
    </>
  );
}

const useStyles = themed(() => ({
  form: { padding: space[4] },
  line: { flexDirection: 'row', alignItems: 'center' },
  grow: { flex: 1 },
}));
