import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { Text, View } from 'react-native';
import { useNavigation } from '@react-navigation/native';
import type { NativeStackScreenProps } from '@react-navigation/native-stack';
import { useTranslation } from 'react-i18next';
import type { ChatMessage } from '../../../client/src/hooks/useChatContext';
import { useConfirm } from '../../../client/src/hooks/useConfirm';
import { composerKey, useComposerDraftStore } from '../../../client/src/stores/composerDraftStore';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { useE2EEStore } from '../../../client/src/stores/e2eeStore';
import { useGroupDMStore } from '../../../client/src/stores/groupDMStore';
import { useToastStore } from '../../../client/src/stores/toastStore';
import { CallButtons } from '../voice/CallButtons';
import { Conversation } from '../chat/Conversation';
import { memberName } from '../people/names';
import { ReportSheet } from '../people/ReportSheet';
import type { Routes } from '../routes';
import { Button, IconButton } from '../ui/controls';
import { ListState } from '../ui/ListState';
import { themed } from '../ui/theme';
import { Banner } from './Banner';
import { toastError } from './dms';
import { GroupProvider } from './GroupProvider';
import { groupError, useGroup } from './groups';

/** One group conversation. It is always encrypted. */
export function GroupDmScreen({ route, navigation }: NativeStackScreenProps<Routes, 'GroupDm'>) {
  const { t } = useTranslation(['common', 'chat', 'phone']);
  const { channelId, name } = route.params;
  const group = useGroup(channelId);
  const title = group?.name ?? name;
  const known = !!group;
  const [unread] = useState(group?.unread_count ?? 0);
  const [reporting, setReporting] = useState<ChatMessage>();
  useRestoredSends();
  useEffect(
    () => navigation.setOptions({ title, headerRight: known ? headerOf(channelId) : undefined }),
    [navigation, title, known, channelId],
  );

  // Every change of the members starts the count of read messages anew.
  const read = useRef<string>(undefined);
  const onRead = useCallback(
    (messageId: string) => {
      read.current = messageId;
      void useGroupDMStore.getState().markRead(channelId, messageId);
    },
    [channelId],
  );
  const epoch = group?.key_epoch;
  useEffect(() => {
    if (epoch && read.current) onRead(read.current);
  }, [epoch, onRead]);

  const actions = useMemo(
    () => ({
      thread: false as const,
      'copy-link': false as const,
      save: false as const,
      reminder: false as const,
      applications: false as const,
      report: setReporting,
      'mark-unread': async (message: ChatMessage) => {
        read.current = undefined;
        if (await useGroupDMStore.getState().markUnread(channelId, message.id))
          useToastStore.getState().addToast('success', t('chat:markedUnread'));
        else toastError(t('chat:markUnreadFailed'));
      },
    }),
    [channelId, t],
  );

  if (!group) return <GroupMissing />;
  return (
    <GroupProvider group={group}>
      <Trouble groupId={channelId} />
      <Unsettled groupId={channelId} />
      <Conversation
        kind="group"
        encrypted
        welcome={t('phone:dm.groupWelcome', { name: group.name })}
        placeholder={t('messageGroup', { name: group.name })}
        actions={actions}
        unread={unread}
        onRead={onRead}
      />
      {reporting && (
        <ReportSheet
          target={{
            userId: reporting.user_id,
            name: memberName(reporting.author),
            message: {
              kind: 'group',
              channelId,
              messageId: reporting.id,
              content: reporting.content ?? '',
              encrypted: true,
            },
          }}
          onClose={() => setReporting(undefined)}
        />
      )}
    </GroupProvider>
  );
}

const headerOf = (channelId: string) => () => <HeaderActions channelId={channelId} />;

function HeaderActions({ channelId }: { channelId: string }) {
  const styles = useStyles();
  const { t } = useTranslation(['chat', 'phone']);
  const navigation = useNavigation();
  return (
    <View style={styles.row}>
      <CallButtons channelId={channelId} />
      <IconButton
        icon="search"
        label={t('searchMessages')}
        onPress={() => navigation.navigate('GroupSearch', { channelId })}
        testID="open-search"
      />
      <IconButton
        icon="members"
        label={t('phone:dm.details')}
        onPress={() => navigation.navigate('GroupDetails', { channelId })}
        testID="open-details"
      />
    </View>
  );
}

/** Nothing can be sent before it is known what was left unfinished, as after a new group. */
function useRestoredSends() {
  const ready = useGroupDMStore((s) => s.groupsReady);
  const ids = useGroupDMStore((s) =>
    s.groups
      .map((group) => group.id)
      .sort()
      .join(),
  );
  const keys = useE2EEStore((s) => s.initStatus);
  const device = useE2EEStore((s) => s.localDeviceId);
  useEffect(() => {
    if (ready && keys === 'ready' && device) void useGroupDMStore.getState().restorePendingSends();
  }, [ready, ids, keys, device]);
}

/** The group is not in the list: it is still loading, or this person is no longer in it. */
export function GroupMissing() {
  const { t } = useTranslation('common');
  const { groupsReady, loading, error, fetchGroups } = useGroupDMStore();
  useEffect(() => {
    if (!useGroupDMStore.getState().groupsReady) void fetchGroups();
  }, [fetchGroups]);
  return (
    <ListState
      loading={!groupsReady && (loading || !error)}
      error={!groupsReady && t('somethingWentWrong')}
      empty={t('groupUnavailable')}
      onRetry={() => void fetchGroups()}
    />
  );
}

/** What went wrong last, and whether unfinished messages could be read. */
function Trouble({ groupId }: { groupId: string }) {
  const { t } = useTranslation('common');
  const { error, restoreStatus, restoreBlocked, restorePendingSends } = useGroupDMStore();
  const blocked = restoreStatus === 'error' || restoreBlocked.includes(groupId);
  if (!error && !blocked) return null;
  return (
    <Banner warning text={groupError(error ?? 'groupSendRestoreBlocked')} testID="group-error">
      {blocked && (
        <Button
          title={t('groupSendRestoreRetry')}
          kind="plain"
          onPress={() => void restorePendingSends(true)}
          testID="restore-again"
        />
      )}
    </Banner>
  );
}

/** A message whose sending is not certain, and files that did not arrive with theirs. */
function Unsettled({ groupId }: { groupId: string }) {
  const { t } = useTranslation('common');
  const confirm = useConfirm();
  const { pendingSends, uploadRecoveries, restoreStatus, restoreBlocked } = useGroupDMStore();
  const store = useGroupDMStore.getState();
  const me = useAuthStore((s) => s.user?.id);
  const sending = useComposerDraftStore(
    (s) => !!s.drafts[composerKey(me, 'group', groupId)]?.sending,
  );
  const pending = pendingSends[groupId];
  // A message on its way for the first time is no news.
  const [stuck, setStuck] = useState<string>();
  if (pending && !pending.busy && stuck !== pending.id) setStuck(pending.id);
  const waiting = pending?.busy || sending;

  const cancel = async () => {
    const sure = await confirm({
      message: t('groupSendCancelConfirm'),
      confirmLabel: t('groupSendCancel'),
    });
    if (sure && useGroupDMStore.getState().pendingSends[groupId]?.id === pending?.id)
      await store.cancelPendingSend(groupId);
  };
  return (
    <>
      {pending && pending.id === stuck && (
        <Banner
          text={`${t(
            pending.resultConfirmed
              ? 'groupSendCommittedRecovery'
              : pending.restored
              ? 'groupSendRestored'
              : 'groupSendUncertain',
          )} ${t(pending.stored ? 'groupSendSavedKeepOpen' : 'groupSendKeepOpen')}`}
          testID="pending-send"
        >
          {pending.restored && <Files files={pending.files} />}
          <Button
            title={t(
              pending.busy
                ? 'groupSendChecking'
                : pending.lookupOnly || !pending.current()
                ? 'groupSendCheckOnly'
                : 'groupSendCheckRetry',
            )}
            disabled={waiting || restoreStatus !== 'ready' || restoreBlocked.includes(groupId)}
            onPress={() => void store.retryPendingSend(groupId)}
            testID="pending-check"
          />
          {!pending.resultConfirmed && (
            <Button
              title={t('groupSendCancel')}
              kind="plain"
              disabled={waiting}
              onPress={() => void cancel()}
              testID="pending-cancel"
            />
          )}
        </Banner>
      )}
      {uploadRecoveries[groupId]?.map((item) => (
        <Banner
          key={item.id}
          text={t(
            item.cancelled
              ? 'groupSendCancelledFiles'
              : item.retryable
              ? 'groupUploadsPartial'
              : 'groupUploadsReview',
            { count: item.files.length },
          )}
          testID="failed-files"
        >
          <Files files={item.files} />
          {item.retryable && (
            <Button
              title={t(item.retrying ? 'groupRetryingFiles' : 'groupRetryFailedFiles')}
              disabled={item.retrying || sending || !!pending}
              onPress={() => void store.retryUploadRecovery(groupId, item.id)}
              testID="files-again"
            />
          )}
          <Button
            title={t('groupReviewFiles')}
            kind="plain"
            disabled={item.retrying || sending || !!pending}
            onPress={() => {
              if (store.restoreUploadRecovery(groupId, item.id) && !item.cancelled)
                useToastStore.getState().addToast('warning', t('groupReviewUploadSelection'));
            }}
            testID="files-review"
          />
          <Button
            title={t('groupDismissFailedFiles')}
            kind="plain"
            disabled={item.retrying || !!pending}
            onPress={() => store.dismissUploadRecovery(groupId, item.id)}
            testID="files-dismiss"
          />
        </Banner>
      ))}
    </>
  );
}

function Files({ files }: { files?: File[] }) {
  const styles = useStyles();
  if (!files?.length) return null;
  return <Text style={styles.files}>{files.map((file) => file.name).join(', ')}</Text>;
}

const useStyles = themed((theme) => ({
  row: { flexDirection: 'row' },
  files: { width: '100%', color: theme.title, fontSize: 14 },
}));
