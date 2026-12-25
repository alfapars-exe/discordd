import { useEffect, useMemo, useState } from 'react';
import { FlatList, Pressable, RefreshControl, SectionList, Text, View } from 'react-native';
import { useNavigation } from '@react-navigation/native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { useTranslation } from 'react-i18next';
import { getAuthGeneration } from '../../../client/src/api/client';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { useChannelStore } from '../../../client/src/stores/channelStore';
import { useReadStateStore } from '../../../client/src/stores/readStateStore';
import { useServerStore } from '../../../client/src/stores/serverStore';
import { useSidebarStore } from '../../../client/src/stores/sidebarStore';
import { useUIStore } from '../../../client/src/stores/uiStore';
import type { Category, Channel, ServerListItem } from '../../../client/src/types';
import { Permissions } from '../../../client/src/utils/permissions';
import { ConnectionBanner } from '../ui/ConnectionBanner';
import { Avatar } from '../ui/Avatar';
import { Badge, Button, IconButton } from '../ui/controls';
import { Icon } from '../ui/Icon';
import { radius, space, target, type, themed } from '../ui/theme';
import { CategoryMenu, ChannelMenu } from './ChannelMenu';
import { ChannelRow, useVoicePeople } from './ChannelRow';
import { QuickSwitcher } from './QuickSwitcher';
import { ServerMenu } from './ServerMenu';
import { usePermission } from './shared';

/** Servers on the left, the chosen server's channels beside them. */
export function ChannelsScreen() {
  const styles = useStyles();
  const { t } = useTranslation(['channels', 'servers']);
  const navigation = useNavigation();
  const insets = useSafeAreaInsets();
  const servers = useServerStore((s) => s.servers);
  const serverId = useServerStore((s) => s.activeServerId) ?? '';
  const server = servers.find((s) => s.id === serverId);
  const [menu, setMenu] = useState(false);
  const [finding, setFinding] = useState(false);
  useAskedEvents();

  const choose = (id: string) => useServerStore.getState().setActiveServer(id);
  return (
    <View style={[styles.screen, { paddingTop: insets.top }]}>
      <ConnectionBanner />
      <View style={styles.columns}>
        <View style={styles.rail}>
          <FlatList
            data={servers}
            keyExtractor={(s) => s.id}
            contentContainerStyle={styles.railList}
            ListHeaderComponent={
              <IconButton
                icon="search"
                label={t('common:quickSwitcher')}
                onPress={() => setFinding(true)}
                testID="quick-switcher"
              />
            }
            renderItem={({ item }) => (
              <RailServer
                server={item}
                selected={item.id === serverId}
                onPress={() => choose(item.id)}
                onLongPress={() => {
                  choose(item.id);
                  setMenu(true);
                }}
              />
            )}
            ListFooterComponent={
              <IconButton
                icon="plus"
                label={t('servers:addServer')}
                onPress={() => navigation.navigate('AddServer')}
                testID="add-server"
              />
            }
          />
          <QuickSwitcher open={finding} onClose={() => setFinding(false)} />
        </View>
        <View style={styles.list}>
          {server ? (
            <>
              <Pressable
                accessibilityRole="button"
                accessibilityLabel={`${server.name}, ${t('common:menu')}`}
                onPress={() => setMenu(true)}
                style={styles.header}
                testID="server-menu"
              >
                <Text accessibilityRole="header" numberOfLines={1} style={styles.title}>
                  {server.name}
                </Text>
                <Icon name="more" />
              </Pressable>
              <ChannelList key={server.id} server={server} />
              <ServerMenu serverId={server.id} open={menu} onClose={() => setMenu(false)} />
            </>
          ) : (
            <View style={styles.none}>
              <Text accessibilityRole="header" style={styles.title}>
                HiChat!
              </Text>
              <Text style={styles.empty}>{t('servers:noServers')}</Text>
              <Button
                title={t('servers:joinServer')}
                onPress={() => navigation.navigate('AddServer')}
                testID="join-first-server"
              />
            </View>
          )}
        </View>
      </View>
    </View>
  );
}

function RailServer({
  server,
  selected,
  onPress,
  onLongPress,
}: {
  server: ServerListItem;
  selected: boolean;
  onPress: () => void;
  onLongPress: () => void;
}) {
  const styles = useStyles();
  const { t } = useTranslation('common');
  const muted = useServerStore((s) => s.mutedServerIds.has(server.id));
  const count = useReadStateStore((s) => (muted ? 0 : s.getServerUnreadTotal(server.id)));
  return (
    <Pressable
      accessibilityRole="button"
      accessibilityLabel={count > 0 ? `${server.name} · ${count} ${t('shellUnread')}` : server.name}
      accessibilityState={{ selected }}
      onPress={onPress}
      onLongPress={onLongPress}
      style={[styles.server, selected && styles.serverSelected, muted && styles.muted]}
      testID={`server-${server.id}`}
    >
      <Avatar name={server.name} url={server.icon_url} size={44} square />
      <View style={styles.badge}>
        <Badge count={count} />
      </View>
    </Pressable>
  );
}

type Group = Category & { data: Channel[]; count: number; open: boolean };

function ChannelList({ server }: { server: ServerListItem }) {
  const styles = useStyles();
  const { t } = useTranslation(['channels', 'common']);
  const categories = useChannelStore((s) => s.categories);
  const loading = useChannelStore((s) => s.isLoading);
  const expanded = useSidebarStore((s) => s.expandedSections);
  const unread = useReadStateStore((s) => s.unreadCounts);
  const mutedChannels = useChannelStore((s) => s.mutedChannelIds);
  const serverMuted = useServerStore((s) => s.mutedServerIds.has(server.id));
  const canManage = usePermission(server.id, Permissions.ManageChannels);
  const people = useVoicePeople(server.id);
  const [refreshing, setRefreshing] = useState(false);
  const [channel, setChannel] = useState<Channel | null>(null);
  const [category, setCategory] = useState<Category | null>(null);

  const countOf = (id: string) => (serverMuted || mutedChannels.has(id) ? 0 : unread[id] ?? 0);

  // Channels without a category come last and cannot be folded, as on the web.
  const groups = useMemo(() => {
    const named = categories.filter((group) => group.category.id);
    return [...named, ...categories.filter((group) => !group.category.id)];
  }, [categories]);
  const sections = groups.map((group): Group => {
    const open = !group.category.id || (expanded[`cat:${group.category.id}`] ?? true);
    return {
      ...group.category,
      open,
      data: open ? group.channels : [],
      count: open ? 0 : group.channels.reduce((sum, one) => sum + countOf(one.id), 0),
    };
  });

  const open = ({ id, name, type: kind }: Channel) => {
    if (kind === 'thread') return;
    useUIStore.getState().openTab(id, kind, name, {
      serverId: server.id,
      serverName: server.name,
      serverIconUrl: server.icon_url,
    });
  };
  const refresh = async () => {
    setRefreshing(true);
    await Promise.all([
      useChannelStore.getState().fetchChannels(server.id),
      useReadStateStore.getState().fetchUnreadCounts(server.id),
    ]);
    setRefreshing(false);
  };

  return (
    <>
      <SectionList<Channel, Group>
        sections={sections}
        keyExtractor={(item) => item.id}
        contentContainerStyle={styles.channels}
        stickySectionHeadersEnabled={false}
        refreshControl={<RefreshControl refreshing={refreshing} onRefresh={refresh} />}
        testID="channels"
        renderSectionHeader={({ section }: { section: Group }) =>
          section.id ? (
            <Pressable
              accessibilityRole="button"
              accessibilityLabel={section.name}
              accessibilityState={{ expanded: section.open }}
              accessibilityActions={canManage ? [{ name: 'menu', label: t('common:menu') }] : []}
              onAccessibilityAction={() => setCategory(section)}
              onPress={() => useSidebarStore.getState().toggleSection(`cat:${section.id}`)}
              onLongPress={canManage ? () => setCategory(section) : undefined}
              style={styles.category}
              testID={`category-${section.name}`}
            >
              <View style={section.open && styles.down}>
                <Icon name="forward" size={14} />
              </View>
              <Text numberOfLines={1} style={styles.categoryName}>
                {section.name}
              </Text>
              <Badge count={section.count} />
            </Pressable>
          ) : null
        }
        ListEmptyComponent={
          loading ? null : <Text style={styles.empty}>{t('channels:noChannels')}</Text>
        }
        renderItem={({ item }) => (
          <ChannelRow
            channel={item}
            serverId={server.id}
            count={countOf(item.id)}
            muted={mutedChannels.has(item.id)}
            people={people[item.id]}
            onPress={() => open(item)}
            onLongPress={() => setChannel(item)}
          />
        )}
      />
      <ChannelMenu serverId={server.id} channel={channel} onClose={() => setChannel(null)} />
      <CategoryMenu serverId={server.id} category={category} onClose={() => setCategory(null)} />
    </>
  );
}

/** Opens the events that shared code asks for, such as a link to one in a message. */
function useAskedEvents() {
  const navigation = useNavigation();
  const asked = useUIStore((s) => s.serverEventsTarget);
  useEffect(() => {
    if (!asked) return;
    useUIStore.getState().closeServerEvents();
    if (
      asked.expectedUserId === useAuthStore.getState().user?.id &&
      asked.authGeneration === getAuthGeneration()
    )
      navigation.navigate('ServerEvents', { serverId: asked.serverId, eventId: asked.eventId });
  }, [asked, navigation]);
}

const useStyles = themed((theme) => ({
  screen: { flex: 1, backgroundColor: theme.background },
  columns: { flex: 1, flexDirection: 'row' },
  rail: { width: 72 },
  railList: { alignItems: 'center', paddingVertical: space[2], gap: space[2] },
  server: { padding: 2, borderRadius: radius.panel, borderWidth: 2, borderColor: 'transparent' },
  serverSelected: { borderColor: theme.primary },
  muted: { opacity: 0.5 },
  badge: { position: 'absolute', right: -4, bottom: -4 },
  list: { flex: 1, backgroundColor: theme.surface, borderTopLeftRadius: radius.panel },
  header: {
    minHeight: 56,
    flexDirection: 'row',
    alignItems: 'center',
    gap: space[2],
    paddingHorizontal: space[4],
  },
  title: { flex: 1, color: theme.title, fontSize: type.section.size, fontWeight: '800' },
  none: { padding: space[4], gap: space[3] },
  channels: { paddingHorizontal: space[2], paddingBottom: space[4] },
  category: {
    minHeight: target.touch,
    flexDirection: 'row',
    alignItems: 'center',
    gap: space[1],
    paddingHorizontal: space[2],
  },
  down: { transform: [{ rotate: '90deg' }] },
  categoryName: { flex: 1, color: theme.muted, fontSize: 12, fontWeight: '700' },
  empty: { padding: space[4], color: theme.muted, textAlign: 'center' },
}));
