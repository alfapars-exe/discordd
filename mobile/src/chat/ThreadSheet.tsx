import { useCallback, useEffect, useRef, useState } from 'react';
import { View } from 'react-native';
import { useTranslation } from 'react-i18next';
import { getAuthGeneration } from '../../../client/src/api/client';
import { createThread, listThreads, setThreadArchived } from '../../../client/src/api/threads';
import { useChatContext, type ChatMessage } from '../../../client/src/hooks/useChatContext';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { useServerStore } from '../../../client/src/stores/serverStore';
import { useThreadStore } from '../../../client/src/stores/threadStore';
import { useToastStore } from '../../../client/src/stores/toastStore';
import { useUIStore } from '../../../client/src/stores/uiStore';
import type { Channel } from '../../../client/src/types';
import { Button, Field, Row } from '../ui/controls';
import { ListState } from '../ui/ListState';
import { Sheet } from '../ui/Sheet';
import { space, themed } from '../ui/theme';
import { useLoad } from '../ui/useLoad';

export function openThread(thread: Channel, serverId: string) {
  useThreadStore.getState().remember(thread, serverId);
  const server = useServerStore.getState().servers.find((one) => one.id === serverId);
  useUIStore
    .getState()
    .openTab(
      thread.id,
      'text',
      thread.name,
      server && { serverId, serverName: server.name, serverIconUrl: server.icon_url },
    );
}

/** The thread of a message: start it, open it, close or reopen it. */
export function ThreadSheet({ message, onClose }: { message: ChatMessage; onClose: () => void }) {
  const styles = useStyles();
  const { t } = useTranslation('chat');
  const { channelId, ...chat } = useChatContext();
  const serverId = chat.serverId!;
  const owner = useAuthStore((s) => s.user?.id);
  const [generation] = useState(getAuthGeneration);
  const [name, setName] = useState((message.content || t('threadDefaultName')).slice(0, 100));
  const [busy, setBusy] = useState(false);
  const live = useRef(true);
  useEffect(() => {
    live.current = true;
    return () => {
      live.current = false;
    };
  }, []);
  const isCurrent = useCallback(
    () => live.current && generation === getAuthGeneration(),
    [generation],
  );
  const { data, loading, failed, reload } = useLoad(
    useCallback(
      () => listThreads(serverId, channelId, true, { expectedUserId: owner, isCurrent }),
      [serverId, channelId, owner, isCurrent],
    ),
  );
  const threads = data?.threads.filter((one) => one.starter_message_id === message.id) ?? [];

  /** One request at a time; an answer for a closed sheet is dropped. */
  const run = async (work: () => Promise<Channel | undefined>, bad: string) => {
    setBusy(true);
    const changed = await work().catch(() => undefined);
    if (!isCurrent()) return undefined;
    setBusy(false);
    if (!changed) useToastStore.getState().addToast('error', bad);
    return changed;
  };
  const open = (thread: Channel) => {
    onClose();
    openThread(thread, serverId);
  };
  const context = { expectedUserId: owner, isCurrent };
  const create = async () => {
    const thread = await run(
      async () => (await createThread(serverId, channelId, message.id, name.trim(), context)).data,
      t('threadCreateFailed'),
    );
    if (!thread) return;
    useToastStore.getState().addToast('success', t('threadCreated'));
    open(thread);
  };
  const toggle = async (thread: Channel) => {
    const changed = await run(
      async () => (await setThreadArchived(serverId, thread.id, !thread.archived_at, context)).data,
      t('threadUpdateFailed'),
    );
    if (!changed) return;
    useThreadStore.getState().remember(changed, serverId);
    void reload();
  };

  return (
    <Sheet open onClose={onClose} title={t('threadTitle')}>
      {threads.map((thread) => (
        <View key={thread.id}>
          <Row
            icon="thread"
            title={thread.name}
            detail={t(thread.archived_at ? 'threadArchived' : 'threadActive')}
            disabled={busy}
            onPress={() => open(thread)}
            testID="thread-open"
          />
          <Row
            title={t(thread.archived_at ? 'threadReopen' : 'threadArchive')}
            icon={thread.archived_at ? 'back' : 'lock'}
            disabled={busy}
            onPress={() => void toggle(thread)}
            testID="thread-archive"
          />
        </View>
      ))}
      {!data ? (
        <ListState
          loading={loading}
          error={failed && t('threadLoadFailed')}
          empty=""
          onRetry={() => void reload()}
        />
      ) : (
        !threads.length && (
          <View style={styles.form}>
            <Field
              label={t('threadName')}
              value={name}
              onChangeText={setName}
              maxLength={100}
              testID="thread-name"
            />
            <Button
              title={t('threadCreate')}
              busy={busy}
              disabled={!name.trim()}
              onPress={() => void create()}
              testID="thread-create"
            />
          </View>
        )
      )}
    </Sheet>
  );
}

const useStyles = themed(() => ({ form: { padding: space[4], gap: space[3] } }));
