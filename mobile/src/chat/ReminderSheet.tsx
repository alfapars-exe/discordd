import { useEffect, useRef, useState } from 'react';
import { View } from 'react-native';
import { useTranslation } from 'react-i18next';
import { createReminder, type ReminderSource } from '../../../client/src/api/reminders';
import { getAuthGeneration } from '../../../client/src/api/client';
import { useChatContext, type ChatMessage } from '../../../client/src/hooks/useChatContext';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { useToastStore } from '../../../client/src/stores/toastStore';
import { SERVER_URL } from '../../../client/src/utils/constants';
import {
  findReminderAttempt,
  forgetReminderAttempt,
  reminderAttempt,
} from '../../../client/src/utils/reminderAttempts';
import { Button } from '../ui/controls';
import { DateField } from '../ui/DateField';
import { Sheet } from '../ui/Sheet';
import { space, themed } from '../ui/theme';

const HOUR = 3_600_000;

/** Sets a reminder for a message. The list of all of them is in the inbox. */
export function ReminderSheet({ message, onClose }: { message: ChatMessage; onClose: () => void }) {
  const styles = useStyles();
  const { t } = useTranslation('chat');
  const { mode, serverId, channelId } = useChatContext();
  const owner = useAuthStore((s) => s.user?.id);
  const [generation] = useState(getAuthGeneration);
  const [due, setDue] = useState<Date | null>(() => new Date(Date.now() + HOUR));
  const [preset, setPreset] = useState(0);
  const [busy, setBusy] = useState(false);
  const live = useRef(true);
  useEffect(() => {
    live.current = true;
    return () => {
      live.current = false;
    };
  }, []);

  const choose = (hours: number) => {
    setDue(new Date(Date.now() + hours * HOUR));
    setPreset((count) => count + 1);
  };
  const save = async () => {
    const { addToast } = useToastStore.getState();
    if (!due) return addToast('warning', t('reminderFutureRequired'));
    const isCurrent = () => live.current && generation === getAuthGeneration();
    const source: ReminderSource = {
      source_kind: mode,
      server_id: serverId,
      channel_id: channelId,
      message_id: message.id,
    };
    const dueAt = due.toISOString();
    // The same request keeps its number until it is answered, so a retry cannot set it twice.
    const scope = JSON.stringify([SERVER_URL, owner]);
    const payload = JSON.stringify([mode, serverId ?? null, channelId, message.id, dueAt]);
    setBusy(true);
    try {
      const known = await findReminderAttempt(scope, payload);
      if (due.getTime() <= Date.now() && !known) {
        addToast('warning', t('reminderFutureRequired'));
        return;
      }
      const request_id = known ?? (await reminderAttempt(scope, payload));
      if (!isCurrent()) return;
      const answer = await createReminder(
        { ...source, due_at: dueAt, request_id },
        { expectedUserId: owner, isCurrent },
      );
      if (!isCurrent()) return;
      if (!answer.success) return addToast('error', t('reminderSaveFailed'));
      const processed = !!answer.data && answer.data.status !== 'scheduled';
      addToast('success', t(processed ? 'reminderAlreadyProcessed' : 'reminderCreated'));
      // It is saved; a leftover number does no harm.
      await forgetReminderAttempt(scope, payload, request_id).catch(() => {});
      onClose();
    } catch {
      if (isCurrent()) addToast('error', t('reminderSaveFailed'));
    } finally {
      if (live.current) setBusy(false);
    }
  };

  return (
    <Sheet open onClose={onClose} title={t('reminderTitle')}>
      <View style={styles.form}>
        <View style={styles.presets}>
          <Button title={t('reminderInHour')} kind="plain" onPress={() => choose(1)} />
          <Button
            title={t('reminderTomorrow')}
            kind="plain"
            onPress={() => choose(24)}
            testID="remind-tomorrow"
          />
          <Button title={t('reminderNextWeek')} kind="plain" onPress={() => choose(168)} />
        </View>
        <DateField
          key={preset}
          label={t('reminderDue')}
          start={due}
          onChange={setDue}
          testID="remind-due"
        />
        <Button
          title={t('reminderCreate')}
          busy={busy}
          onPress={() => void save()}
          testID="remind-save"
        />
      </View>
    </Sheet>
  );
}

const useStyles = themed(() => ({
  form: { padding: space[4], gap: space[3] },
  presets: { flexDirection: 'row', flexWrap: 'wrap', gap: space[2] },
}));
