import { useCallback, useEffect, useState } from 'react';
import { Text, View } from 'react-native';
import { useNavigation, useRoute, type RouteProp } from '@react-navigation/native';
import { useTranslation } from 'react-i18next';
import {
  createServerEvent,
  getServerEvent,
  updateServerEvent,
  type ServerEvent,
} from '../../../client/src/api/serverEvents';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { useChannelStore } from '../../../client/src/stores/channelStore';
import { formatDateTime } from '../../../client/src/utils/dateFormat';
import { Permissions } from '../../../client/src/utils/permissions';
import type { Routes } from '../routes';
import { Button, Field } from '../ui/controls';
import { SelectRow } from '../ui/inputs';
import { Page } from '../ui/Screen';
import { space, themed } from '../ui/theme';
import { signs } from './ChannelRow';
import { eventError, isConflict } from './EventsScreen';
import { fromFields, toFields } from './eventTime';
import { Notice, ServerPage, useTitle } from './shared';

export function EventFormScreen() {
  const { t } = useTranslation('servers');
  const { serverId, eventId } = useRoute<RouteProp<Routes, 'EventForm'>>().params;
  useTitle(t(eventId ? 'eventEdit' : 'eventCreate'));
  return (
    <ServerPage serverId={serverId} needs={[Permissions.ManageEvents]}>
      {eventId ? (
        <EditEvent serverId={serverId} eventId={eventId} />
      ) : (
        <EventForm serverId={serverId} />
      )}
    </ServerPage>
  );
}

/** Edits the event as it is now, not as the list last showed it. */
function EditEvent({ serverId, eventId }: { serverId: string; eventId: string }) {
  const { t } = useTranslation('servers');
  const [event, setEvent] = useState<ServerEvent>();
  const [error, setError] = useState<string>();
  const load = useCallback(async () => {
    setError(undefined);
    const res = await getServerEvent(serverId, eventId, {
      expectedUserId: useAuthStore.getState().user?.id,
    });
    if (res.data) setEvent(res.data);
    else setError(t('eventRequestFailed', eventError(res)));
  }, [serverId, eventId, t]);
  useEffect(() => void load(), [load]);
  if (event) return <EventForm serverId={serverId} event={event} />;
  return error ? <Notice text={error} onRetry={load} /> : <Notice busy text={t('eventLoading')} />;
}

function EventForm({ serverId, event }: { serverId: string; event?: ServerEvent }) {
  const styles = useStyles();
  const { t } = useTranslation(['servers', 'phone']);
  const navigation = useNavigation();
  const [name, setName] = useState(event?.name ?? '');
  const [description, setDescription] = useState(event?.description ?? '');
  const [start, setStart] = useState(() => toFields(event?.starts_at));
  const [end, setEnd] = useState(() => toFields(event?.ends_at));
  const [channelId, setChannelId] = useState(event?.channel_id ?? '');
  const [version, setVersion] = useState(event?.version ?? 0);
  const [conflict, setConflict] = useState(false);
  const [theirs, setTheirs] = useState<ServerEvent>();
  const [error, setError] = useState<string>();
  const [tried, setTried] = useState(false);
  const [busy, setBusy] = useState(false);
  const groups = useChannelStore((s) => s.categories);
  const channels = groups.flatMap((group) => group.channels).filter((c) => c.type !== 'thread');
  const context = { expectedUserId: useAuthStore((s) => s.user?.id) };

  const starts = fromFields(start.date, start.time);
  const hasEnd = !!(end.date.trim() || end.time.trim());
  const ends = hasEnd ? fromFields(end.date, end.time) : null;
  const wrong = t('phone:servers.noSuchTime');
  const startError = tried && !starts ? wrong : null;
  const early = !!starts && !!ends && ends <= starts;
  const endError =
    tried && hasEnd && !ends ? wrong : tried && early ? t('phone:servers.endsBeforeStart') : null;

  const save = async () => {
    setTried(true);
    if (!name.trim() || !starts || (hasEnd && !ends) || early) return;
    setBusy(true);
    setError(undefined);
    // The server replaces the whole event: what is left out is cleared.
    const body = {
      name: name.trim(),
      description: description.trim(),
      starts_at: starts,
      ends_at: ends,
      channel_id: channelId || null,
    };
    const res = event
      ? await updateServerEvent(serverId, event.id, { ...body, expected_version: version }, context)
      : await createServerEvent(serverId, body, context);
    setBusy(false);
    if (res.success) navigation.goBack();
    else if (event && isConflict(res)) setConflict(true);
    else setError(t('eventRequestFailed', eventError(res)));
  };
  const reload = async () => {
    if (!event) return;
    setBusy(true);
    const res = await getServerEvent(serverId, event.id, context);
    setBusy(false);
    if (res.data) setTheirs(res.data);
    else setError(t('eventRequestFailed', eventError(res)));
  };

  return (
    <Page>
      <View style={styles.form}>
        <Field
          label={t('eventName')}
          value={name}
          onChangeText={setName}
          maxLength={100}
          testID="event-name"
        />
        <Field
          label={t('eventDescription')}
          value={description}
          onChangeText={setDescription}
          maxLength={2000}
          multiline
          testID="event-description"
        />
        <Moment label={t('eventStartsAt')} value={start} onChange={setStart} testID="start" />
        {startError && <Problem text={startError} />}
        <Moment label={t('eventEndsAt')} value={end} onChange={setEnd} testID="end" />
        {endError && <Problem text={endError} />}
      </View>
      <SelectRow
        title={t('eventChannel')}
        value={channelId}
        onChange={setChannelId}
        testID="event-channel"
        choices={[
          { value: '', title: t('eventNoChannel') },
          ...channels.map((c) => ({ value: c.id, title: c.name, icon: signs[c.type] })),
        ]}
      />
      <View style={styles.form}>
        {conflict && <Problem text={t('eventVersionConflict')} />}
        {conflict && !theirs && (
          <Button
            title={t('eventReloadList')}
            kind="plain"
            busy={busy}
            onPress={reload}
            testID="reload-event"
          />
        )}
        {conflict && theirs && (
          <>
            <Text style={styles.theirs}>
              {[
                theirs.name,
                formatDateTime(theirs.starts_at),
                theirs.status === 'cancelled' && t('eventCancelled'),
              ]
                .filter(Boolean)
                .join(' · ')}
            </Text>
            <Button
              title={t('eventUseLatestVersion')}
              kind="plain"
              onPress={() => {
                setVersion(theirs.version);
                setTheirs(undefined);
                setConflict(false);
              }}
              testID="keep-draft"
            />
          </>
        )}
        {error && <Problem text={error} />}
        <Button
          title={t('eventSave')}
          busy={busy}
          disabled={!name.trim() || conflict}
          onPress={save}
          testID="save-event"
        />
      </View>
    </Page>
  );
}

function Problem({ text }: { text: string }) {
  const styles = useStyles();
  return (
    <Text accessibilityRole="alert" style={styles.problem}>
      {text}
    </Text>
  );
}

type Fields = { date: string; time: string };

function Moment({
  label,
  value,
  onChange,
  testID,
}: {
  label: string;
  value: Fields;
  onChange: (value: Fields) => void;
  testID: string;
}) {
  const styles = useStyles();
  const { t } = useTranslation('phone');
  return (
    <View style={styles.moment}>
      <View style={styles.date}>
        <Field
          label={`${label}, ${t('servers.date')}`}
          placeholder={t('servers.dateForm')}
          keyboardType="numbers-and-punctuation"
          value={value.date}
          onChangeText={(date) => onChange({ ...value, date })}
          maxLength={10}
          testID={`${testID}-date`}
        />
      </View>
      <View style={styles.time}>
        <Field
          label={t('servers.time')}
          placeholder={t('servers.timeForm')}
          keyboardType="numbers-and-punctuation"
          value={value.time}
          onChangeText={(time) => onChange({ ...value, time })}
          maxLength={5}
          testID={`${testID}-time`}
        />
      </View>
    </View>
  );
}

const useStyles = themed((theme) => ({
  form: { padding: space[4], gap: space[3] },
  moment: { flexDirection: 'row', gap: space[3], alignItems: 'flex-end' },
  date: { flex: 2 },
  time: { flex: 1 },
  problem: { color: theme.danger },
  theirs: { color: theme.text },
}));
