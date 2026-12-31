import { useEffect, useState } from 'react';
import { FlatList, Text, View } from 'react-native';
import { useRoute, type RouteProp } from '@react-navigation/native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { useTranslation } from 'react-i18next';
import { useAuditStore } from '../../../client/src/stores/auditStore';
import { useServerStore } from '../../../client/src/stores/serverStore';
import type { AuditLog } from '../../../client/src/types';
import { formatFullDateTime, formatMessageTime } from '../../../client/src/utils/dateFormat';
import { Permissions } from '../../../client/src/utils/permissions';
import type { Routes } from '../routes';
import { Avatar } from '../ui/Avatar';
import { space, themed } from '../ui/theme';
import { Notice, ServerPage } from './shared';

/** The same people the server lets read it. */
const readers = [
  Permissions.Admin,
  Permissions.KickMembers,
  Permissions.BanMembers,
  Permissions.MuteMembers,
  Permissions.DeafenMembers,
];

export function AuditScreen() {
  const { params } = useRoute<RouteProp<Routes, 'AuditLog'>>();
  const active = useServerStore((s) => s.activeServerId);
  const serverId = params.serverId ?? active ?? '';
  return (
    <ServerPage serverId={serverId} needs={readers}>
      <Audit serverId={serverId} />
    </ServerPage>
  );
}

function Audit({ serverId }: { serverId: string }) {
  const { t } = useTranslation('audit');
  const insets = useSafeAreaInsets();
  const events = useAuditStore((s) => s.eventsByServer[serverId]);
  const loading = useAuditStore((s) => !!s.isLoadingByServer[serverId]);
  const fetched = useAuditStore((s) => !!s.initialFetchedByServer[serverId]);
  const more = useAuditStore((s) => !!s.hasMoreByServer[serverId]);
  const store = useAuditStore.getState();
  const [asked, setAsked] = useState(false);
  useEffect(() => {
    void useAuditStore
      .getState()
      .fetchInitial(serverId)
      .finally(() => setAsked(true));
  }, [serverId]);

  if (!fetched)
    return loading || !asked ? (
      <Notice busy text={t('loading')} />
    ) : (
      <Notice
        text={t('common:somethingWentWrong')}
        onRetry={() => void store.fetchInitial(serverId)}
      />
    );
  if (!events?.length) return <Notice text={t('empty')} />;
  // Upside down, the newest at the bottom as in a conversation.
  return (
    <FlatList
      inverted
      data={[...events].reverse()}
      keyExtractor={(entry) => entry.id}
      contentContainerStyle={{ paddingTop: insets.bottom + space[4] }}
      onEndReached={() => {
        if (more && !loading) void store.fetchOlder(serverId);
      }}
      ListFooterComponent={more ? <Notice busy={loading} /> : null}
      renderItem={({ item }) => <Entry entry={item} />}
      testID="audit"
    />
  );
}

/** What the texts name in camel case comes from the server as `role_name`. */
function details(raw: string): Record<string, string> {
  try {
    return Object.fromEntries(
      Object.entries(JSON.parse(raw) as object).map(([key, value]) => [
        key.replace(/_([a-z])/g, (_, letter: string) => letter.toUpperCase()),
        String(value ?? ''),
      ]),
    );
  } catch {
    return {};
  }
}

function Entry({ entry }: { entry: AuditLog }) {
  const styles = useStyles();
  const { t, i18n } = useTranslation('audit');
  const actor = entry.actor?.display_name || entry.actor?.username || t('unknownActor');
  const target = entry.target?.display_name || entry.target?.username || t('unknownTarget');
  const text = t(`events.${entry.event_type}`, {
    actor,
    target,
    ...details(entry.metadata),
    defaultValue: entry.event_type,
  });
  return (
    <View
      accessible
      accessibilityLabel={`${text}, ${formatFullDateTime(entry.created_at, i18n.language)}`}
      style={styles.entry}
    >
      <Avatar name={actor} url={entry.actor?.avatar_url} size={32} />
      <View style={styles.grow}>
        <Text style={styles.text}>{text}</Text>
        <Text style={styles.time}>
          {formatMessageTime(entry.created_at, i18n.language, { yesterday: t('chat:yesterday') })}
        </Text>
      </View>
    </View>
  );
}

const useStyles = themed((theme) => ({
  entry: {
    flexDirection: 'row',
    gap: space[3],
    paddingHorizontal: space[4],
    paddingVertical: space[2],
  },
  grow: { flex: 1 },
  text: { color: theme.text, fontSize: 15 },
  time: { color: theme.muted, fontSize: 12 },
}));
