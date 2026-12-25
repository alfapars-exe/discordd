import { useEffect, useState } from 'react';
import { useNavigation } from '@react-navigation/native';
import { useTranslation } from 'react-i18next';
import {
  getApplicationInvocation,
  invokeMessageApplicationAction,
  listServerApplicationActions,
  SERVER_APPLICATIONS_CHANGED_EVENT,
  type ApplicationAction,
} from '../../../client/src/api/applications';
import { getAuthGeneration } from '../../../client/src/api/client';
import { markDMUnreadFrom } from '../../../client/src/api/dm';
import { markUnreadFrom } from '../../../client/src/api/readState';
import {
  buildMessageActions,
  type MessageActionID,
} from '../../../client/src/components/chat/messageActionRegistry';
import { useChatContext, type ChatMessage } from '../../../client/src/hooks/useChatContext';
import { useConfirm } from '../../../client/src/hooks/useConfirm';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { useChannelStore } from '../../../client/src/stores/channelStore';
import { useDeveloperSettingsStore } from '../../../client/src/stores/developerSettingsStore';
import { useDMStore } from '../../../client/src/stores/dmStore';
import { useReadStateStore } from '../../../client/src/stores/readStateStore';
import { useSavedStore } from '../../../client/src/stores/savedStore';
import { useThreadStore } from '../../../client/src/stores/threadStore';
import { useToastStore } from '../../../client/src/stores/toastStore';
import { copyToClipboard } from '../../../client/src/utils/constants';
import { speakMessage, supportsTextToSpeech } from '../../../client/src/utils/textToSpeech';
import { memberName } from '../people/names';
import '../preferences/speech';
import { ReportSheet } from '../people/ReportSheet';
import type { IconName } from '../ui/Icon';
import { Menu, type MenuItem } from '../ui/Menu';
import { ForwardSheet } from './ForwardSheet';
import { messageLink } from './links';
import { ReactionPicker } from './Pickers';
import { ReminderSheet } from './ReminderSheet';
import { ThreadSheet } from './ThreadSheet';

/** `false` hides an action, a function takes its place. */
export type MessageActions = Partial<
  Record<MessageActionID, false | ((message: ChatMessage) => void)>
>;

export type MessageView = 'menu' | 'react' | 'apps' | 'forward' | 'thread' | 'remind' | 'report';
/** A message with something open for it. `readable`: its words are on the screen. */
export type Acting = { message: ChatMessage; view: MessageView; readable: boolean };

type Props = {
  acting?: Acting;
  setActing: (acting?: Acting) => void;
  onEdit: (message: ChatMessage) => void;
  actions?: MessageActions;
};

const icons: Partial<Record<MessageActionID, IconName>> = {
  reply: 'reply',
  reaction: 'smile',
  forward: 'forward',
  thread: 'thread',
  copy: 'copy',
  'copy-link': 'link',
  save: 'bookmark',
  'mark-unread': 'inbox',
  reminder: 'clock',
  applications: 'apps',
  report: 'flag',
  pin: 'pin',
  edit: 'edit',
  delete: 'trash',
  speak: 'speaker',
  'copy-id': 'hash',
};

export function MessageMenu(props: Props) {
  const { messages } = useChatContext();
  const { acting } = props;
  // It may be edited or deleted while something is open for it.
  const message = acting && messages.find((one) => one.id === acting.message.id);
  return message ? <Open {...props} acting={{ ...acting, message }} /> : null;
}

function Open({ acting, setActing, onEdit, actions = {} }: Props & { acting: Acting }) {
  const { message, view, readable } = acting;
  const chat = useChatContext();
  const { mode, channelId, serverId } = chat;
  const { t } = useTranslation(['chat', 'common', 'saved']);
  const navigation = useNavigation();
  const confirm = useConfirm();
  const userId = useAuthStore((s) => s.user?.id);
  const developerMode = useDeveloperSettingsStore((s) => s.developerMode);
  const isPinned = chat.isMessagePinned(message.id);
  const isSaved = useSavedStore((s) =>
    mode === 'dm' ? !!s.savedDMMessageIds[message.id] : !!s.savedMessageIds[message.id],
  );
  const applicationActions = useApplicationActions(mode === 'channel' ? serverId : undefined);
  const supportsThreads = useCanStartThread();
  const { addToast } = useToastStore.getState();
  const show = (next: MessageView) => setActing({ ...acting, view: next });
  const close = () => setActing(undefined);

  const copy = (text: string, good: string | undefined, bad: string) =>
    void copyToClipboard(text).then(
      () => good && addToast('success', good),
      () => addToast('error', bad),
    );
  const remove = async () => {
    const generation = getAuthGeneration();
    const sure = await confirm({
      message: t('deleteMessageConfirm'),
      confirmLabel: t('deleteMessage'),
      danger: true,
    });
    if (sure && generation === getAuthGeneration()) await chat.deleteMessage(message.id);
  };
  const markUnread = async () => {
    const result =
      mode === 'dm'
        ? await markDMUnreadFrom(channelId, message.id)
        : await markUnreadFrom(serverId!, channelId, message.id);
    const count = result.data?.unread_count;
    if (!result.success || count === undefined) return addToast('error', t('markUnreadFailed'));
    if (mode === 'dm')
      useDMStore.setState((s) => ({
        dmUnreadCounts: { ...s.dmUnreadCounts, [channelId]: count },
      }));
    else
      useReadStateStore.setState((s) => ({
        unreadCounts: { ...s.unreadCounts, [channelId]: count },
      }));
    addToast('success', t('markedUnread'));
  };

  const all = buildMessageActions({
    labels: {
      reply: t('replyMessage'),
      reaction: t('addReaction'),
      forward: t('forwardMessage'),
      thread: t('threadAction'),
      copy: t('copyMessage'),
      speak: t('common:shortcutMessageSpeak'),
      'copy-link': t('copyMessageLink'),
      save: t(isSaved ? 'saved:unsave' : 'saved:save'),
      'mark-unread': t('markUnread'),
      reminder: t('remindMe'),
      applications: t('applicationActions'),
      'applications-empty': t('applicationActionsEmpty'),
      report: t('reportMessage'),
      pin: t(isPinned ? 'unpinMessage' : 'pinMessage'),
      edit: t('editMessage'),
      delete: t('deleteMessage'),
      'copy-id': t('copyId'),
    },
    hasContent: !!message.content && readable,
    isOwner: message.user_id === userId,
    isSaved,
    isPinned,
    canManageMessages: chat.canManageMessages,
    developerMode,
    supportsApplications: mode === 'channel' && !!serverId,
    supportsThreads,
    applicationActions,
    onApplicationAction: (action) => void runApplication(serverId!, channelId, message, action, t),
    onReply: () => chat.setReplyingTo(message),
    onReaction: () => show('react'),
    onForward: () => show('forward'),
    onThread: () => show('thread'),
    onCopy: () => copy(message.content!, undefined, t('common:shortcutCopyFailed')),
    onSpeak: () => {
      if (!speakMessage(memberName(message.author), message.content))
        addToast('error', t('common:shortcutSpeechUnavailable'));
    },
    onCopyLink: () =>
      copy(
        messageLink(
          mode === 'dm'
            ? { kind: 'dm', channelId, messageId: message.id }
            : { kind: 'channel', serverId: serverId!, channelId, messageId: message.id },
        ),
        t('messageLinkCopied'),
        t('messageLinkCopyFailed'),
      ),
    onSaveToggle: () =>
      void useSavedStore.getState().toggle({
        kind: mode === 'dm' ? 'dm' : 'message',
        id: message.id,
      }),
    onMarkUnread: () => void markUnread(),
    onRemind: () => show('remind'),
    onReport: () => show('report'),
    onPinToggle: () => void (isPinned ? chat.unpinMessage : chat.pinMessage)(message.id),
    onEdit: () => onEdit(message),
    onDelete: () => void remove(),
    onCopyID: () => copy(message.id, undefined, t('common:shortcutCopyFailed')),
  });

  // Everyone in a DM may pin, but only the author may delete.
  const refused = mode === 'dm' && message.user_id !== userId ? 'delete' : undefined;
  const items: MenuItem[] = all
    .filter(
      ({ id }) =>
        (id !== 'speak' || supportsTextToSpeech()) && id !== refused && actions[id] !== false,
    )
    .map((action) => {
      const own = actions[action.id];
      return {
        title: action.label,
        icon: icons[action.id],
        danger: action.danger,
        testID: `message-${action.id}`,
        keepOpen: !!action.children,
        onPress: own ? () => own(message) : action.children ? () => show('apps') : action.run,
      };
    });
  const applications = all.find(({ id }) => id === 'applications')?.children ?? [];

  switch (view) {
    case 'react':
      return (
        <ReactionPicker
          onClose={close}
          onPick={(emoji) => void chat.toggleReaction(message.id, emoji)}
        />
      );
    case 'forward':
      return <ForwardSheet message={message} onClose={close} />;
    case 'thread':
      return <ThreadSheet message={message} onClose={close} />;
    case 'remind':
      return <ReminderSheet message={message} onClose={close} />;
    case 'report':
      return (
        <ReportSheet
          target={{
            userId: message.user_id,
            name: memberName(message.author),
            message: {
              kind: mode,
              serverId,
              channelId,
              messageId: message.id,
              content: message.content ?? '',
              encrypted: message.encryption_version === 1,
            },
          }}
          onClose={close}
        />
      );
    case 'apps':
      return (
        <Menu
          open
          onClose={close}
          title={t('applicationActions')}
          items={applications.map((action, index) => ({
            title: action.label,
            disabled: action.disabled,
            testID: `application-${index}`,
            onPress: action.run,
          }))}
        />
      );
    default:
      return (
        <Menu
          open
          onClose={close}
          items={[
            ...items,
            {
              title: memberName(message.author),
              icon: 'person',
              testID: 'message-author',
              onPress: () => navigation.navigate('Profile', { userId: message.user_id, serverId }),
            },
          ]}
        />
      );
  }
}

function useApplicationActions(serverId?: string): ApplicationAction[] {
  const [actions, setActions] = useState<ApplicationAction[]>([]);
  useEffect(() => {
    if (!serverId) return undefined;
    let current = true;
    const refresh = () =>
      void listServerApplicationActions(serverId, () => current).then(
        (result) => current && setActions(result.data?.actions ?? []),
        () => current && setActions([]),
      );
    const changed = (event: Event) => {
      const { serverID } = (event as CustomEvent<{ serverID?: string }>).detail ?? {};
      if (!serverID || serverID === serverId) refresh();
    };
    refresh();
    window.addEventListener(SERVER_APPLICATIONS_CHANGED_EVENT, changed);
    return () => {
      current = false;
      window.removeEventListener(SERVER_APPLICATIONS_CHANGED_EVENT, changed);
    };
  }, [serverId]);
  return actions;
}

/** Threads start in text channels, not inside other threads. */
export function useCanStartThread(): boolean {
  const { mode, serverId, channelId } = useChatContext();
  const tree = useChannelStore((s) => (serverId ? s.categoriesByServer[serverId] : undefined));
  const isThread = useThreadStore((s) => !!s.byID[channelId]);
  if (mode !== 'channel' || !serverId) return false;
  const listed = tree?.flatMap((group) => group.channels).find((one) => one.id === channelId);
  return listed ? listed.type === 'text' : !isThread;
}

type T = (key: string, values?: Record<string, string>) => string;

/** Asks a bot to do something with a message and waits up to twenty seconds for its answer. */
async function runApplication(
  serverId: string,
  channelId: string,
  message: ChatMessage,
  action: ApplicationAction,
  t: T,
) {
  if (!action.id) return;
  const { addToast } = useToastStore.getState();
  const generation = getAuthGeneration();
  const isCurrent = () => generation === getAuthGeneration();
  const started = await invokeMessageApplicationAction(
    serverId,
    channelId,
    message.id,
    action.id,
    isCurrent,
  );
  if (!isCurrent()) return;
  if (!started.data) return addToast('error', t('applicationActionFailed'));
  addToast('info', t('applicationActionQueued', { action: action.label }));
  for (let attempt = 0; attempt < 20; attempt++) {
    await new Promise((resolve) => setTimeout(resolve, 1000));
    const { data } = await getApplicationInvocation(started.data.id, isCurrent);
    if (!isCurrent()) return;
    if (data?.status === 'succeeded')
      return addToast('success', data.result_text?.trim() || t('applicationActionCompleted'));
    if (data?.status === 'expired') return addToast('error', t('applicationActionExpired'));
    if (data?.status === 'failed') return addToast('error', t('applicationActionFailed'));
  }
  addToast('warning', t('applicationActionPending'));
}
