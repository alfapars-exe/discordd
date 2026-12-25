import { useCallback } from 'react';
import { FlatList, Pressable, Text, View } from 'react-native';
import { useFocusEffect } from '@react-navigation/native';
import { useTranslation } from 'react-i18next';
import {
  notificationActorName,
  useNotificationNavigation,
} from '../../../client/src/hooks/useNotificationNavigation';
import { useNotificationStore } from '../../../client/src/stores/notificationStore';
import type { AppNotification } from '../../../client/src/types';
import { anniversaryYears } from '../../../client/src/utils/anniversaryNotifications';
import { formatRelativePast } from '../../../client/src/utils/dateFormat';
import {
  isChannelMessageNotification,
  isGroupMessageNotification,
  isPrivateMessageNotification,
} from '../../../client/src/utils/dmMessageNotification';
import { Avatar } from '../ui/Avatar';
import { Button, SwitchRow } from '../ui/controls';
import { space, themed } from '../ui/theme';
import { ListState } from '../ui/ListState';

const KINDS = {
  mention: 'kind.mention',
  reply: 'kind.reply',
  friend_request: 'kind.friendRequest',
  dm_request: 'kind.dmRequest',
  system: 'kind.system',
} as const;

const words = (value: unknown) => (typeof value === 'string' ? value : '');

/** What a notification says, as on the web. */
function useWords(n: AppNotification) {
  const { t } = useTranslation('inbox');
  const { action, subtype, title, body, preview, emoji, channel_name } = n.payload;
  const name = notificationActorName(n, t('common:directMessages'));
  const years = anniversaryYears(n);
  const system = n.kind === 'system';
  const say = (headline: string, more = '') => ({ name, headline, preview: more });

  if (isChannelMessageNotification(n)) return say(t('kind.channelMessage', { name }));
  if (isGroupMessageNotification(n)) return say(t('kind.groupMessage', { name }));
  if (isPrivateMessageNotification(n)) return say(t('kind.directMessage', { name }));
  if (system && action === 'incoming_message') return say(t('kind.system'));
  if (system && subtype === 'reaction') {
    return say(t('kind.reaction', { name, emoji: words(emoji) }));
  }
  if (!system) {
    const channel = words(channel_name);
    return say(t(KINDS[n.kind], { name, channel }), words(preview));
  }
  if (action === 'stream_start') return say(t('kind.streamStart', { name }), words(body));
  if (years !== null) return say(t('kind.friendAnniversary', { name, count: years }), words(body));
  if (action === 'profile_update') return say(t('kind.profileUpdate', { name }), words(body));
  return say(words(title) || t('kind.system'), words(body));
}

export function Notifications() {
  const styles = useStyles();
  const { t } = useTranslation('inbox');
  const items = useNotificationStore((s) => s.items);
  const unread = useNotificationStore((s) => s.unreadCount);
  const unreadOnly = useNotificationStore((s) => s.unreadOnly);
  const setUnreadOnly = useNotificationStore((s) => s.setUnreadOnly);
  const markAllRead = useNotificationStore((s) => s.markAllRead);
  const hasMore = useNotificationStore((s) => s.hasMore);
  const loading = useNotificationStore((s) => s.isLoading);
  const failed = useNotificationStore((s) => s.fetchError);
  const fetchInitial = useNotificationStore((s) => s.fetchInitial);
  const fetchMore = useNotificationStore((s) => s.fetchMore);
  const open = useNotificationNavigation();

  useFocusEffect(useCallback(() => void fetchInitial(), [fetchInitial]));

  return (
    <FlatList
      data={items}
      keyExtractor={(n) => n.id}
      ListHeaderComponent={
        <View>
          <SwitchRow
            title={t('unreadOnly')}
            value={unreadOnly}
            onChange={setUnreadOnly}
            testID="unread-only"
          />
          <View style={styles.button}>
            <Button
              title={t('markAllRead')}
              kind="plain"
              disabled={unread === 0}
              onPress={() => void markAllRead()}
              testID="mark-all-read"
            />
          </View>
        </View>
      }
      ListEmptyComponent={
        <ListState
          loading={loading}
          error={failed && t('phone:inbox.loadFailed')}
          empty={t('noNotifications')}
          onRetry={() => void fetchInitial()}
        />
      }
      ListFooterComponent={
        hasMore && items.length > 0 ? (
          <View style={styles.button}>
            <Button
              title={t('loadMore')}
              kind="plain"
              busy={loading}
              onPress={() => void fetchMore()}
              testID="notifications-more"
            />
          </View>
        ) : null
      }
      onRefresh={() => void fetchInitial()}
      refreshing={loading && items.length > 0}
      renderItem={({ item }) => <Notice notice={item} onOpen={open} />}
    />
  );
}

function Notice({
  notice,
  onOpen,
}: {
  notice: AppNotification;
  onOpen: (n: AppNotification) => void;
}) {
  const styles = useStyles();
  const { i18n } = useTranslation();
  const { name, headline, preview } = useWords(notice);
  const unread = notice.read_at === null;
  return (
    <Pressable
      accessibilityRole="button"
      accessibilityState={{ selected: unread }}
      onPress={() => onOpen(notice)}
      style={({ pressed }) => [styles.notice, pressed && styles.pressed]}
      testID={`notification-${notice.id}`}
    >
      <Avatar name={name} url={notice.actor?.avatar_url} size={40} />
      <View style={styles.grow}>
        <Text style={[styles.headline, unread && styles.unread]}>{headline}</Text>
        {!!preview && (
          <Text numberOfLines={2} style={styles.muted}>
            {preview}
          </Text>
        )}
        <Text style={styles.muted}>{formatRelativePast(notice.created_at, i18n.language)}</Text>
      </View>
      {unread && <View style={styles.dot} testID={`unread-${notice.id}`} />}
    </Pressable>
  );
}

const useStyles = themed((theme) => ({
  button: { paddingHorizontal: space[4], paddingVertical: space[2] },
  notice: {
    minHeight: theme.row(64),
    flexDirection: 'row',
    alignItems: 'center',
    gap: space[3],
    paddingHorizontal: space[4],
    paddingVertical: space[2],
  },
  pressed: { backgroundColor: theme.field },
  grow: { flex: 1 },
  headline: { color: theme.text, fontSize: 16 },
  unread: { color: theme.title, fontWeight: '700' },
  muted: { color: theme.muted, fontSize: 13 },
  dot: { width: 10, height: 10, borderRadius: 5, backgroundColor: theme.primary },
}));
