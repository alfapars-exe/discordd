import { Fragment, memo } from 'react';
import { Pressable, Text, View } from 'react-native';
import { useNavigation } from '@react-navigation/native';
import { useTranslation } from 'react-i18next';
import { useChatContext, type ChatMessage } from '../../../client/src/hooks/useChatContext';
import { useIgnoredMessageVisibility } from '../../../client/src/hooks/useIgnoredMessage';
import { useSpamVisibility } from '../../../client/src/hooks/useSpamVisibility';
import { useUserBadges } from '../../../client/src/hooks/useUserBadges';
import { useUserCosmetics } from '../../../client/src/hooks/useUserCosmetics';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { useE2EEStore } from '../../../client/src/stores/e2eeStore';
import { useThreadStore } from '../../../client/src/stores/threadStore';
import { formatMessageTime } from '../../../client/src/utils/dateFormat';
import { plainPreview } from '../../../client/src/utils/expressionTokens';
import { collectExpressionMedia } from '../../../client/src/utils/expressionMedia';
import {
  getHighestRoleColor,
  getMessagePreviewUrls,
  getRoleType,
} from '../../../client/src/utils/messagePatterns';
import { FramedAvatar, StyledName } from '../account/cosmetics/art';
import { Preview } from '../inbox/Preview';
import { BadgePill } from '../people/Badges';
import { memberName } from '../people/names';
import { Icon } from '../ui/Icon';
import { space, target, themed, useTheme } from '../ui/theme';
import { Attachments, Preparing, describe, isVisual, type Shown } from './Attachments';
import { LinkCard } from './Cards';
import { useLook } from './look';
import { MediaGate } from './MediaGate';
import { useCanStartThread, type Acting } from './MessageMenu';
import { MessageText } from './MessageText';
import { Notice } from './Notice';
import { Reactions } from './Reactions';
import { openThread } from './openThread';

type Props = {
  message: ChatMessage;
  /** Follows a message of the same person, so it shows no name again. */
  grouped: boolean;
  highlighted: boolean;
  kind: 'channel' | 'dm' | 'group';
  open: (acting: Acting) => void;
};

/** Messages of one person within five minutes share one header. */
export function sameGroup(message: ChatMessage, before: ChatMessage | undefined): boolean {
  if (!before || before.user_id !== message.user_id || message.reply_to_id) return false;
  if ((before.application_id ?? null) !== (message.application_id ?? null)) return false;
  return Date.parse(message.created_at) - Date.parse(before.created_at) < 5 * 60_000;
}

export const MessageRow = memo(function Row(props: Props) {
  const { message, grouped, highlighted, kind, open } = props;
  const styles = useStyles();
  const look = useLook();
  const { t } = useTranslation(['chat', 'common', 'e2ee']);
  const { mode, channelId, members, isMessagePinned } = useChatContext();
  const userId = useAuthStore((s) => s.user?.id);
  const spam = useSpamVisibility(message, { kind, channelId });
  const ignored = useIgnoredMessageVisibility(message, `${mode}:${channelId}`);
  const unreadable = useE2EEStore((s) =>
    s.decryptionErrors.some((error) => error.messageId === message.id),
  );
  const outdated = message.decryption_error === 'version_unavailable';
  const locked = outdated || (message.encryption_version === 1 && message.content === null);
  const hidden = spam.hidden || spam.pending || ignored.hidden;
  const readable = !hidden && !unreadable && !locked;
  const me = members.find((one) => one.id === userId);
  const mentioned =
    !!userId &&
    message.user_id !== userId &&
    (message.mentions?.includes(userId) ||
      me?.roles.some((role) => message.role_mentions?.includes(role.id)));

  const act = (view: Acting['view']) => open({ message, view, readable });
  const menu = () => act('menu');
  /** The long press for those who cannot do one. */
  const spoken = {
    accessibilityActions: [{ name: 'longpress', label: t('longPressForActions') }],
    onAccessibilityAction: menu,
  };
  const official = !!message.author.is_bot && look.officialMessageStyle !== 'default';
  const compact = look.messageStyle === 'compact';
  const beside = compact ? null : grouped ? (
    <View style={styles.gutter} />
  ) : (
    <Picture message={message} />
  );

  return (
    <Pressable
      accessible={false}
      onLongPress={menu}
      style={[
        styles.row,
        { paddingVertical: look.gap },
        !grouped && { marginTop: look.messageGroupGapPx },
        official && styles.official,
        official && look.officialMessageStyle === 'prominent' && styles.prominent,
        mentioned && styles.mentioned,
        highlighted && styles.highlighted,
      ]}
      testID={`message-row-${message.id}`}
    >
      {beside}
      <View style={styles.body} testID={mentioned ? 'mentions-me' : undefined}>
        {message.reply_to_id && <Reply message={message} />}
        {!grouped && <Header message={message} spoken={spoken} />}
        {isMessagePinned(message.id) && (
          <View style={styles.line} testID="pinned-mark">
            <Icon name="pin" size={13} />
            <Text style={styles.note}>{t('pinnedMessages')}</Text>
          </View>
        )}
        {unreadable && !outdated ? (
          <Text {...spoken} style={styles.locked}>
            {t('e2ee:decryptionError')}
          </Text>
        ) : spam.pending ? (
          <Notice
            text={t('spamFilterPending')}
            button={spam.pendingError && t('spamRetry')}
            onPress={() => void spam.retryRelationship()}
          />
        ) : spam.hidden ? (
          <Notice
            text={t('spamHidden')}
            detail={
              spam.syncError
                ? t('spamSyncFailed')
                : spam.reasons.map((reason) => t(`spamReason.${reason}`)).join(' · ')
            }
            button={t(spam.syncError ? 'spamRetry' : 'spamRestore')}
            onPress={() => void (spam.syncError ? spam.retry() : spam.restore())}
          />
        ) : ignored.hidden ? (
          <Notice
            text={t('ignoredMessage')}
            button={t('showIgnoredMessage')}
            onPress={ignored.reveal}
          />
        ) : locked ? (
          <Text {...spoken} style={styles.locked}>
            {t(
              outdated
                ? 'common:encryptedMessageVersionUnavailable'
                : 'common:encryptedMessageUnavailable',
            )}
          </Text>
        ) : null}
        {!hidden && <Contents message={message} kind={kind} readable={readable} act={act} />}
      </View>
    </Pressable>
  );
});

function Contents({
  message,
  kind,
  readable,
  act,
}: {
  message: ChatMessage;
  kind: Props['kind'];
  readable: boolean;
  act: (view: Acting['view']) => void;
}) {
  const styles = useStyles();
  const { t } = useTranslation('chat');
  const { channelId } = useChatContext();
  const text = readable ? message.content ?? '' : '';
  const expressions = collectExpressionMedia(text);
  const menu = () => act('menu');
  const words = (pictures: boolean) =>
    (!!text || !!message.edited_at) && (
      <MessageText
        text={text}
        pictures={pictures}
        onLongPress={menu}
        after={message.edited_at ? <Text style={styles.note}> {t('edited')}</Text> : undefined}
      />
    );
  return (
    <>
      {expressions.length ? (
        <MediaGate
          message={message}
          kind={kind}
          identity={JSON.stringify([kind, channelId, message.id, 'body', expressions])}
          inputs={expressions}
        >
          {words}
        </MediaGate>
      ) : (
        words(true)
      )}
      <Files message={message} kind={kind} onForward={() => act('forward')} onLongPress={menu} />
      {getMessagePreviewUrls(text).map((url) => (
        <MediaGate
          key={url}
          message={message}
          kind={kind}
          identity={`${message.id}:${url}`}
          // The web shows no link cards in groups, so there is nothing to share a label with.
          labelled={kind !== 'group'}
        >
          {(shown) => shown && <LinkCard url={url} onLongPress={menu} />}
        </MediaGate>
      ))}
      <Reactions message={message} kind={kind} onAdd={() => act('react')} />
      <Thread message={message} />
    </>
  );
}

/** The attachments. As on the web, a group decides on each one and other chats on all at once. */
function Files({
  message,
  kind,
  ...rest
}: {
  message: ChatMessage;
  kind: Props['kind'];
  onForward: () => void;
  onLongPress: () => void;
}) {
  const { channelId } = useChatContext();
  const files = (message.attachments ?? []).map((file, index) => describe(message, file, index));
  const preparing = <Preparing message={message} />;
  const show = (some: Shown[]) => <Attachments message={message} files={some} {...rest} />;
  if (kind === 'group')
    return (
      <>
        {files.map((shown) => (
          <Fragment key={shown.file.id}>
            {isVisual(shown) ? (
              <MediaGate
                message={message}
                kind={kind}
                identity={`${channelId}:${message.id}:${shown.file.id}`}
                inputs={[toLookAt(shown)]}
              >
                {(allowed) => allowed && show([shown])}
              </MediaGate>
            ) : (
              show([shown])
            )}
          </Fragment>
        ))}
        {preparing}
      </>
    );
  const all = (
    <>
      {show(files)}
      {preparing}
    </>
  );
  const visual = files.filter(isVisual);
  if (!visual.length) return all;
  return (
    <MediaGate
      message={message}
      kind={kind}
      identity={`${message.id}:${files.map(({ file }) => file.id).join(',')}`}
      inputs={visual.map(toLookAt)}
    >
      {(allowed) => allowed && all}
    </MediaGate>
  );
}

const toLookAt = ({ file, type, secret }: Shown) => ({
  url: file.file_url,
  mimeType: type,
  size: file.file_size,
  fileMeta: secret,
});

const useProfile = (userId: string) => {
  const navigation = useNavigation();
  const { serverId } = useChatContext();
  return () => navigation.navigate('Profile', { userId, serverId });
};

function Picture({ message }: { message: ChatMessage }) {
  const { serverId } = useChatContext();
  const profile = useProfile(message.user_id);
  const cosmetics = useUserCosmetics(message.user_id, serverId ?? null);
  return (
    <Pressable
      accessibilityRole="button"
      accessibilityLabel={memberName(message.author)}
      onPress={profile}
      testID={`author-${message.id}`}
    >
      <FramedAvatar
        name={memberName(message.author)}
        url={message.author.avatar_url}
        size={40}
        frame={cosmetics.avatar_frame}
      />
    </Pressable>
  );
}

function Header({ message, spoken }: { message: ChatMessage; spoken: object }) {
  const styles = useStyles();
  const look = useLook();
  const { t, i18n } = useTranslation('chat');
  const { members, showRoleColors, serverId } = useChatContext();
  const { author } = message;
  const profile = useProfile(message.user_id);
  const cosmetics = useUserCosmetics(message.user_id, serverId ?? null);
  const badges = useUserBadges(message.user_id);
  const member = showRoleColors ? members.find((one) => one.id === message.user_id) : undefined;
  const color = look.color(getHighestRoleColor(member));
  const role = getRoleType(member);
  const named = look.roleColorMode === 'names' && color ? { color } : undefined;
  return (
    <View style={styles.head}>
      {look.roleColorMode === 'dots' && !!color && (
        <View style={[styles.dot, { backgroundColor: color }]} testID="role-dot" />
      )}
      <Text {...spoken} onPress={profile}>
        <StyledName
          name={memberName(member ?? author)}
          item={look.showDisplayNameStyles ? cosmetics.name_style : undefined}
          style={{ ...styles.author, ...named }}
        />
      </Text>
      {role && <Icon name="shield" size={13} color={named?.color} />}
      {badges.map((held) => held.badge && <BadgePill key={held.id} badge={held.badge} />)}
      {author.is_bot && <Text style={styles.bot}>BOT</Text>}
      {message.application_id && !serverId && message.application_id !== message.user_id && (
        <Text style={styles.bot}>{t('gameMessageOrigin')}</Text>
      )}
      <Text style={styles.note}>
        {formatMessageTime(message.created_at, i18n.language, { yesterday: t('yesterday') })}
      </Text>
    </View>
  );
}

function Reply({ message }: { message: ChatMessage }) {
  const styles = useStyles();
  const { t } = useTranslation('chat');
  const { mode, setScrollToMessageId } = useChatContext();
  const quoted = message.referenced_message;
  return (
    <Pressable
      accessibilityRole="button"
      onPress={() => setScrollToMessageId(message.reply_to_id)}
      style={styles.reply}
      hitSlop={8}
      testID={`replied-${message.id}`}
    >
      <Icon name="reply" size={14} />
      {quoted?.author ? (
        <Preview
          kind={mode}
          message={{ ...quoted, user_id: quoted.author.id }}
          before={`${memberName(quoted.author)}  `}
          text={plainPreview(quoted.content) || t('noContent')}
          numberOfLines={1}
          style={styles.quote}
        />
      ) : (
        <Text numberOfLines={1} style={styles.quote}>
          {t('replyDeleted')}
        </Text>
      )}
    </Pressable>
  );
}

function Thread({ message }: { message: ChatMessage }) {
  const styles = useStyles();
  const theme = useTheme();
  const { t } = useTranslation('chat');
  const { channelId, serverId } = useChatContext();
  const allowed = useCanStartThread();
  const thread = useThreadStore((s) =>
    s.byParent[channelId]?.find((one) => one.starter_message_id === message.id),
  );
  if (!allowed || !thread) return null;
  return (
    <Pressable
      accessibilityRole="button"
      onPress={() => openThread(thread, serverId!)}
      style={styles.thread}
      testID={`thread-${message.id}`}
    >
      <Icon name="thread" size={16} color={theme.primary} />
      <Text numberOfLines={1} style={styles.threadName}>
        {thread.name}
      </Text>
      <Text style={styles.note}>{t('threadReplyCount', { count: thread.reply_count ?? 0 })}</Text>
    </Pressable>
  );
}

const useStyles = themed((theme) => ({
  row: { flexDirection: 'row', gap: space[3], paddingHorizontal: space[4] },
  official: { borderLeftWidth: 3, borderLeftColor: theme.border },
  prominent: { borderLeftColor: theme.primary, backgroundColor: theme.selected },
  mentioned: { borderLeftWidth: 3, borderLeftColor: theme.warning, backgroundColor: theme.field },
  highlighted: { backgroundColor: theme.selected },
  gutter: { width: 40 },
  body: { flex: 1 },
  head: { flexDirection: 'row', flexWrap: 'wrap', alignItems: 'center', gap: space[2] },
  line: { flexDirection: 'row', alignItems: 'center', gap: space[1] },
  dot: { width: 8, height: 8, borderRadius: 4 },
  author: { color: theme.title, fontSize: 16, fontWeight: '700' },
  bot: {
    paddingHorizontal: 4,
    borderRadius: 4,
    backgroundColor: theme.primary,
    color: theme.onPrimary,
    fontSize: 11,
    fontWeight: '700',
  },
  note: { color: theme.muted, fontSize: 12 },
  locked: { color: theme.muted, fontStyle: 'italic' },
  reply: { flexDirection: 'row', alignItems: 'center', gap: space[1], paddingBottom: space[1] },
  quote: { flex: 1, color: theme.muted, fontSize: 13 },
  thread: {
    minHeight: target.touch,
    flexDirection: 'row',
    alignItems: 'center',
    gap: space[2],
  },
  threadName: { flexShrink: 1, color: theme.primary, fontWeight: '700' },
}));
