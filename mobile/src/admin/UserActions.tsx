import { useState } from 'react';
import { useTranslation } from 'react-i18next';
import {
  hardDeleteUser,
  platformBanUser,
  platformUnbanUser,
  setUserPlatformAdmin,
} from '../../../client/src/api/admin';
import { useConfirm } from '../../../client/src/hooks/useConfirm';
import type { AdminUserListItem } from '../../../client/src/types';
import { Row } from '../ui/controls';
import { ReasonSheet } from './ReasonSheet';
import { useChange } from './useAdmin';

type Person = { id: string; username: string };

/** Asks for a reason and bans or deletes the account for good. */
export function BanOrDelete({
  person,
  action,
  onClose,
  onDone,
}: {
  person: Person;
  action: 'ban' | 'delete';
  onClose: () => void;
  onDone: () => void;
}) {
  const { t } = useTranslation('settings');
  const { run } = useChange();
  const { id, username } = person;

  const ban = async (reason: string, delete_messages: boolean) => {
    const done = await run(() => platformBanUser(id, { reason, delete_messages }), {
      done: t('platformBanSuccess', { username }),
      failed: 'settings:platformBanError',
    });
    if (done) onDone();
  };
  const remove = async (reason: string) => {
    const done = await run(() => hardDeleteUser(id, reason ? { reason } : undefined), {
      done: t('platformDeleteSuccess', { username }),
      failed: 'settings:platformDeleteError',
    });
    if (done) onDone();
  };

  return action === 'ban' ? (
    <ReasonSheet
      title={t('platformBanTitle')}
      message={t('platformBanDescription', { username })}
      label={t('platformBanReasonLabel')}
      hint={t('platformBanReasonPlaceholder')}
      option={t('platformBanDeleteMessages')}
      confirm={t('platformBanConfirm')}
      onClose={onClose}
      onConfirm={(reason, checked) => void ban(reason, checked)}
    />
  ) : (
    <ReasonSheet
      title={t('platformDeleteTitle')}
      message={t('platformDeleteDescription', { username })}
      label={t('platformDeleteReasonLabel')}
      hint={t('platformDeleteReasonPlaceholder')}
      confirm={t('platformDeleteConfirm')}
      onClose={onClose}
      onConfirm={(reason) => void remove(reason)}
    />
  );
}

/** What can be done to someone else's account. */
export function UserActions({
  user,
  onChanged,
  onDeleted,
}: {
  user: AdminUserListItem;
  onChanged: () => void;
  onDeleted: () => void;
}) {
  const { t } = useTranslation('settings');
  const confirm = useConfirm();
  const { busy, run } = useChange();
  const [asking, setAsking] = useState<'ban' | 'delete'>();
  const { id, username, is_platform_admin: admin, is_platform_banned: banned } = user;

  const setAdmin = async () => {
    const sure = await confirm({
      title: t(admin ? 'platformUserRemoveAdmin' : 'platformUserMakeAdmin'),
      message: t(admin ? 'platformRemoveAdminConfirm' : 'platformMakeAdminConfirm', { username }),
      danger: admin,
    });
    if (!sure) return;
    const done = await run(() => setUserPlatformAdmin(id, { is_admin: !admin }), {
      done: t('platformAdminSuccess'),
      failed: 'settings:platformAdminError',
    });
    if (done) onChanged();
  };
  const unban = async () => {
    const sure = await confirm({
      title: t('platformUserUnban'),
      message: t('platformUnbanConfirm', { username }),
    });
    if (!sure) return;
    const done = await run(() => platformUnbanUser(id), {
      done: t('platformUnbanSuccess', { username }),
      failed: 'settings:platformUnbanError',
    });
    if (done) onChanged();
  };

  return (
    <>
      <Row
        title={t(admin ? 'platformUserRemoveAdmin' : 'platformUserMakeAdmin')}
        icon="shield"
        danger={admin}
        disabled={busy}
        onPress={() => void setAdmin()}
        testID="user-admin"
      />
      {banned ? (
        <Row
          title={t('platformUserUnban')}
          icon="lock"
          disabled={busy}
          onPress={() => void unban()}
          testID="user-unban"
        />
      ) : (
        <Row
          title={t('platformUserBan')}
          icon="lock"
          danger
          disabled={busy}
          onPress={() => setAsking('ban')}
          testID="user-ban"
        />
      )}
      <Row
        title={t('platformUserDelete')}
        icon="trash"
        danger
        disabled={busy}
        onPress={() => setAsking('delete')}
        testID="user-delete"
      />
      {asking && (
        <BanOrDelete
          person={user}
          action={asking}
          onClose={() => setAsking(undefined)}
          onDone={asking === 'ban' ? onChanged : onDeleted}
        />
      )}
    </>
  );
}
