import { useEffect, useState } from 'react';
import { Pressable, ScrollView, StyleSheet, Text, TextInput, View } from 'react-native';
import { useTranslation } from 'react-i18next';
import { useAttachmentRejectionToast } from '../../../client/src/hooks/useAttachmentRejectionToast';
import { useChatContext, type ChatMessage } from '../../../client/src/hooks/useChatContext';
import { getMemberEmojiCatalog } from '../../../client/src/hooks/useEmojiCatalog';
import { useMusicSlashCommand } from '../../../client/src/hooks/useMusicSlashCommand';
import { useNowTick } from '../../../client/src/hooks/useNowTick';
import { useAccessibilityStore } from '../../../client/src/stores/accessibilityStore';
import { useAuthStore } from '../../../client/src/stores/authStore';
import {
  composerKey,
  EMPTY_DRAFT,
  useComposerDraftStore,
} from '../../../client/src/stores/composerDraftStore';
import { useToastStore } from '../../../client/src/stores/toastStore';
import { MAX_FILES, MAX_MESSAGE_LENGTH } from '../../../client/src/utils/constants';
import { formatRelativeFuture } from '../../../client/src/utils/dateFormat';
import {
  convertEmojiShortcodes,
  parseCustomEmojiToken,
  plainPreview,
} from '../../../client/src/utils/expressionTokens';
import { validateFiles } from '../../../client/src/utils/fileValidation';
import { convertMentionTokens } from '../../../client/src/utils/mention';
import { pickFiles, pickPictures, takePicture } from '../client/pick';
import { memberName } from '../people/names';
import { IconButton, Row } from '../ui/controls';
import { Sheet } from '../ui/Sheet';
import { radius, space, target, themed, useTheme } from '../ui/theme';
import { ChosenFiles } from './ChosenFiles';
import { ExpressionPicker } from './Pickers';
import { Suggestions, triggerAt, type Suggestion } from './Suggestions';

type Props = {
  kind: 'channel' | 'dm' | 'group';
  placeholder: string;
  /** The message whose words are being changed, in place of a new one. */
  editing?: ChatMessage;
  onEdited: () => void;
};

/** Writes messages. What is unsent stays here when the page is left. */
export function Composer({ kind, placeholder, editing, onEdited }: Props) {
  const styles = useStyles();
  const theme = useTheme();
  const { t } = useTranslation(['chat', 'common', 'phone']);
  const chat = useChatContext();
  const { canSend, channelId, serverId, replyingTo, selfTimeoutExpiresAt } = chat;
  const reportRejected = useAttachmentRejectionToast();
  const runCommand = useMusicSlashCommand();
  const plain = useAccessibilityStore((s) => s.legacyComposer);
  const accountId = useAuthStore((s) => s.user?.id);
  const key = composerKey(accountId, kind, channelId, serverId);
  const draft = useComposerDraftStore((s) => s.drafts[key] ?? EMPTY_DRAFT);
  const { patch } = useComposerDraftStore.getState();
  const [changed, setChanged] = useState<string>();
  const [saving, setSaving] = useState(false);
  const [cursor, setCursor] = useState(0);
  const [open, setOpen] = useState<'files' | 'expressions'>();

  useEffect(() => setChanged(editing?.content ?? undefined), [editing]);

  const text = editing ? changed ?? editing.content ?? '' : draft.content;
  const busy = saving || !!draft.sending;
  const timedOut = !!selfTimeoutExpiresAt;
  // Without the right to write, the music commands of a channel still work.
  const allowed = canSend || (kind === 'channel' && !timedOut && text.trim().startsWith('/'));
  const ready =
    !busy &&
    text.length <= MAX_MESSAGE_LENGTH &&
    (editing ? !!text.trim() : allowed && (!!text.trim() || draft.files.length > 0));
  const trigger = plain ? null : triggerAt(text.slice(0, cursor), kind === 'channel');

  const setText = (value: string) => {
    if (editing) return setChanged(value);
    patch(key, { content: value });
    if (value.trim() && canSend) chat.sendTyping();
  };
  const tokens = (value: string) =>
    convertEmojiShortcodes(
      convertMentionTokens(value.trim(), draft.mentions),
      draft.emojis,
      getMemberEmojiCatalog(),
      serverId,
    );
  const insert = (value: string, from = cursor) => {
    const next = text.slice(0, from) + value + text.slice(cursor);
    if (next.length > MAX_MESSAGE_LENGTH) return;
    setText(next);
    setCursor(from + value.length);
  };
  const suggest = (chosen: Suggestion) => {
    if (!trigger) return;
    if (chosen.type === 'emoji') {
      patch(key, { emojis: [...draft.emojis, chosen.emoji] });
      insert(`:${chosen.emoji.name}: `, trigger.start);
    } else {
      patch(key, { mentions: [...draft.mentions, chosen.mention] });
      insert(`@${chosen.mention.name} `, trigger.start);
    }
  };
  const addEmoji = (value: string) => {
    const emoji = parseCustomEmojiToken(value);
    if (emoji) patch(key, { emojis: [...draft.emojis, emoji] });
    insert(emoji ? `:${emoji.name}:` : value);
  };

  const saveEdit = async () => {
    setSaving(true);
    const saved =
      text === editing!.content ||
      (await chat.editMessage(editing!.id, tokens(text)).catch(() => false));
    setSaving(false);
    if (saved) onEdited();
  };
  const send = async () => {
    if (!ready) return;
    if (editing) return saveEdit();
    const store = useComposerDraftStore.getState();
    const ticket = store.beginSend(key);
    if (!ticket) return;
    let sent = false;
    let as: 'message' | 'command' = 'message';
    try {
      const command = kind !== 'group' && (await runCommand(text.trim()));
      if (command && command.handled) {
        as = 'command';
        sent = command.outcome === 'success';
      } else if (canSend && useComposerDraftStore.getState().generation === store.generation) {
        sent = await chat.sendMessage(tokens(text), draft.files, replyingTo?.id);
      }
    } catch {
      // A refusal has already raised a notice; the text stays for another try.
    } finally {
      store.finishSend(key, ticket, sent, as);
    }
  };
  /** A GIF or a sticker goes out by itself and leaves the draft alone. */
  const sendAlone = async (value: string) => {
    const store = useComposerDraftStore.getState();
    const ticket = canSend && store.beginSend(key);
    if (!ticket) return;
    await chat.sendMessage(value, [], undefined).catch(() => false);
    store.finishSend(key, ticket, false);
  };

  const add = async (pick: () => Promise<File[]>) => {
    setOpen(undefined);
    const { addToast } = useToastStore.getState();
    try {
      const { valid, rejected } = validateFiles(await pick());
      reportRejected(rejected);
      const now = useComposerDraftStore.getState().drafts[key]?.files ?? [];
      if (now.length + valid.length > MAX_FILES)
        addToast('warning', t('chat:tooManyFiles', { max: MAX_FILES }));
      if (valid.length) patch(key, { files: [...now, ...valid].slice(0, MAX_FILES) });
    } catch {
      addToast('error', t('common:somethingWentWrong'));
    }
  };

  const hint = timedOut
    ? t('chat:timedOutPlaceholder')
    : !canSend
    ? t(kind === 'channel' ? 'chat:noSendPermissionSlashHint' : 'chat:noSendPermission')
    : placeholder;
  const left = MAX_MESSAGE_LENGTH - text.length;

  return (
    <View style={styles.box}>
      {timedOut && <TimedOut until={selfTimeoutExpiresAt} />}
      {trigger && <Suggestions trigger={trigger} serverId={serverId} onPick={suggest} />}
      {editing ? (
        <Above
          title={t('chat:editMessage')}
          text={plainPreview(editing.content)}
          label={t('common:cancel')}
          onClose={onEdited}
          testID="cancel-edit"
        />
      ) : (
        replyingTo && (
          <Above
            title={t('chat:replyingTo', { user: memberName(replyingTo.author) })}
            text={plainPreview(replyingTo.content) || t('chat:noContent')}
            label={t('common:cancel')}
            onClose={() => chat.setReplyingTo(null)}
            testID="cancel-reply"
          />
        )
      )}
      {!editing && draft.files.length > 0 && (
        <ChosenFiles
          files={draft.files}
          disabled={busy}
          onRemove={(file) => patch(key, { files: draft.files.filter((other) => other !== file) })}
        />
      )}
      <View style={styles.line}>
        {!editing && (
          <IconButton
            icon="attach"
            label={t('chat:attachFile')}
            disabled={!canSend || busy}
            onPress={() => setOpen('files')}
            testID="attach"
          />
        )}
        <TextInput
          accessibilityLabel={hint}
          placeholder={hint}
          placeholderTextColor={theme.muted}
          editable={!busy && !timedOut && (canSend || kind === 'channel' || !!editing)}
          multiline
          maxLength={MAX_MESSAGE_LENGTH}
          value={text}
          onChangeText={(value) => {
            // The cursor follows what was typed until the system reports it.
            setCursor(Math.max(0, cursor + value.length - text.length));
            setText(value);
          }}
          onSelectionChange={({ nativeEvent }) => setCursor(nativeEvent.selection.end)}
          style={styles.input}
          testID="composer"
        />
        <IconButton
          icon="smile"
          label={t('chat:emoji')}
          disabled={busy || (!canSend && !editing)}
          onPress={() => setOpen('expressions')}
          testID="open-expressions"
        />
        <Pressable
          accessibilityRole="button"
          accessibilityState={{ disabled: !ready, busy }}
          disabled={!ready}
          onPress={() => void send()}
          style={[styles.send, !ready && styles.disabled]}
          testID="send"
        >
          <Text style={styles.sendText}>{t(editing ? 'chat:editSave' : 'common:send')}</Text>
        </Pressable>
      </View>
      {left <= 100 && (
        <Text style={[styles.note, styles.count]} testID="characters-left">
          {text.length} / {MAX_MESSAGE_LENGTH}
        </Text>
      )}
      <Sheet
        open={open === 'files'}
        onClose={() => setOpen(undefined)}
        title={t('chat:attachFile')}
      >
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
          testID="attach-camera"
        />
        <Row
          icon="attach"
          title={t('phone:chat.files')}
          onPress={() => void add(pickFiles)}
          testID="attach-files"
        />
      </Sheet>
      {open === 'expressions' && (
        <ExpressionPicker
          textOnly={!!editing}
          onEmoji={addEmoji}
          onSend={(value) => void sendAlone(value)}
          onClose={() => setOpen(undefined)}
        />
      )}
    </View>
  );
}

function Above({
  title,
  text,
  label,
  onClose,
  testID,
}: {
  title: string;
  text: string;
  label: string;
  onClose: () => void;
  testID: string;
}) {
  const styles = useStyles();
  return (
    <View style={styles.above}>
      <View style={styles.grow}>
        <Text style={styles.title}>{title}</Text>
        <Text numberOfLines={1} style={styles.note}>
          {text}
        </Text>
      </View>
      <IconButton icon="close" label={label} onPress={onClose} testID={testID} />
    </View>
  );
}

function TimedOut({ until }: { until: string }) {
  const styles = useStyles();
  const { t, i18n } = useTranslation('common');
  useNowTick(30_000);
  return (
    <ScrollView horizontal style={styles.timeout} testID="timed-out">
      <Text style={styles.title}>
        {t('youAreTimedOut')} ·{' '}
        {t('timeoutExpiresIn', { rel: formatRelativeFuture(until, i18n.language) })}
      </Text>
    </ScrollView>
  );
}

const useStyles = themed((theme) => ({
  box: { borderTopWidth: StyleSheet.hairlineWidth, borderColor: theme.border },
  line: { flexDirection: 'row', alignItems: 'flex-end', gap: space[1], padding: space[2] },
  above: {
    flexDirection: 'row',
    alignItems: 'center',
    paddingLeft: space[4],
    backgroundColor: theme.field,
  },
  grow: { flex: 1 },
  title: { color: theme.title, fontSize: 13, fontWeight: '700' },
  note: { color: theme.muted, fontSize: 13 },
  count: { paddingRight: space[4], paddingBottom: space[1], textAlign: 'right' },
  timeout: { flexGrow: 0, padding: space[3], backgroundColor: theme.field },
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
