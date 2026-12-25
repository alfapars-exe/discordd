import { useCallback, useState } from 'react';
import { FlatList, Text, View } from 'react-native';
import { useTranslation } from 'react-i18next';
import {
  cancelReminder,
  listReminders,
  updateReminder,
  type MessageReminder,
} from '../../../client/src/api/reminders';
import { useOpenAtMessage } from '../../../client/src/hooks/useOpenAtMessage';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { useToastStore } from '../../../client/src/stores/toastStore';
import { formatFullDateTime } from '../../../client/src/utils/dateFormat';
import { Button } from '../ui/controls';
import { Sheet } from '../ui/Sheet';
import { space, themed } from '../ui/theme';
import { DateField } from '../ui/DateField';
import { ListState } from '../ui/ListState';
import { useLoad } from '../ui/useLoad';

const HOUR = 3_600_000;

/** Reminders that are set; a new one is set at the message itself. */
export function Reminders() {
  const styles = useStyles();
  const { t, i18n } = useTranslation('chat');
  const expectedUserId = useAuthStore((s) => s.user?.id);
  const addToast = useToastStore((s) => s.addToast);
  const { openAtMessage, openAtDMMessage } = useOpenAtMessage();
  const load = useCallback(() => listReminders({ expectedUserId }), [expectedUserId]);
  const { data, loading, failed, reload } = useLoad(load);
  const [editing, setEditing] = useState<MessageReminder>();
  const [busy, setBusy] = useState(false);

  const open = ({ source_kind, server_id, channel_id, message_id }: MessageReminder) => {
    if (source_kind === 'dm') void openAtDMMessage(channel_id, message_id);
    else void openAtMessage(server_id ?? '', channel_id, message_id);
  };
  const cancel = async (id: string) => {
    setBusy(true);
    const answer = await cancelReminder(id, { expectedUserId }).catch(() => undefined);
    setBusy(false);
    if (!answer?.success) return addToast('error', t('reminderCancelFailed'));
    addToast('success', t('reminderCancelled'));
    void reload();
  };

  return (
    <>
      <FlatList
        data={data?.reminders ?? []}
        keyExtractor={(item) => item.id}
        ListEmptyComponent={
          <ListState
            loading={loading}
            error={failed && t('reminderLoadFailed')}
            empty={t('noUpcomingReminders')}
            onRetry={() => void reload()}
          />
        }
        onRefresh={() => void reload()}
        refreshing={loading && !!data?.reminders.length}
        renderItem={({ item }) => (
          <View style={styles.item}>
            <Text style={styles.title}>{formatFullDateTime(item.due_at, i18n.language)}</Text>
            <Text style={styles.muted}>
              {t(item.source_kind === 'dm' ? 'directMessages' : 'channelReminder')}
            </Text>
            <View style={styles.actions}>
              <Button
                title={t('saved:jump')}
                onPress={() => open(item)}
                testID={`reminder-open-${item.id}`}
              />
              <Button
                title={t('reminderEdit')}
                kind="plain"
                disabled={busy}
                onPress={() => setEditing(item)}
                testID={`reminder-edit-${item.id}`}
              />
              <Button
                title={t('reminderCancel')}
                kind="danger"
                disabled={busy}
                onPress={() => void cancel(item.id)}
                testID={`reminder-cancel-${item.id}`}
              />
            </View>
          </View>
        )}
      />
      {editing && (
        <EditSheet
          reminder={editing}
          onClose={() => setEditing(undefined)}
          onSaved={() => {
            setEditing(undefined);
            addToast('success', t('reminderUpdated'));
            void reload();
          }}
        />
      )}
    </>
  );
}

type EditProps = { reminder: MessageReminder; onClose: () => void; onSaved: () => void };

function EditSheet({ reminder, onClose, onSaved }: EditProps) {
  const styles = useStyles();
  const { t } = useTranslation('chat');
  const expectedUserId = useAuthStore((s) => s.user?.id);
  const [due, setDue] = useState<Date | null>(() => new Date(reminder.due_at));
  const [preset, setPreset] = useState(0);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');

  const choose = (hours: number) => {
    setDue(new Date(Date.now() + hours * HOUR));
    setPreset((count) => count + 1);
  };
  const save = async () => {
    if (!due || due.getTime() <= Date.now()) return setError(t('reminderFutureRequired'));
    setBusy(true);
    setError('');
    const answer = await updateReminder(reminder.id, due.toISOString(), { expectedUserId }).catch(
      () => undefined,
    );
    setBusy(false);
    if (answer?.success) onSaved();
    else setError(t('reminderSaveFailed'));
  };

  return (
    <Sheet open onClose={onClose} title={t('reminderEdit')}>
      <View style={styles.form}>
        <View style={styles.actions}>
          <Button title={t('reminderInHour')} kind="plain" onPress={() => choose(1)} />
          <Button
            title={t('reminderTomorrow')}
            kind="plain"
            onPress={() => choose(24)}
            testID="reminder-tomorrow"
          />
          <Button title={t('reminderNextWeek')} kind="plain" onPress={() => choose(168)} />
        </View>
        <DateField
          key={preset}
          label={t('reminderDue')}
          start={due}
          onChange={setDue}
          testID="reminder-due"
        />
        {!!error && (
          <Text accessibilityRole="alert" style={styles.error}>
            {error}
          </Text>
        )}
        <Button
          title={t('reminderUpdate')}
          busy={busy}
          onPress={() => void save()}
          testID="reminder-save"
        />
      </View>
    </Sheet>
  );
}

const useStyles = themed((theme) => ({
  item: {
    padding: space[4],
    gap: space[1],
    borderBottomWidth: 1,
    borderBottomColor: theme.border,
  },
  title: { color: theme.title, fontSize: 16 },
  muted: { color: theme.muted },
  actions: { flexDirection: 'row', flexWrap: 'wrap', gap: space[2], paddingTop: space[1] },
  form: { padding: space[4], gap: space[3] },
  error: { color: theme.danger },
}));
