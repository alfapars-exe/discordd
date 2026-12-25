import { useEffect, useMemo, useRef, useState } from 'react';
import { FlatList, Text, View } from 'react-native';
import { useTranslation } from 'react-i18next';
import { getAuthSessionSnapshot } from '../../../client/src/api/authSessionEvents';
import { getChannels } from '../../../client/src/api/channels';
import {
  buildForwardContent,
  canForwardToChannel,
} from '../../../client/src/components/chat/forwardMessageContent';
import type { ChatMessage } from '../../../client/src/hooks/useChatContext';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { useComposerDraftStore } from '../../../client/src/stores/composerDraftStore';
import { useDMStore } from '../../../client/src/stores/dmStore';
import { useGroupDMStore } from '../../../client/src/stores/groupDMStore';
import { useMessageStore } from '../../../client/src/stores/messageStore';
import { useServerStore } from '../../../client/src/stores/serverStore';
import { useToastStore } from '../../../client/src/stores/toastStore';
import { memberName } from '../people/names';
import { Field, Row } from '../ui/controls';
import { ListState } from '../ui/ListState';
import { space, themed } from '../ui/theme';
import { describe, fetchFile } from './Attachments';
import { Panel } from './Panel';

type Destination = {
  kind: 'dm' | 'group' | 'channel';
  id: string;
  serverId?: string;
  label: string;
  detail: string;
};

/** Every file again, opened where it was encrypted; one that cannot be opened stops it all. */
const filesOf = (message: ChatMessage) =>
  Promise.all(
    message.attachments.map((file, index) => {
      const shown = describe(message, file, index);
      if (shown.encrypted && !shown.secret) throw new Error('missing_encrypted_file_key');
      return fetchFile(shown);
    }),
  );

/** Sends a copy of the message elsewhere, encrypted anew if that place is encrypted. */
export function ForwardSheet({ message, onClose }: { message: ChatMessage; onClose: () => void }) {
  const styles = useStyles();
  const { t } = useTranslation('chat');
  const dms = useDMStore((s) => s.channels);
  const { groups, pendingSends } = useGroupDMStore();
  const [query, setQuery] = useState('');
  const [busy, setBusy] = useState<string>();
  const { channels, loading, failed, reload } = useTargets();

  // Only for this account and exactly this message, however long the upload takes.
  const [owner] = useState(() => ({
    id: useAuthStore.getState().user!.id,
    drafts: useComposerDraftStore.getState().generation,
    auth: getAuthSessionSnapshot().generation,
  }));
  const live = useRef(true);
  const source = useRef(message);
  source.current = message;
  const isOwner = () =>
    live.current &&
    useAuthStore.getState().user?.id === owner.id &&
    useComposerDraftStore.getState().generation === owner.drafts;
  useEffect(() => {
    live.current = true;
    const stops = [
      useAuthStore.subscribe((now, before) => {
        if (now.user?.id !== before.user?.id) onClose();
      }),
      useComposerDraftStore.subscribe((now, before) => {
        if (now.generation !== before.generation) onClose();
      }),
    ];
    return () => {
      live.current = false;
      stops.forEach((stop) => stop());
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const destinations = useMemo(() => {
    const wanted = query.trim().toLocaleLowerCase();
    return [
      ...dms
        .filter((dm) => dm.status === 'accepted')
        .map(
          (dm): Destination => ({
            kind: 'dm',
            id: dm.id,
            label: memberName(dm.other_user),
            detail: t('directMessages'),
          }),
        ),
      ...groups.map(
        (group): Destination => ({
          kind: 'group',
          id: group.id,
          label: group.name,
          detail: t('forwardGroupChats'),
        }),
      ),
      ...channels,
    ].filter(({ label, detail }) => `${label} ${detail}`.toLocaleLowerCase().includes(wanted));
  }, [channels, dms, groups, query, t]);

  const forward = async (to: Destination) => {
    if (busy || !isOwner()) return;
    const original = message;
    const isCurrent = () => isOwner() && source.current === original;
    const { addToast } = useToastStore.getState();
    setBusy(`${to.kind}:${to.id}`);
    try {
      const files = await filesOf(original);
      if (!isCurrent() || !(await stillOpen(to, isCurrent))) {
        if (isCurrent()) throw new Error('forward_destination_changed');
        return;
      }
      if (!isCurrent()) return;
      const content = buildForwardContent(original, t('forwardedFrom'));
      const context = { ownerId: owner.id, authGeneration: owner.auth, isCurrent };
      const sent =
        to.kind === 'channel'
          ? await useMessageStore
              .getState()
              .sendMessage(to.id, content, files, undefined, to.serverId, context)
          : to.kind === 'group'
          ? await useGroupDMStore.getState().send(to.id, content, undefined, files, context)
          : await useDMStore.getState().sendMessage(to.id, content, files, undefined, context);
      if (!sent) throw new Error('send_failed');
      if (!isCurrent()) return;
      const group = useGroupDMStore.getState();
      const recovery =
        to.kind === 'group' &&
        (!!group.pendingSends[to.id] || !!group.uploadRecoveries[to.id]?.length);
      onClose();
      addToast(
        recovery ? 'warning' : 'success',
        recovery ? t('forwardGroupRecovery') : t('forwardSuccess', { destination: to.label }),
      );
    } catch {
      if (!isCurrent()) return;
      const pending = to.kind === 'group' && useGroupDMStore.getState().pendingSends[to.id];
      addToast(pending ? 'warning' : 'error', t(pending ? 'forwardGroupPending' : 'forwardFailed'));
    } finally {
      if (isOwner()) setBusy(undefined);
    }
  };

  return (
    <Panel title={t('forwardMessage')} onClose={onClose} testID="forward">
      <View style={styles.head}>
        <Field
          label={t('forwardSearch')}
          value={query}
          onChangeText={setQuery}
          testID="forward-search"
        />
        <Text style={styles.note}>{t('forwardSecurityNote')}</Text>
      </View>
      <FlatList
        data={destinations}
        keyExtractor={(to) => `${to.kind}:${to.id}`}
        keyboardShouldPersistTaps="handled"
        ListHeaderComponent={
          failed && destinations.length ? (
            <ListState
              loading={false}
              error={t('forwardTargetsFailed')}
              empty=""
              onRetry={reload}
            />
          ) : null
        }
        ListEmptyComponent={
          <ListState
            loading={loading}
            error={failed && t('forwardTargetsFailed')}
            empty={t('forwardEmpty')}
            onRetry={reload}
          />
        }
        renderItem={({ item }) => (
          <Row
            title={item.label}
            detail={item.detail}
            disabled={!!busy || (item.kind === 'group' && !!pendingSends[item.id])}
            end={
              <Text style={styles.send}>
                {t(busy === `${item.kind}:${item.id}` ? 'forwardSending' : 'forwardSend')}
              </Text>
            }
            onPress={() => void forward(item)}
            testID={`forward-${item.kind}-${item.id}`}
          />
        )}
      />
    </Panel>
  );
}

/** The permission may have gone while the files were on their way. */
async function stillOpen(to: Destination, isCurrent: () => boolean): Promise<boolean> {
  if (to.kind === 'channel') {
    const latest = await getChannels(to.serverId!, { isCurrent });
    return !!latest.data?.some((group) =>
      group.channels.some((channel) => channel.id === to.id && canForwardToChannel(channel)),
    );
  }
  if (to.kind === 'dm')
    return useDMStore.getState().channels.some((dm) => dm.id === to.id && dm.status === 'accepted');
  await useGroupDMStore.getState().fetchGroups();
  if (!isCurrent()) return false;
  const now = useGroupDMStore.getState();
  if (now.error || !now.groupsReady || now.pendingSends[to.id]) return false;
  if (!now.groups.some((group) => group.id === to.id)) return false;
  await now.restorePendingSends();
  return true;
}

function useTargets() {
  const servers = useServerStore((s) => s.servers);
  const [state, setState] = useState<{
    channels: Destination[];
    loading: boolean;
    failed: boolean;
  }>({ channels: [], loading: true, failed: false });
  const [round, setRound] = useState(0);
  useEffect(() => {
    let current = true;
    void (async () => {
      let failed = false;
      if (!useDMStore.getState().channels.length)
        failed =
          (await useDMStore
            .getState()
            .fetchChannels()
            .catch(() => false)) === false;
      if (!current) return;
      if (!useGroupDMStore.getState().groupsReady) {
        await useGroupDMStore
          .getState()
          .fetchGroups()
          .catch(() => {});
        failed ||= !useGroupDMStore.getState().groupsReady;
      }
      if (!current) return;
      const found = await Promise.all(
        servers.map(async (server) => {
          const result = await getChannels(server.id).catch(() => undefined);
          if (!result?.success || !result.data) {
            failed = true;
            return [];
          }
          const texts = result.data
            .flatMap((group) => group.channels)
            .filter((channel) => channel.type === 'text');
          if (texts.some((channel) => channel.effective_permissions === undefined)) failed = true;
          return texts.filter(canForwardToChannel).map(
            (channel): Destination => ({
              kind: 'channel',
              id: channel.id,
              serverId: server.id,
              label: `#${channel.name}`,
              detail: server.name,
            }),
          );
        }),
      );
      if (current) setState({ channels: found.flat(), loading: false, failed });
    })();
    return () => {
      current = false;
    };
  }, [servers, round]);
  const reload = () => {
    setState((now) => ({ ...now, loading: true, failed: false }));
    setRound(round + 1);
  };
  return { ...state, reload };
}

const useStyles = themed((theme) => ({
  head: { paddingHorizontal: space[4], gap: space[2] },
  note: { color: theme.muted, fontSize: 13, paddingBottom: space[2] },
  send: { color: theme.primary, fontWeight: '700' },
}));
