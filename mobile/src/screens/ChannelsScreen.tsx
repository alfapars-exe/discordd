import { FlatList, Pressable, SectionList, StyleSheet, Text, View } from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import type { NativeStackScreenProps } from '@react-navigation/native-stack';
import { useTranslation } from 'react-i18next';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { useChannelStore } from '../../../client/src/stores/channelStore';
import { useReadStateStore } from '../../../client/src/stores/readStateStore';
import { useServerStore } from '../../../client/src/stores/serverStore';
import type { Channel } from '../../../client/src/types';
import type { Routes } from '../App';
import { ConnectionBanner } from '../ui/ConnectionBanner';
import { Avatar } from '../ui/Avatar';
import { radius, space, target, theme, type } from '../ui/theme';

const signs: Record<Channel['type'], string> = { text: '#', voice: '🔊', audit: '🛡', thread: '↳' };

/** Servers on the left, the chosen server's channels beside them. */
export function ChannelsScreen({ navigation }: NativeStackScreenProps<Routes, 'Channels'>) {
  const { t } = useTranslation(['channels', 'servers', 'auth']);
  const insets = useSafeAreaInsets();
  const servers = useServerStore((s) => s.servers);
  const serverId = useServerStore((s) => s.activeServerId);
  const setActiveServer = useServerStore((s) => s.setActiveServer);
  const categories = useChannelStore((s) => s.categories);
  const loading = useChannelStore((s) => s.isLoading);
  const unread = useReadStateStore((s) => s.unreadCounts);
  const user = useAuthStore((s) => s.user);
  const logout = useAuthStore((s) => s.logout);
  const server = servers.find((s) => s.id === serverId);

  const open = (channel: Channel) => {
    if (!serverId || channel.type !== 'text') return;
    useChannelStore.getState().selectChannel(channel.id);
    navigation.navigate('Chat', { serverId, channelId: channel.id, name: channel.name });
  };

  return (
    <View style={[styles.screen, { paddingTop: insets.top, paddingBottom: insets.bottom }]}>
      <ConnectionBanner />
      <View style={styles.columns}>
        <View style={styles.rail}>
          <FlatList
            data={servers}
            keyExtractor={(s) => s.id}
            contentContainerStyle={styles.railList}
            renderItem={({ item }) => (
              <Pressable
                accessibilityRole="button"
                accessibilityLabel={item.name}
                accessibilityState={{ selected: item.id === serverId }}
                onPress={() => setActiveServer(item.id)}
                style={[styles.server, item.id === serverId && styles.serverSelected]}
              >
                <Avatar name={item.name} url={item.icon_url} size={44} square />
              </Pressable>
            )}
          />
        </View>
        <View style={styles.list}>
          <Text accessibilityRole="header" numberOfLines={1} style={styles.title}>
            {server?.name ?? 'HiChat!'}
          </Text>
          <SectionList<Channel, { name: string }>
            sections={categories.map((group) => ({ ...group.category, data: group.channels }))}
            keyExtractor={(channel) => channel.id}
            contentContainerStyle={styles.channels}
            stickySectionHeadersEnabled={false}
            renderSectionHeader={({ section }: { section: { name: string } }) =>
              section.name ? <Text style={styles.category}>{section.name}</Text> : null
            }
            ListEmptyComponent={
              loading ? null : (
                <Text style={styles.empty}>
                  {servers.length ? t('channels:noChannels') : t('servers:noServers')}
                </Text>
              )
            }
            renderItem={({ item }) => {
              const count = unread[item.id] ?? 0;
              return (
                <Pressable
                  accessibilityRole="button"
                  accessibilityLabel={item.name}
                  accessibilityState={{ disabled: item.type !== 'text' }}
                  disabled={item.type !== 'text'}
                  onPress={() => open(item)}
                  style={({ pressed }) => [styles.channel, pressed && styles.pressed]}
                  testID={`channel-${item.name}`}
                >
                  <Text style={styles.sign}>{signs[item.type]}</Text>
                  <Text
                    numberOfLines={1}
                    style={[
                      styles.name,
                      count > 0 && styles.unread,
                      item.type !== 'text' && styles.closed,
                    ]}
                  >
                    {item.name}
                  </Text>
                  {count > 0 && <Text style={styles.badge}>{count > 99 ? '99+' : count}</Text>}
                </Pressable>
              );
            }}
          />
          <View style={styles.account}>
            <Avatar
              name={user?.display_name || user?.username || ''}
              url={user?.avatar_url}
              size={32}
            />
            <Text numberOfLines={1} style={styles.name}>
              {user?.display_name || user?.username}
            </Text>
            <Pressable
              accessibilityRole="button"
              onPress={() => void logout()}
              style={styles.logout}
            >
              <Text style={styles.logoutText}>{t('auth:logout')}</Text>
            </Pressable>
          </View>
        </View>
      </View>
    </View>
  );
}

const styles = StyleSheet.create({
  screen: { flex: 1, backgroundColor: theme.background },
  columns: { flex: 1, flexDirection: 'row' },
  rail: { width: 72 },
  railList: { alignItems: 'center', paddingVertical: space[2], gap: space[2] },
  server: { padding: 2, borderRadius: radius.panel, borderWidth: 2, borderColor: 'transparent' },
  serverSelected: { borderColor: theme.primary },
  list: { flex: 1, backgroundColor: theme.surface, borderTopLeftRadius: radius.panel },
  title: { padding: space[4], color: theme.title, fontSize: type.section.size, fontWeight: '800' },
  channels: { paddingHorizontal: space[2], paddingBottom: space[4] },
  category: {
    padding: space[2],
    marginTop: space[2],
    color: theme.muted,
    fontSize: 12,
    fontWeight: '700',
  },
  channel: {
    minHeight: target.touch,
    flexDirection: 'row',
    alignItems: 'center',
    gap: space[2],
    paddingHorizontal: space[2],
    borderRadius: radius.control,
  },
  pressed: { backgroundColor: theme.field },
  sign: { width: 22, color: theme.muted, fontSize: 16, textAlign: 'center' },
  name: { flex: 1, color: theme.text, fontSize: 16 },
  unread: { color: theme.title, fontWeight: '700' },
  closed: { color: theme.muted },
  badge: {
    overflow: 'hidden',
    paddingHorizontal: space[2],
    borderRadius: radius.panel,
    backgroundColor: theme.danger,
    color: '#ffffff',
    fontSize: 12,
    fontWeight: '700',
    lineHeight: 20,
  },
  empty: { padding: space[4], color: theme.muted, textAlign: 'center' },
  account: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: space[2],
    padding: space[3],
    borderTopWidth: StyleSheet.hairlineWidth,
    borderTopColor: theme.border,
  },
  logout: { minHeight: target.touch, justifyContent: 'center', paddingHorizontal: space[2] },
  logoutText: { color: theme.muted },
});
