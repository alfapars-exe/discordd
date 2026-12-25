import { useEffect, useMemo, useState } from 'react';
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
import { useHeaderHeight } from '@react-navigation/elements';
import type { NativeStackScreenProps } from '@react-navigation/native-stack';
import { useTranslation } from 'react-i18next';
import { useE2EEStore } from '../../../client/src/stores/e2eeStore';
import { useMessageStore } from '../../../client/src/stores/messageStore';
import { useReadStateStore } from '../../../client/src/stores/readStateStore';
import { useServerStore } from '../../../client/src/stores/serverStore';
import type { Message } from '../../../client/src/types';
import type { Routes } from '../App';
import { useSocket } from '../Session';
import { Avatar } from '../ui/Avatar';
import { ConnectionBanner } from '../ui/ConnectionBanner';
import { radius, space, target, theme } from '../ui/theme';

const none: Message[] = [];
const nobody: string[] = [];

export function ChatScreen({ route }: NativeStackScreenProps<Routes, 'Chat'>) {
  const { serverId, channelId, name } = route.params;
  const { t } = useTranslation(['chat', 'common', 'e2ee']);
  const insets = useSafeAreaInsets();
  const headerHeight = useHeaderHeight();
  const messages = useMessageStore((s) => s.messagesByChannel[channelId]) ?? none;
  const loading = useMessageStore((s) => s.isLoadingByChannel[channelId]);
  const typing = useMessageStore((s) => s.typingUsers[channelId]) ?? nobody;
  const encrypted = useServerStore(
    (s) => s.activeServer?.id === serverId && s.activeServer.e2ee_enabled,
  );
  const keys = useE2EEStore((s) => s.initStatus);
  const newestFirst = useMemo(() => [...messages].reverse(), [messages]);
  const newest = newestFirst[0]?.id;

  // The store drops what it could not decrypt yet once this phone's keys are ready.
  useEffect(() => {
    void useMessageStore.getState().fetchMessages(channelId, serverId);
  }, [channelId, serverId, keys]);
  useEffect(() => {
    if (newest) useReadStateStore.getState().markAsRead(channelId, newest);
  }, [channelId, newest]);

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
          const state = useMessageStore.getState();
          if (state.hasMoreByChannel[channelId]) void state.fetchOlderMessages(channelId, serverId);
        }}
        ListEmptyComponent={
          loading ? (
            <ActivityIndicator color={theme.primary} />
          ) : (
            <Text style={styles.hint}>{t('chat:welcomeChannel', { channel: name })}</Text>
          )
        }
        renderItem={({ item, index }) => (
          <Row message={item} grouped={sameGroup(item, newestFirst[index + 1])} />
        )}
      />
      {typing.length > 0 && (
        <Text style={styles.typing}>
          {typing.length === 1
            ? t('chat:typing', { user: typing[0] })
            : t('chat:typingMultiple', { count: typing.length })}
        </Text>
      )}
      {encrypted && keys === 'error' ? (
        <Text style={styles.hint}>{t('e2ee:initError')}</Text>
      ) : encrypted && keys !== 'ready' ? (
        <ActivityIndicator color={theme.primary} style={styles.hint} />
      ) : (
        <Composer serverId={serverId} channelId={channelId} name={name} />
      )}
    </KeyboardAvoidingView>
  );
}

function Composer({ serverId, channelId, name }: Routes['Chat']) {
  const { t } = useTranslation(['chat', 'common']);
  const { sendTyping } = useSocket();
  const [text, setText] = useState('');
  const [sending, setSending] = useState(false);
  const ready = !!text.trim() && !sending;

  const send = async () => {
    if (!ready) return;
    setSending(true);
    const sent = await useMessageStore
      .getState()
      .sendMessage(channelId, text.trim(), undefined, undefined, serverId)
      .catch(() => false);
    setSending(false);
    // A refusal has already raised a notice; the text stays for another try.
    if (sent) setText('');
  };

  return (
    <View style={styles.composer}>
      <TextInput
        accessibilityLabel={t('chat:messagePlaceholder', { channel: name })}
        placeholder={t('chat:messagePlaceholder', { channel: name })}
        placeholderTextColor={theme.muted}
        editable={!sending}
        multiline
        value={text}
        onChangeText={(value) => {
          setText(value);
          if (value.trim()) sendTyping(channelId);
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
  );
}

/** Messages of one person within five minutes share one header. */
export function sameGroup(message: Message, before: Message | undefined): boolean {
  if (!before || before.user_id !== message.user_id || message.reply_to_id) return false;
  return Date.parse(message.created_at) - Date.parse(before.created_at) < 5 * 60_000;
}

function Row({ message, grouped }: { message: Message; grouped: boolean }) {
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
        <Text selectable={!locked} style={locked ? styles.locked : styles.content}>
          {locked ? t('common:encryptedMessageUnavailable') : message.content}
          {!!message.edited_at && <Text style={styles.time}> {t('chat:edited')}</Text>}
        </Text>
        {message.attachments?.map((file) => (
          <Text key={file.id} style={styles.locked}>
            📎 {file.filename}
          </Text>
        ))}
      </View>
    </View>
  );
}

const styles = StyleSheet.create({
  screen: { flex: 1, backgroundColor: theme.surface },
  messages: { flexGrow: 1, paddingHorizontal: space[4], paddingVertical: space[3] },
  hint: { padding: space[4], color: theme.muted, textAlign: 'center' },
  typing: { paddingHorizontal: space[4], color: theme.muted, fontSize: 12 },
  row: { flexDirection: 'row', gap: space[3] },
  first: { marginTop: space[4] },
  gutter: { width: 40 },
  body: { flex: 1 },
  author: { color: theme.title, fontSize: 16, fontWeight: '700' },
  time: { color: theme.muted, fontSize: 12 },
  content: { color: theme.text, fontSize: 16, lineHeight: 23 },
  locked: { color: theme.muted, fontStyle: 'italic' },
  composer: { flexDirection: 'row', alignItems: 'flex-end', gap: space[2], padding: space[3] },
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
});
