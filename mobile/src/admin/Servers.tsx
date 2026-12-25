import { useCallback, useState } from 'react';
import { useNavigation } from '@react-navigation/native';
import { useTranslation } from 'react-i18next';
import {
  adminDeleteServer,
  listAdminServers,
  listLiveKitInstances,
  migrateServerInstance,
} from '../../../client/src/api/admin';
import { useNowTick } from '../../../client/src/hooks/useNowTick';
import type { AdminServerListItem } from '../../../client/src/types';
import {
  formatDate,
  formatDateTime,
  formatRelativeTime,
  formatStorage,
} from '../../../client/src/utils/adminFormat';
import { ListState } from '../inbox/ListState';
import { useLoad } from '../inbox/useLoad';
import { Avatar } from '../ui/Avatar';
import { Heading, Row } from '../ui/controls';
import { Icon } from '../ui/Icon';
import { SelectRow } from '../ui/inputs';
import { Page } from '../ui/Screen';
import { AdminList } from './AdminList';
import { Facts } from './Facts';
import { ReasonSheet } from './ReasonSheet';
import type { AdminProps } from './sections';
import { useChange, useFreshLoad, useOpenAdmin, useWriteTo } from './useAdmin';

export function Servers({ id }: AdminProps) {
  const { t } = useTranslation('settings');
  const { data, loading, failed, reload } = useFreshLoad(listAdminServers);
  const open = useOpenAdmin();
  const error = failed && t('platformServerLoadError');

  if (id) {
    const server = data?.find((one) => one.id === id);
    if (!server) {
      return (
        <ListState
          loading={loading}
          error={error}
          empty={t('phone:admin.gone')}
          onRetry={() => void reload()}
        />
      );
    }
    return <ServerDetail server={server} onChanged={() => void reload()} />;
  }
  return (
    <AdminList
      rows={data}
      loading={loading}
      error={error}
      empty={t('platformServerNoServers')}
      noResults={t('platformServerNoResults')}
      onReload={() => void reload()}
      searchHint={t('platformServerSearchPlaceholder')}
      words={(server) => [server.name, server.id, server.owner_username]}
      sorts={[
        { key: 'created_at', title: t('platformServerCreated'), of: (s) => s.created_at },
        { key: 'name', title: t('platformServerName'), of: (s) => s.name },
        { key: 'owner', title: t('platformServerCreator'), of: (s) => s.owner_username },
        { key: 'type', title: t('platformServerType'), of: (s) => s.is_platform_managed },
        { key: 'members', title: t('platformServerMembers'), of: (s) => s.member_count },
        { key: 'channels', title: t('platformServerChannels'), of: (s) => s.channel_count },
        { key: 'messages', title: t('platformServerMessages'), of: (s) => s.message_count },
        { key: 'storage', title: t('platformServerStorage'), of: (s) => s.storage_mb },
        { key: 'active', title: t('platformServerLastActivity'), of: (s) => s.last_activity },
      ]}
      sortDown
      renderRow={(server) => (
        <Row
          title={server.name}
          detail={`${server.owner_username} · ${t('platformServerMembers')}: ${
            server.member_count
          }`}
          start={<Avatar name={server.name} url={server.icon_url} size={36} square />}
          end={<Icon name="forward" />}
          onPress={() => open('platform-servers', server.id)}
          testID={`server-${server.id}`}
        />
      )}
    />
  );
}

type DetailProps = { server: AdminServerListItem; onChanged: () => void };

function ServerDetail({ server, onChanged }: DetailProps) {
  const { t } = useTranslation('settings');
  const navigation = useNavigation();
  const now = useNowTick();
  const writeTo = useWriteTo();
  const instances = useLoad(useCallback(() => listLiveKitInstances(), []));
  const { busy, run } = useChange();
  const [deleting, setDeleting] = useState(false);

  const move = async (instance: string) => {
    if (!instance || instance === server.livekit_instance_id) return;
    const done = await run(() => migrateServerInstance(server.id, instance), {
      done: t('platformServerInstanceUpdated'),
      failed: 'settings:platformServerInstanceUpdateError',
    });
    if (done) onChanged();
  };
  const remove = async (reason: string) => {
    const done = await run(() => adminDeleteServer(server.id, reason ? { reason } : undefined), {
      done: t('platformServerDeleteSuccess', { serverName: server.name }),
      failed: 'settings:platformServerDeleteError',
    });
    if (done) navigation.goBack();
  };

  return (
    <Page>
      <Row
        title={server.name}
        detail={server.owner_username}
        start={<Avatar name={server.name} url={server.icon_url} size={48} square />}
      />
      <Facts
        facts={[
          [t('platformServerID'), server.id],
          [t('platformServerCreated'), formatDate(server.created_at)],
          [
            t('platformServerType'),
            t(server.is_platform_managed ? 'platformServerTypeManaged' : 'platformServerTypeSelf'),
          ],
          [t('platformServerMembers'), server.member_count],
          [t('platformServerChannels'), server.channel_count],
          [t('platformServerMessages'), server.message_count],
          [t('platformServerStorage'), formatStorage(server.storage_mb)],
          [
            t('platformServerLastActivity'),
            formatRelativeTime(server.last_activity, now, {
              neverLabel: t('platformServerNever'),
              justNowLabel: t('platformServerJustNow'),
              fallback: (iso) => formatDateTime(iso, { assumeUTC: true }),
            }),
          ],
        ]}
      />
      <Heading>{t('phone:admin.actions')}</Heading>
      <SelectRow
        title={t('platformServerLiveKitInstance')}
        value={server.livekit_instance_id ?? ''}
        choices={(instances.data ?? []).map((instance) => ({
          value: instance.id,
          title: instance.url,
          detail: instance.is_platform_managed ? undefined : t('platformServerTypeSelf'),
        }))}
        disabled={busy || !instances.data}
        onChange={(instance) => void move(instance)}
        testID="server-instance"
      />
      <Row
        title={t('platformServerSendDMOwner')}
        icon="message"
        onPress={() => void writeTo(server.owner_id, server.owner_username)}
        testID="server-write"
      />
      <Row
        title={t('platformServerDelete')}
        icon="trash"
        danger
        disabled={busy}
        onPress={() => setDeleting(true)}
        testID="server-delete"
      />
      {deleting && (
        <ReasonSheet
          title={t('platformServerDeleteTitle')}
          message={t('platformServerDeleteDescription', { serverName: server.name })}
          label={t('platformServerDeleteReasonLabel')}
          hint={t('platformServerDeleteReasonPlaceholder')}
          confirm={t('platformServerDeleteConfirm')}
          onClose={() => setDeleting(false)}
          onConfirm={(reason) => void remove(reason)}
        />
      )}
    </Page>
  );
}
