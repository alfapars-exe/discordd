import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import {
  ActivityIndicator,
  FlatList,
  KeyboardAvoidingView,
  Platform,
  Pressable,
  Text,
  View,
} from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { useIsFocused } from '@react-navigation/native';
import { useHeaderHeight } from '@react-navigation/elements';
import { useTranslation } from 'react-i18next';
import { useChatContext, type ChatMessage } from '../../../client/src/hooks/useChatContext';
import { useE2EEStore } from '../../../client/src/stores/e2eeStore';
import { useNewestBeingRead } from '../../../client/src/hooks/useNewestBeingRead';
import { useSavedStore } from '../../../client/src/stores/savedStore';
import { ConnectionBanner } from '../ui/ConnectionBanner';
import { Icon } from '../ui/Icon';
import { space, target, themed, useTheme } from '../ui/theme';
import { Composer } from './Composer';
import { useLook } from './look';
import { MessageMenu, type Acting, type MessageActions } from './MessageMenu';
import { MessageRow, sameGroup } from './MessageRow';
import { useAppActive } from './useAppActive';

type Unreachable = { index: number; averageItemLength: number };

type Props = {
  /** Messages here are end-to-end encrypted, so writing waits for this phone's keys. */
  encrypted: boolean;
  /** Shown while there is nothing to read yet. */
  welcome: string;
  placeholder: string;
  /** Hides or replaces actions on a message. */
  actions?: MessageActions;
  /** Shown in place of the composer. */
  notice?: ReactNode;
  /** A group chat keeps its own drafts and spam decisions, though its context is that of a DM. */
  kind?: 'channel' | 'dm' | 'group';
  /** How many messages were unread when the page was opened; a line is drawn above them. */
  unread?: number;
  /** The newest message is on the screen of an open app. Called once for each. */
  onRead?: (messageId: string) => void;
};

/** A chat of any kind; the provider around it (channel or DM) says which. */
export function Conversation({
  encrypted,
  welcome,
  placeholder,
  actions,
  notice,
  unread = 0,
  onRead,
  ...rest
}: Props) {
  const styles = useStyles();
  const theme = useTheme();
  const { still } = useLook();
  const { t } = useTranslation(['chat', 'e2ee', 'saved', 'phone']);
  const insets = useSafeAreaInsets();
  const headerHeight = useHeaderHeight();
  const chat = useChatContext();
  const { messages, isLoading, hasMoreAfter, typingUsers, fetchMessages } = chat;
  const { scrollToMessageId, setScrollToMessageId } = chat;
  const kind = rest.kind ?? chat.mode;
  const keys = useE2EEStore((s) => s.initStatus);
  const newestFirst = useMemo(() => [...messages].reverse(), [messages]);
  const list = useRef<FlatList<ChatMessage>>(null);
  const [acting, setActing] = useState<Acting>();
  const [editing, setEditing] = useState<ChatMessage>();
  const [highlighted, setHighlighted] = useState<string>();
  // Opened at an older message, the end is not in sight yet.
  const [atEnd, setAtEnd] = useState(!scrollToMessageId);
  const newest = messages.at(-1)?.id;
  const firstUnread = useFirstUnread(messages, unread);

  // The store drops what it could not decrypt yet once this phone's keys are ready,
  // and leaves a window alone that a jump has loaded.
  useEffect(() => {
    void fetchMessages();
  }, [fetchMessages, keys]);
  useEffect(() => void useSavedStore.getState().ensureIds(), []);

  // Read is what was really on the screen: the last message, in front, with the app open.
  const focused = useIsFocused();
  const active = useAppActive();
  const seen = atEnd && !hasMoreAfter && focused && active;
  useNewestBeingRead(chat.mode === 'channel' ? chat.channelId : undefined, seen);
  const told = useRef<string>(undefined);
  useEffect(() => {
    if (!newest || !seen) return;
    if (told.current === newest) return;
    told.current = newest;
    onRead?.(newest);
  }, [newest, seen, onRead]);

  // A message asked for from a link, a search or a reply.
  useEffect(() => {
    // Another page of the same channel may lie under this one.
    if (!scrollToMessageId || isLoading || !focused) return undefined;
    const index = newestFirst.findIndex((message) => message.id === scrollToMessageId);
    setScrollToMessageId(null);
    if (index < 0) return undefined;
    setHighlighted(scrollToMessageId);
    list.current?.scrollToIndex({ index, viewPosition: 0.5, animated: !still });
    return undefined;
  }, [scrollToMessageId, isLoading, focused, newestFirst, setScrollToMessageId, still]);
  useEffect(() => {
    if (!highlighted) return undefined;
    const timer = setTimeout(() => setHighlighted(undefined), 2500);
    return () => clearTimeout(timer);
  }, [highlighted]);

  const [onViewableItemsChanged] = useState(
    () => (seen: { viewableItems: { index: number | null }[] }) =>
      setAtEnd(seen.viewableItems.some((item) => item.index === 0)),
  );
  const open = useCallback((next: Acting) => setActing(next), []);
  const finishEdit = useCallback(() => setEditing(undefined), []);
  const present = async () => {
    if (hasMoreAfter) await chat.jumpToPresent();
    list.current?.scrollToOffset({ offset: 0, animated: !still });
  };

  return (
    <KeyboardAvoidingView
      style={styles.screen}
      behavior={Platform.OS === 'ios' ? 'padding' : 'height'}
      // The strip below the message field goes under the keyboard.
      keyboardVerticalOffset={headerHeight - insets.bottom}
    >
      <ConnectionBanner />
      <View style={styles.list}>
        <FlatList
          ref={list}
          inverted={newestFirst.length > 0}
          data={newestFirst}
          extraData={[highlighted, firstUnread]}
          keyExtractor={(message) => message.id}
          contentContainerStyle={styles.messages}
          keyboardShouldPersistTaps="handled"
          // What arrives below does not move what is being read above.
          maintainVisibleContentPosition={
            atEnd && !hasMoreAfter ? undefined : { minIndexForVisible: 0 }
          }
          onViewableItemsChanged={onViewableItemsChanged}
          onScrollToIndexFailed={({ index, averageItemLength }: Unreachable) => {
            // Not drawn yet: go near it, then to it.
            list.current?.scrollToOffset({ offset: index * averageItemLength, animated: false });
            setTimeout(
              () => list.current?.scrollToIndex({ index, viewPosition: 0.5, animated: false }),
              100,
            );
          }}
          onEndReached={() => {
            if (chat.hasMore) void chat.fetchOlderMessages();
          }}
          onStartReached={() => {
            if (hasMoreAfter) void chat.fetchNewerMessages();
          }}
          ListFooterComponent={
            chat.isLoadingMore ? <ActivityIndicator color={theme.primary} /> : null
          }
          ListEmptyComponent={
            isLoading ? (
              <ActivityIndicator color={theme.primary} />
            ) : (
              <Text style={styles.hint}>{welcome}</Text>
            )
          }
          renderItem={({ item, index }) => (
            <>
              {item.id === firstUnread && (
                <View accessibilityRole="header" style={styles.unread} testID="unread-line">
                  <View style={styles.rule} />
                  <Text style={styles.unreadText}>{t('phone:chat.newMessages')}</Text>
                  <View style={styles.rule} />
                </View>
              )}
              <MessageRow
                message={item}
                grouped={item.id !== firstUnread && sameGroup(item, newestFirst[index + 1])}
                highlighted={item.id === highlighted}
                kind={kind}
                open={open}
              />
            </>
          )}
        />
        {(hasMoreAfter || !atEnd) && newestFirst.length > 0 && (
          <Pressable
            accessibilityRole="button"
            onPress={() => void present()}
            style={styles.present}
            testID="jump-to-present"
          >
            <Icon name="down" size={18} color={theme.onPrimary} />
            <Text style={styles.presentText}>{t('saved:jumpToPresent')}</Text>
          </Pressable>
        )}
      </View>
      {typingUsers.length > 0 && (
        <Text accessibilityLiveRegion="polite" style={styles.typing}>
          {typingUsers.length === 1
            ? t('chat:typing', { user: typingUsers[0] })
            : t('chat:typingMultiple', { count: typingUsers.length })}
        </Text>
      )}
      {notice ? (
        notice
      ) : encrypted && keys === 'error' ? (
        <Text style={styles.hint}>{t('e2ee:initError')}</Text>
      ) : encrypted && keys !== 'ready' ? (
        <ActivityIndicator color={theme.primary} style={styles.hint} />
      ) : (
        <Composer kind={kind} placeholder={placeholder} editing={editing} onEdited={finishEdit} />
      )}
      {/* Not padding of the page, which on an iPhone is the keyboard's. */}
      <View style={{ height: insets.bottom }} testID="below-composer" />
      <MessageMenu acting={acting} setActing={setActing} onEdit={setEditing} actions={actions} />
    </KeyboardAvoidingView>
  );
}

/** Fixed once the messages are there, so the line stays while new ones arrive. */
function useFirstUnread(messages: ChatMessage[], unread: number): string | undefined {
  const [first, setFirst] = useState<string>();
  const [decided, setDecided] = useState(false);
  if (!decided && messages.length) {
    setDecided(true);
    if (unread > 0) setFirst(messages[Math.max(0, messages.length - unread)]!.id);
  }
  return first;
}

const useStyles = themed((theme) => ({
  screen: { flex: 1, backgroundColor: theme.surface },
  list: { flex: 1 },
  messages: { flexGrow: 1, paddingVertical: space[3] },
  hint: { padding: space[4], color: theme.muted, textAlign: 'center' },
  typing: { paddingHorizontal: space[4], color: theme.muted, fontSize: 12 },
  unread: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: space[2],
    paddingHorizontal: space[4],
    paddingTop: space[3],
  },
  rule: { flex: 1, height: 1, backgroundColor: theme.danger },
  unreadText: { color: theme.danger, fontSize: 12, fontWeight: '700' },
  present: {
    position: 'absolute',
    bottom: space[2],
    alignSelf: 'center',
    minHeight: target.touch,
    flexDirection: 'row',
    alignItems: 'center',
    gap: space[2],
    paddingHorizontal: space[4],
    borderRadius: target.touch / 2,
    backgroundColor: theme.primary,
  },
  presentText: { color: theme.onPrimary, fontWeight: '700' },
}));
