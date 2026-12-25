import { useRef, useState } from 'react';
import { FlatList, Text, View } from 'react-native';
import { useTranslation } from 'react-i18next';
import { getAuthGeneration } from '../../../client/src/api/client';
import { decideSpam, listSpam, type SpamEntry } from '../../../client/src/api/spam';
import { useOpenAtMessage } from '../../../client/src/hooks/useOpenAtMessage';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { usePreferencesStore } from '../../../client/src/stores/preferencesStore';
import { useSpamDecisionStore } from '../../../client/src/stores/spamDecisionStore';
import { useUIStore } from '../../../client/src/stores/uiStore';
import { formatFullDateTime } from '../../../client/src/utils/dateFormat';
import { Button } from '../ui/controls';
import { space, themed } from '../ui/theme';
import { ListState } from '../ui/ListState';
import { ReportSheet } from './ReportSheet';
import { useLoad } from '../ui/useLoad';

const keyOf = (entry: SpamEntry) => `${entry.source_kind}:${entry.message_id}`;
const firstPage = () => listSpam();

/** Messages the spam filter hid: show again, take off the list, report or open. */
export function Spam() {
  const styles = useStyles();
  const { t } = useTranslation('inbox');
  const userId = useAuthStore((s) => s.user!.id);
  const decisions = useSpamDecisionStore((s) => s.decisions);
  const decisionsOf = useSpamDecisionStore((s) => s.accountId);
  const syncError = useSpamDecisionStore((s) => s.syncError);
  const { data, loading, failed, reload, change } = useLoad(firstPage);
  const [actionFailed, setActionFailed] = useState(false);
  const [paging, setPaging] = useState(false);
  const [pending, setPending] = useState(false);
  const [reporting, setReporting] = useState<SpamEntry>();
  const deciding = useRef(false);

  const entries = (data?.entries ?? []).filter(
    (entry) => decisionsOf !== userId || decisions[keyOf(entry)]?.revision !== entry.revision,
  );
  const error = failed || actionFailed || syncError;

  const refresh = () => {
    setActionFailed(false);
    void reload();
    void useSpamDecisionStore.getState().refresh();
  };

  const more = async () => {
    setPaging(true);
    const answer = await listSpam(data?.next_cursor);
    setPaging(false);
    setActionFailed(!answer.success);
    const next = answer.data;
    if (!answer.success || !next) return;
    change((now) => {
      const known = new Set(now.entries.map(keyOf));
      return {
        entries: [...now.entries, ...next.entries.filter((entry) => !known.has(keyOf(entry)))],
        next_cursor: next.next_cursor,
      };
    });
  };

  const decide = async (entry: SpamEntry, decision: 'restore' | 'dismiss') => {
    if (deciding.current) return;
    deciding.current = true;
    setPending(true);
    const generation = getAuthGeneration();
    const isCurrent = () =>
      useAuthStore.getState().user?.id === userId && getAuthGeneration() === generation;
    const answer = await decideSpam(entry, decision, { isCurrent }).catch(() => undefined);
    deciding.current = false;
    setPending(false);
    if (!isCurrent()) return;
    setActionFailed(!answer?.success);
    if (!answer?.success) return;
    const { source_kind, message_id, revision } = entry;
    // The live event that says the same can be late or lost.
    useSpamDecisionStore.getState().apply({
      user_id: userId,
      source_kind,
      message_id,
      revision,
      status: decision === 'restore' ? 'restored' : 'dismissed',
    });
    const preferences = usePreferencesStore.getState();
    if (decision === 'restore' && preferences.accountId === userId) {
      preferences.set({ privacy: { spamRestoredMessages: { [message_id]: revision } } });
    }
    change((now) => ({
      ...now,
      entries: now.entries.filter(
        (other) => keyOf(other) !== keyOf(entry) || other.revision !== revision,
      ),
    }));
  };

  return (
    <>
      <FlatList
        data={entries}
        keyExtractor={keyOf}
        ListHeaderComponent={
          error && entries.length > 0 ? (
            <Text accessibilityRole="alert" style={styles.error}>
              {t('spamError')}
            </Text>
          ) : null
        }
        ListEmptyComponent={
          <ListState
            loading={loading}
            error={error && t('spamError')}
            empty={t('spamEmpty')}
            onRetry={refresh}
          />
        }
        ListFooterComponent={
          data?.next_cursor ? (
            <View style={styles.more}>
              <Button
                title={t('loadMore')}
                kind="plain"
                busy={paging}
                disabled={loading}
                onPress={() => void more()}
                testID="spam-more"
              />
            </View>
          ) : null
        }
        onRefresh={refresh}
        refreshing={loading && entries.length > 0}
        renderItem={({ item }) => (
          <Entry
            entry={item}
            pending={pending}
            onDecide={(decision) => void decide(item, decision)}
            onReport={() => setReporting(item)}
          />
        )}
      />
      {reporting && (
        <ReportSheet
          key={keyOf(reporting)}
          entry={reporting}
          onClose={() => setReporting(undefined)}
        />
      )}
    </>
  );
}

type EntryProps = {
  entry: SpamEntry;
  pending: boolean;
  onDecide: (decision: 'restore' | 'dismiss') => void;
  onReport: () => void;
};

function Entry({ entry, pending, onDecide, onReport }: EntryProps) {
  const styles = useStyles();
  const { t, i18n } = useTranslation('inbox');
  const { openAtMessage, openAtDMMessage } = useOpenAtMessage();
  const { source_kind, server_id, channel_id, message_id, unavailable } = entry;

  const open = () => {
    if (source_kind === 'dm') void openAtDMMessage(channel_id, message_id);
    else if (source_kind === 'group') {
      useUIStore.getState().openTab(channel_id, 'group-dm', t('spamGroup'));
    } else if (server_id) void openAtMessage(server_id, channel_id, message_id);
  };

  return (
    <View style={styles.entry} testID={`spam-${message_id}`}>
      <Text style={styles.title}>{t(unavailable ? 'spamUnavailable' : 'spamReference')}</Text>
      <Text style={styles.muted}>{formatFullDateTime(entry.created_at, i18n.language)}</Text>
      <View style={styles.actions}>
        <Button
          title={t('spamOpen')}
          disabled={unavailable}
          onPress={open}
          testID={`spam-open-${message_id}`}
        />
        <Button
          title={t('spamRestore')}
          kind="plain"
          disabled={pending || unavailable}
          onPress={() => onDecide('restore')}
          testID={`spam-restore-${message_id}`}
        />
        <Button
          title={t('spamDismiss')}
          kind="plain"
          disabled={pending}
          onPress={() => onDecide('dismiss')}
          testID={`spam-dismiss-${message_id}`}
        />
        <Button
          title={t('spamReport')}
          kind="danger"
          disabled={!entry.author_id || unavailable}
          onPress={onReport}
          testID={`spam-report-${message_id}`}
        />
      </View>
    </View>
  );
}

const useStyles = themed((theme) => ({
  error: { padding: space[4], color: theme.danger },
  more: { padding: space[4] },
  entry: {
    padding: space[4],
    gap: space[1],
    borderBottomWidth: 1,
    borderBottomColor: theme.border,
  },
  title: { color: theme.title, fontSize: 16 },
  muted: { color: theme.muted },
  actions: { flexDirection: 'row', flexWrap: 'wrap', gap: space[2], paddingTop: space[2] },
}));
