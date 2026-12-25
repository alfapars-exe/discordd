import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import { useTranslation } from 'react-i18next';
import {
  ChatContext,
  type ChatContextValue,
  type ChatMessage,
} from '../../../client/src/hooks/useChatContext';
import { useReplyNavigation } from '../../../client/src/hooks/useReplyNavigation';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { composerKey, useComposerDraftStore } from '../../../client/src/stores/composerDraftStore';
import { useE2EEStore } from '../../../client/src/stores/e2eeStore';
import { useGroupDMStore } from '../../../client/src/stores/groupDMStore';
import type { MemberWithRoles, PublicUser } from '../../../client/src/types';
import type { GroupDM, GroupDMMessage } from '../../../client/src/types/groupDM';
import { groupAttachmentKeyIndex } from '../../../client/src/utils/groupAttachmentKeys';
import { pinCurrentGroupDMMessage } from '../../../client/src/utils/groupDMPins';
import { Button } from '../ui/controls';
import { Banner } from './Banner';
import { toastError } from './dms';
import { readAllMessages } from './groups';

const NOBODY: string[] = [];
/** The least a full page or a window around one message holds; fewer means there is no more. */
const FULL = 25;

const unknown = (id: string): PublicUser =>
  ({ id, username: '?', display_name: null, avatar_url: null } as PublicUser);

/** Group messages in the shape every chat page shows. */
function toChat(messages: GroupDMMessage[], group: GroupDM): ChatMessage[] {
  const byId = new Map(messages.map((message) => [message.id, message]));
  const authorOf = (message: GroupDMMessage) =>
    message.user ??
    group.members.find(({ id }) => id === message.user_id) ??
    unknown(message.user_id);
  return messages.map((message) => {
    const answered = message.reply_to_id ? byId.get(message.reply_to_id) : undefined;
    return {
      ...message,
      is_pinned: false,
      author: authorOf(message),
      reactions: message.reactions ?? [],
      attachments: (message.attachments ?? []).map((file, index) => ({
        ...file,
        file_key_index: groupAttachmentKeyIndex(file, index),
      })),
      referenced_message: message.reply_to_id
        ? {
            id: message.reply_to_id,
            author: answered ? authorOf(answered) : null,
            content: answered?.content ?? null,
          }
        : null,
    };
  });
}

/** Lets the shared chat page show and write a group conversation. */
export function GroupProvider({ group, children }: { group: GroupDM; children: ReactNode }) {
  const { id, key_epoch: epoch } = group;
  const { t } = useTranslation('common');
  const me = useAuthStore((s) => s.user?.id);
  const draftKey = composerKey(me, 'group', id);
  const stored = useGroupDMStore((s) => s.messages[id]);
  const hasMoreAfter = useGroupDMStore((s) => s.hasMoreAfterByGroup[id] ?? false);
  const target = useGroupDMStore((s) => (s.scrollTarget?.groupId === id ? s.scrollTarget : null));
  const draft = useComposerDraftStore((s) => s.drafts[draftKey]);
  const ready = useGroupDMStore((s) => s.groupsReady);
  const keys = useE2EEStore((s) => s.initStatus);
  const device = useE2EEStore((s) => s.localDeviceId);
  const [asked, setAsked] = useState<'loaded' | 'failed'>();
  const [first, setFirst] = useState<string>();
  const [older, setOlder] = useState(false);
  const addFilesRef = useRef<((files: File[]) => void) | null>(null);

  const messages = useMemo(() => toChat(stored ?? [], group), [stored, group]);
  const members = useMemo(
    () =>
      group.members.map(
        (member) =>
          ({ ...member, roles: [], effective_permissions: 0 } as unknown as MemberWithRoles),
      ),
    [group.members],
  );
  const replyId = draft?.groupReplyToId;
  const replyingTo =
    draft?.replyingTo ?? messages.find((message) => message.id === replyId) ?? null;

  // A sent message that was never confirmed gives its words back once the draft is free.
  const pending = useGroupDMStore((s) => s.pendingSends[id]);
  const sending = !!draft?.sending;
  useEffect(() => {
    if (pending?.restored && !sending) useGroupDMStore.getState().prefillPendingDraft(id);
  }, [id, pending, sending]);

  // Each change of the members brings a new key, with which the messages are read again.
  const fetchMessages = useCallback(async () => {
    if (!ready || keys !== 'ready' || !device || !epoch) return;
    setAsked(undefined);
    await useGroupDMStore.getState().fetchMessages(id);
    setAsked(useGroupDMStore.getState().messages[id] ? 'loaded' : 'failed');
  }, [id, ready, keys, device, epoch]);

  /** The store has no single older page: it reads all that is left, once. */
  const fetchOlderMessages = useCallback(async () => {
    if (older) return;
    setOlder(true);
    if (await readAllMessages(id)) setFirst(useGroupDMStore.getState().messages[id]?.[0]?.id);
    setOlder(false);
  }, [id, older]);

  const contains = useCallback(
    (messageId: string) =>
      !!useGroupDMStore.getState().messages[id]?.some((message) => message.id === messageId),
    [id],
  );
  const loadAround = useCallback(
    (messageId: string, context: { isCurrent: () => boolean }) =>
      useGroupDMStore.getState().fetchMessagesAround(id, messageId, context),
    [id],
  );
  const scroll = useCallback(
    (messageId: string | null) => {
      const { scrollTarget, setScrollTarget, clearScrollTarget } = useGroupDMStore.getState();
      if (messageId) setScrollTarget(id, messageId);
      else if (scrollTarget) clearScrollTarget(scrollTarget.request);
    },
    [id],
  );
  const setScrollToMessageId = useReplyNavigation(draftKey, contains, loadAround, scroll);

  const value = useMemo<ChatContextValue>(() => {
    const store = useGroupDMStore.getState();
    return {
      mode: 'dm',
      channelId: id,
      channelName: group.name,
      messages,
      isLoading: !stored && !asked,
      isLoadingMore: older,
      hasMore: messages.length >= FULL && messages[0].id !== first,
      hasMoreAfter,
      replyingTo,
      scrollToMessageId: target?.messageId ?? null,
      typingUsers: NOBODY,
      // The store refuses while an earlier message or its files are unsettled, and says why.
      sendMessage: async (content, files, replyTo) => {
        const { send, uploadRecoveries } = useGroupDMStore.getState();
        if (uploadRecoveries[id]?.some((item) => item.retrying)) return false;
        return send(id, content, replyTo, files);
      },
      editMessage: (messageId, content) => store.edit(id, messageId, content),
      deleteMessage: (messageId) => store.removeMessage(id, messageId),
      fetchMessages,
      fetchOlderMessages,
      fetchNewerMessages: async () => {},
      jumpToPresent: () => store.jumpToPresent(id),
      toggleReaction: (messageId, emoji) => void store.toggleReaction(id, messageId, emoji),
      setReplyingTo: (message) =>
        useComposerDraftStore
          .getState()
          .patch(draftKey, { replyingTo: message, groupReplyToId: message?.id }),
      setScrollToMessageId,
      sendTyping: () => {},
      pinMessage: async (messageId) => {
        if (!(await pinCurrentGroupDMMessage(id, messageId))) toastError();
      },
      // The messages do not say what is pinned; the page of pins takes one off.
      unpinMessage: async () => {},
      isMessagePinned: () => false,
      addFilesRef,
      canSend: true,
      canManageMessages: true,
      showRoleColors: false,
      members,
    };
  }, [
    id,
    group.name,
    messages,
    members,
    stored,
    asked,
    older,
    first,
    hasMoreAfter,
    replyingTo,
    target,
    draftKey,
    fetchMessages,
    fetchOlderMessages,
    setScrollToMessageId,
  ]);
  return (
    <ChatContext.Provider value={value}>
      {asked === 'failed' && !stored && (
        <Banner warning text={t('somethingWentWrong')} testID="load-failed">
          <Button
            title={t('errorBoundary.retry')}
            kind="plain"
            onPress={() => void fetchMessages()}
            testID="load-again"
          />
        </Banner>
      )}
      {children}
    </ChatContext.Provider>
  );
}
