import { useEffect, useMemo, useState, type ReactNode } from 'react';
import {
  ActivityIndicator,
  FlatList,
  KeyboardAvoidingView,
  Platform,
  Pressable,
  StyleSheet,
  Text,
  TextInput,
  View,
} from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { useIsFocused } from '@react-navigation/native';
import { useHeaderHeight } from '@react-navigation/elements';
import { useTranslation } from 'react-i18next';
import type { MessageActionID } from '../../../client/src/components/chat/messageActionRegistry';
import { useChatContext, type ChatMessage } from '../../../client/src/hooks/useChatContext';
import { useAttachmentRejectionToast } from '../../../client/src/hooks/useAttachmentRejectionToast';
import { useE2EEStore } from '../../../client/src/stores/e2eeStore';
import { useToastStore } from '../../../client/src/stores/toastStore';
import { MAX_FILES } from '../../../client/src/utils/constants';
import { validateFiles } from '../../../client/src/utils/fileValidation';
import { pickFiles, pickPictures, takePicture } from '../client/pick';
import { Avatar } from '../ui/Avatar';
import { ConnectionBanner } from '../ui/ConnectionBanner';
import { IconButton, Row } from '../ui/controls';
import { Sheet } from '../ui/Sheet';
import { radius, space, target, themed, useTheme } from '../ui/theme';
import { Attachments, readableSize } from './Attachments';

type Props = {
  /** Messages here are end-to-end encrypted, so writing waits for this phone's keys. */
  encrypted: boolean;
  /** Shown while there is nothing to read yet. */
  welcome: string;
  placeholder: string;
  /** Changes the menu of a message: `false` hides an action, a function takes its place. */
  actions?: Partial<Record<MessageActionID, false | ((message: ChatMessage) => void)>>;
  /** Shown in place of the composer. */
  notice?: ReactNode;
  /** A group chat keeps its own drafts and spam decisions, though its context is that of a DM. */
  kind?: 'channel' | 'dm' | 'group';
  /** How many messages were unread when the page was opened. */
  unread?: number;
  /** The newest message is on the screen. Called once for each. */
  onRead?: (messageId: string) => void;
};

/** A chat of any kind; the provider around it (channel or DM) says which. */
export function Conversation({ encrypted, welcome, placeholder, notice, onRead }: Props) {
  const styles = useStyles();
  const theme = useTheme();
  const { t } = useTranslation(['chat', 'common', 'e2ee']);
  const insets = useSafeAreaInsets();
  const headerHeight = useHeaderHeight();
  const { messages, isLoading, hasMore, typingUsers, fetchMessages, fetchOlderMessages } =
    useChatContext();
  const keys = useE2EEStore((s) => s.initStatus);
  const newestFirst = useMemo(() => [...messages].reverse(), [messages]);

  // The store drops what it could not decrypt yet once this phone's keys are ready.
  useEffect(() => {
    void fetchMessages();
  }, [fetchMessages, keys]);

  const focused = useIsFocused();
  const newest = messages.at(-1)?.id;
  useEffect(() => {
    if (focused && newest) onRead?.(newest);
  }, [focused, newest, onRead]);

  return (
    <KeyboardAvoidingView
      style={[styles.screen, { paddingBottom: insets.bottom }]}
      behavior={Platform.OS === 'ios' ? 'padding' : 'height'}
      keyboardVerticalOffset={headerHeight}
    >
      <ConnectionBanner />
      <FlatList
        inverted={newestFirst.length > 0}
        data={newestFirst}
        keyExtractor={(message) => message.id}
        contentContainerStyle={styles.messages}
        onEndReached={() => {
          if (hasMore) void fetchOlderMessages();
        }}
        ListEmptyComponent={
          isLoading ? (
            <ActivityIndicator color={theme.primary} />
          ) : (
            <Text style={styles.hint}>{welcome}</Text>
          )
        }
        renderItem={({ item, index }) => (
          <MessageRow message={item} grouped={sameGroup(item, newestFirst[index + 1])} />
        )}
      />
      {typingUsers.length > 0 && (
        <Text style={styles.typing}>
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
        <Composer placeholder={placeholder} />
      )}
    </KeyboardAvoidingView>
  );
}

function Composer({ placeholder }: { placeholder: string }) {
  const styles = useStyles();
  const theme = useTheme();
  const { t } = useTranslation(['chat', 'common', 'phone']);
  const { canSend, sendMessage, sendTyping } = useChatContext();
  const reportRejected = useAttachmentRejectionToast();
  const [text, setText] = useState('');
  const [files, setFiles] = useState<File[]>([]);
  const [choosing, setChoosing] = useState(false);
  const [sending, setSending] = useState(false);
  const ready = (!!text.trim() || files.length > 0) && canSend && !sending;

  const send = async () => {
    if (!ready) return;
    setSending(true);
    const sent = await sendMessage(text.trim(), files).catch(() => false);
    setSending(false);
    // A refusal has already raised a notice; the text stays for another try.
    if (!sent) return;
    setText('');
    setFiles([]);
  };

  const add = async (pick: () => Promise<File[]>) => {
    setChoosing(false);
    const { addToast } = useToastStore.getState();
    try {
      const { valid, rejected } = validateFiles(await pick());
      reportRejected(rejected);
      if (files.length + valid.length > MAX_FILES) {
        addToast('warning', t('chat:tooManyFiles', { max: MAX_FILES }));
      }
      setFiles((now) => [...now, ...valid].slice(0, MAX_FILES));
    } catch {
      addToast('error', t('common:somethingWentWrong'));
    }
  };

  return (
    <>
      {files.map((file, index) => (
        <View key={index} style={styles.chosen}>
          <Text numberOfLines={1} style={styles.body}>
            {file.name} · {readableSize(file.size)}
          </Text>
          <IconButton
            icon="close"
            label={`${t('common:remove')} ${file.name}`}
            disabled={sending}
            onPress={() => setFiles((now) => now.filter((other) => other !== file))}
          />
        </View>
      ))}
      <View style={styles.composer}>
        <IconButton
          icon="attach"
          label={t('chat:attachFile')}
          disabled={!canSend || sending}
          onPress={() => setChoosing(true)}
          testID="attach"
        />
        <TextInput
          accessibilityLabel={placeholder}
          placeholder={placeholder}
          placeholderTextColor={theme.muted}
          editable={canSend && !sending}
          multiline
          value={text}
          onChangeText={(value) => {
            setText(value);
            if (value.trim()) sendTyping();
          }}
          style={styles.input}
          testID="composer"
        />
        <Pressable
          accessibilityRole="button"
          accessibilityState={{ disabled: !ready }}
          disabled={!ready}
          onPress={() => void send()}
          style={[styles.send, !ready && styles.disabled]}
          testID="send"
        >
          <Text style={styles.sendText}>{t('common:send')}</Text>
        </Pressable>
      </View>
      <Sheet open={choosing} onClose={() => setChoosing(false)} title={t('chat:attachFile')}>
        <Row
          icon="screen"
          title={t('phone:chat.photos')}
          onPress={() => void add(() => pickPictures(MAX_FILES, 'mixed'))}
          testID="attach-photos"
        />
        <Row
          icon="camera"
          title={t('phone:chat.takePhoto')}
          onPress={() => void add(takePicture)}
        />
        <Row
          icon="attach"
          title={t('phone:chat.files')}
          onPress={() => void add(pickFiles)}
          testID="attach-files"
        />
      </Sheet>
    </>
  );
}

/** Messages of one person within five minutes share one header. */
export function sameGroup(message: ChatMessage, before: ChatMessage | undefined): boolean {
  if (!before || before.user_id !== message.user_id || message.reply_to_id) return false;
  return Date.parse(message.created_at) - Date.parse(before.created_at) < 5 * 60_000;
}

function MessageRow({ message, grouped }: { message: ChatMessage; grouped: boolean }) {
  const styles = useStyles();
  const { t, i18n } = useTranslation(['chat', 'common']);
  const author = message.author.display_name || message.author.username;
  const locked = message.encryption_version === 1 && message.content === null;
  return (
    <View style={[styles.row, !grouped && styles.first]}>
      {grouped ? (
        <View style={styles.gutter} />
      ) : (
        <Avatar name={author} url={message.author.avatar_url} size={40} />
      )}
      <View style={styles.body}>
        {!grouped && (
          <Text style={styles.time}>
            <Text style={styles.author}>{author}</Text>
            {'  '}
            {new Date(message.created_at).toLocaleString(i18n.language, {
              day: 'numeric',
              month: 'short',
              hour: '2-digit',
              minute: '2-digit',
            })}
          </Text>
        )}
        {(locked || !!message.content || !!message.edited_at) && (
          <Text selectable={!locked} style={locked ? styles.locked : styles.content}>
            {locked ? t('common:encryptedMessageUnavailable') : message.content}
            {!!message.edited_at && <Text style={styles.time}> {t('chat:edited')}</Text>}
          </Text>
        )}
        <Attachments message={message} />
      </View>
    </View>
  );
}

const useStyles = themed((theme) => ({
  screen: { flex: 1, backgroundColor: theme.surface },
  messages: { flexGrow: 1, paddingHorizontal: space[4], paddingVertical: space[3] },
  hint: { padding: space[4], color: theme.muted, textAlign: 'center' },
  typing: { paddingHorizontal: space[4], color: theme.muted, fontSize: 12 },
  row: { flexDirection: 'row', gap: space[3] },
  first: { marginTop: space[4] },
  gutter: { width: 40 },
  body: { flex: 1, color: theme.text },
  author: { color: theme.title, fontSize: 16, fontWeight: '700' },
  time: { color: theme.muted, fontSize: 12 },
  content: { color: theme.text, fontSize: 16, lineHeight: 23 },
  locked: { color: theme.muted, fontStyle: 'italic' },
  composer: { flexDirection: 'row', alignItems: 'flex-end', gap: space[2], padding: space[3] },
  chosen: {
    flexDirection: 'row',
    alignItems: 'center',
    paddingLeft: space[4],
    borderTopWidth: StyleSheet.hairlineWidth,
    borderColor: theme.border,
  },
  input: {
    flex: 1,
    minHeight: target.touch,
    maxHeight: 140,
    paddingHorizontal: space[3],
    paddingVertical: 10,
    borderRadius: radius.field,
    backgroundColor: theme.field,
    color: theme.title,
    fontSize: 16,
  },
  send: {
    minHeight: target.touch,
    justifyContent: 'center',
    paddingHorizontal: space[4],
    borderRadius: radius.control,
    backgroundColor: theme.primary,
  },
  disabled: { opacity: 0.5 },
  sendText: { color: theme.onPrimary, fontWeight: '700' },
}));
