import { useNavigation } from '@react-navigation/native';
import { useTranslation } from 'react-i18next';
import { listAdminUsers } from '../../../client/src/api/admin';
import { useNowTick } from '../../../client/src/hooks/useNowTick';
import { useAuthStore } from '../../../client/src/stores/authStore';
import type { AdminUserListItem } from '../../../client/src/types';
import {
  formatDateTime,
  formatRelativeTime,
  formatStorage,
} from '../../../client/src/utils/adminFormat';
import { ListState } from '../inbox/ListState';
import { Avatar } from '../ui/Avatar';
import { Heading, Row } from '../ui/controls';
import { Icon } from '../ui/Icon';
import { Page } from '../ui/Screen';
import { useTheme } from '../ui/theme';
import { AdminList } from './AdminList';
import { Facts } from './Facts';
import type { AdminProps } from './sections';
import { useFreshLoad, useOpenAdmin, useWriteTo } from './useAdmin';
import { UserActions } from './UserActions';
import { UserBadges } from './UserBadges';

const STATUS: Record<string, string> = {
  online: 'platformUserStatusOnline',
  idle: 'platformUserStatusIdle',
  dnd: 'platformUserStatusDND',
  offline: 'platformUserStatusOffline',
};
const date = (iso: string) => formatDateTime(iso, { assumeUTC: true });

export function Users({ id }: AdminProps) {
  const { t } = useTranslation('settings');
  const loaded = useFreshLoad(listAdminUsers);
  const { data, loading, failed, reload } = loaded;
  const theme = useTheme();
  const open = useOpenAdmin();
  const error = failed && t('platformUserLoadError');

  if (id) {
    const user = data?.find((one) => one.id === id);
    if (!user) {
      return (
        <ListState
          loading={loading}
          error={error}
          empty={t('phone:admin.gone')}
          onRetry={() => void reload()}
        />
      );
    }
    return <User user={user} onChanged={() => void reload()} />;
  }
  return (
    <AdminList
      rows={data}
      loading={loading}
      error={error}
      empty={t('platformUserNoUsers')}
      noResults={t('platformUserNoResults')}
      onReload={() => void reload()}
      searchHint={t('platformUserSearchPlaceholder')}
      words={(user) => [user.username, user.display_name, user.id]}
      sorts={[
        { key: 'created_at', title: t('platformUserJoined'), of: (user) => user.created_at },
        { key: 'username', title: t('platformUserUsername'), of: (user) => user.username },
        { key: 'display_name', title: t('platformUserDisplayName'), of: (u) => u.display_name },
        { key: 'status', title: t('platformUserStatus'), of: (user) => user.status },
        { key: 'admin', title: t('platformUserAdmin'), of: (user) => user.is_platform_admin },
        {
          key: 'last_activity',
          title: t('platformUserLastActivity'),
          of: (user) => user.last_activity,
        },
        { key: 'messages', title: t('platformUserMessages'), of: (user) => user.message_count },
        { key: 'storage', title: t('platformUserStorage'), of: (user) => user.storage_mb },
        { key: 'self', title: t('platformUserSelfServers'), of: (u) => u.owned_self_servers },
        { key: 'hosted', title: t('platformUserMqviServers'), of: (u) => u.owned_mqvi_servers },
        { key: 'member', title: t('platformUserMemberServers'), of: (u) => u.member_server_count },
        { key: 'bans', title: t('platformUserBans'), of: (user) => user.ban_count },
      ]}
      sortDown
      renderRow={(user) => (
        <Row
          title={user.display_name || user.username}
          detail={[
            `@${user.username}`,
            user.is_platform_admin && t('platformUserAdminYes'),
            user.is_platform_banned && t('platformUserBannedBadge'),
          ]
            .filter(Boolean)
            .join(' · ')}
          start={
            <Avatar name={user.display_name || user.username} url={user.avatar_url} size={36} />
          }
          end={
            user.is_platform_banned ? (
              <Icon name="lock" color={theme.danger} />
            ) : (
              <Icon name="forward" />
            )
          }
          onPress={() => open('platform-users', user.id)}
          testID={`user-${user.id}`}
        />
      )}
    />
  );
}

function User({ user, onChanged }: { user: AdminUserListItem; onChanged: () => void }) {
  const { t } = useTranslation('settings');
  const navigation = useNavigation();
  const now = useNowTick();
  const writeTo = useWriteTo();
  const self = useAuthStore((s) => s.user?.id === user.id);
  const name = user.display_name || user.username;
  return (
    <Page>
      <Row
        title={name}
        detail={`@${user.username}`}
        start={<Avatar name={name} url={user.avatar_url} size={48} />}
      />
      <Facts
        facts={[
          [t('platformUserID'), user.id],
          [t('platformUserStatus'), STATUS[user.status] ? t(STATUS[user.status]!) : user.status],
          [t('platformUserJoined'), date(user.created_at)],
          [
            t('platformUserLastActivity'),
            formatRelativeTime(user.last_activity, now, {
              neverLabel: t('platformUserNever'),
              justNowLabel: t('platformUserJustNow'),
              fallback: date,
            }),
          ],
          [t('platformUserMessages'), user.message_count],
          [t('platformUserStorage'), formatStorage(user.storage_mb)],
          [t('platformUserSelfServers'), user.owned_self_servers],
          [t('platformUserMqviServers'), user.owned_mqvi_servers],
          [t('platformUserMemberServers'), user.member_server_count],
          [t('platformUserBans'), user.ban_count],
        ]}
      />
      {(user.is_platform_admin || user.is_platform_banned) && (
        <Row
          title={[
            user.is_platform_admin && t('platformUserAdminYes'),
            user.is_platform_banned && t('platformUserBannedBadge'),
          ]
            .filter(Boolean)
            .join(' · ')}
          icon="shield"
          danger={user.is_platform_banned}
        />
      )}
      <UserBadges userId={user.id} />
      {!self && (
        <>
          <Heading>{t('phone:admin.actions')}</Heading>
          <Row
            title={t('platformUserSendDM')}
            icon="message"
            onPress={() => void writeTo(user.id, name)}
            testID="user-write"
          />
          <UserActions user={user} onChanged={onChanged} onDeleted={() => navigation.goBack()} />
        </>
      )}
    </Page>
  );
}
