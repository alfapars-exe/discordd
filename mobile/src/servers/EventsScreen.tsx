import { useCallback, useRef, useState } from 'react';
import { FlatList, Text, View } from 'react-native';
import { useFocusEffect, useNavigation, useRoute, type RouteProp } from '@react-navigation/native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { useTranslation } from 'react-i18next';
import {
  cancelServerEvent,
  getServerEvent,
  listServerEvents,
  setServerEventInterested,
  type ServerEvent,
} from '../../../client/src/api/serverEvents';
import { useConfirm } from '../../../client/src/hooks/useConfirm';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { useChannelStore } from '../../../client/src/stores/channelStore';
import type { APIResponse } from '../../../client/src/types';
import { formatDateTime } from '../../../client/src/utils/dateFormat';
import { Permissions } from '../../../client/src/utils/permissions';
import type { Routes } from '../routes';
import { Button } from '../ui/controls';
import { radius, space, themed } from '../ui/theme';
import { Notice, ServerPage, tell, usePermission, useTitle } from './shared';

const pageSize = 50;

export const eventError = (res: APIResponse<unknown>) => ({
  reason: res.code || res.error || `HTTP ${res.status ?? 0}`,
});
export const isConflict = (res: APIResponse<unknown>) =>
  res.status === 409 || !!res.code?.includes('CONFLICT');

export function EventsScreen() {
  const { t } = useTranslation('servers');
  const { serverId, eventId } = useRoute<RouteProp<Routes, 'ServerEvents'>>().params;
  useTitle(t('serverEvents'));
  return (
    <ServerPage serverId={serverId}>
      <Events key={`${serverId} ${eventId}`} serverId={serverId} eventId={eventId} />
    </ServerPage>
  );
}

function Events({ serverId, eventId }: { serverId: string; eventId?: string }) {
  const styles = useStyles();
  const { t } = useTranslation('servers');
  const navigation = useNavigation();
  const insets = useSafeAreaInsets();
  const canManage = usePermission(serverId, Permissions.ManageEvents);
  const [events, setEvents] = useState<ServerEvent[]>();
  // An event that a link leads to may be on a later page of the list.
  const [linked, setLinked] = useState<ServerEvent>();
  const [more, setMore] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string>();
  const latest = useRef(0);
  const expectedUserId = useAuthStore((s) => s.user?.id);

  const load = useCallback(
    async (beforeId?: string) => {
      const request = ++latest.current;
      const current = { expectedUserId, isCurrent: () => request === latest.current };
      setBusy(true);
      setError(undefined);
      const [page, one] = await Promise.all([
        listServerEvents(serverId, { limit: pageSize, beforeId }, current),
        eventId && !beforeId ? getServerEvent(serverId, eventId, current) : undefined,
      ]);
      if (request !== latest.current) return;
      setBusy(false);
      if (one?.data) setLinked(one.data);
      const got = page.data?.events;
      if (!page.success || !got) {
        setError(t('eventRequestFailed', eventError(page)));
        return;
      }
      setMore(got.length === pageSize);
      setEvents((now) => {
        if (!beforeId || !now) return got;
        return [...now, ...got.filter((event) => !now.some((known) => known.id === event.id))];
      });
    },
    [serverId, eventId, expectedUserId, t],
  );
  useFocusEffect(
    useCallback(() => {
      void load();
      return () => void ++latest.current;
    }, [load]),
  );

  const replace = (event: ServerEvent) => {
    setLinked((now) => (now?.id === event.id ? event : now));
    setEvents((now) => now?.map((one) => (one.id === event.id ? event : one)));
  };
  const shown = linked
    ? [linked, ...(events ?? []).filter((event) => event.id !== linked.id)]
    : events ?? [];

  return (
    <FlatList
      data={shown}
      keyExtractor={(event) => event.id}
      contentContainerStyle={[styles.list, { paddingBottom: insets.bottom + space[4] }]}
      refreshing={busy && !!events}
      onRefresh={() => void load()}
      testID="events"
      ListHeaderComponent={
        <>
          {canManage && (
            <Button
              title={t('eventCreate')}
              onPress={() => navigation.navigate('EventForm', { serverId })}
              testID="new-event"
            />
          )}
          {error && <Notice text={error} onRetry={() => void load()} />}
        </>
      }
      ListEmptyComponent={
        error ? null : <Notice busy={!events} text={t(events ? 'eventEmpty' : 'eventLoading')} />
      }
      ListFooterComponent={
        more && events?.length ? (
          <Button
            title={t('eventLoadMore')}
            kind="plain"
            busy={busy}
            onPress={() => void load(events.at(-1)?.id)}
            testID="more-events"
          />
        ) : null
      }
      renderItem={({ item }) => (
        <EventCard event={item} canManage={!!canManage} onChange={replace} onStale={load} />
      )}
    />
  );
}

function EventCard({
  event,
  canManage,
  onChange,
  onStale,
}: {
  event: ServerEvent;
  canManage: boolean;
  onChange: (event: ServerEvent) => void;
  onStale: () => void;
}) {
  const styles = useStyles();
  const { t } = useTranslation('servers');
  const navigation = useNavigation();
  const confirm = useConfirm();
  const [busy, setBusy] = useState(false);
  const [now] = useState(Date.now);
  const expectedUserId = useAuthStore((s) => s.user?.id);
  const channel = useChannelStore((s) =>
    s.categories.flatMap((group) => group.channels).find((one) => one.id === event.channel_id),
  );
  const { server_id, id, name } = event;
  const scheduled = event.status === 'scheduled';
  const asked = scheduled && (event.interested || Date.parse(event.starts_at) > now);
  const when = [event.starts_at, event.ends_at]
    .filter((at): at is string => !!at)
    .map((at) => formatDateTime(at))
    .join(' – ');

  const interest = async () => {
    setBusy(true);
    const res = await setServerEventInterested(server_id, id, !event.interested, {
      expectedUserId,
    });
    setBusy(false);
    if (res.data) onChange({ ...event, interested: res.data.interested });
    else tell(false, '', t('eventRequestFailed', eventError(res)));
  };
  const cancel = async () => {
    const title = t('eventCancel');
    const message = t('eventCancelConfirm', { name });
    if (!(await confirm({ title, message, confirmLabel: title, danger: true }))) return;
    setBusy(true);
    const res = await cancelServerEvent(server_id, id, event.version, { expectedUserId });
    setBusy(false);
    if (!res.success)
      tell(
        false,
        '',
        isConflict(res) ? t('eventVersionConflict') : t('eventRequestFailed', eventError(res)),
      );
    // Shows the cancelled event, or what someone else made of it.
    onStale();
  };
  return (
    <View style={styles.card} testID={`event-${id}`}>
      <Text accessibilityRole="header" style={styles.name}>
        {name}
      </Text>
      <Text style={styles.when}>{when}</Text>
      {channel && <Text style={styles.when}># {channel.name}</Text>}
      <Text style={styles.text}>{event.description || t('eventNoDescription')}</Text>
      <Text style={scheduled ? styles.when : styles.cancelled}>
        {t(scheduled ? 'eventScheduled' : 'eventCancelled')}
      </Text>
      {asked && (
        <Button
          title={t(event.interested ? 'eventInterested' : 'eventInterestedAction')}
          kind={event.interested ? 'primary' : 'plain'}
          busy={busy}
          onPress={interest}
          testID={`interest-${id}`}
        />
      )}
      {canManage && scheduled && (
        <>
          <Button
            title={t('eventEdit')}
            kind="plain"
            onPress={() => navigation.navigate('EventForm', { serverId: server_id, eventId: id })}
            testID={`edit-event-${id}`}
          />
          <Button
            title={t('eventCancel')}
            kind="danger"
            disabled={busy}
            onPress={() => void cancel()}
            testID={`cancel-event-${id}`}
          />
        </>
      )}
    </View>
  );
}

const useStyles = themed((theme) => ({
  list: { padding: space[4], gap: space[3] },
  card: {
    padding: space[4],
    gap: space[2],
    borderRadius: radius.panel,
    backgroundColor: theme.surface,
  },
  name: { color: theme.title, fontSize: 18, fontWeight: '700' },
  when: { color: theme.muted },
  text: { color: theme.text, fontSize: 15 },
  cancelled: { color: theme.danger },
}));
