import { Pressable, Text, View } from 'react-native';
import { useTranslation } from 'react-i18next';
import { useChatContext, type ChatMessage } from '../../../client/src/hooks/useChatContext';
import { useReactionScopes } from '../../../client/src/hooks/useReactionScopes';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { useEmojiStore } from '../../../client/src/stores/emojiStore';
import type { ReactionGroup } from '../../../client/src/types';
import {
  emojiAnimatedUrl,
  emojiStaticUrl,
  parseReactionKey,
} from '../../../client/src/utils/expressionTokens';
import { IconButton } from '../ui/controls';
import { radius, space, target, themed } from '../ui/theme';
import { CustomEmoji } from './Expression';
import { countEmoji } from './frequentEmoji';
import { MediaGate } from './MediaGate';

type Kind = 'channel' | 'dm' | 'group';
type Props = { message: ChatMessage; kind: Kind; onAdd: () => void };

export function Reactions({ message, kind, onAdd }: Props) {
  const styles = useStyles();
  const { t } = useTranslation('chat');
  const { toggleReaction } = useChatContext();
  if (!message.reactions?.length) return null;
  return (
    <View style={styles.row}>
      {message.reactions.map((reaction) => (
        <Reaction
          key={reaction.emoji}
          message={message}
          kind={kind}
          reaction={reaction}
          onPress={() => void toggleReaction(message.id, reaction.emoji)}
        />
      ))}
      <IconButton icon="smile" label={t('addReaction')} onPress={onAdd} testID="add-reaction" />
    </View>
  );
}

type One = { message: ChatMessage; kind: Kind; reaction: ReactionGroup; onPress: () => void };

function Reaction(props: One) {
  const key = parseReactionKey(props.reaction.emoji);
  return key.custom ? <CustomReaction {...props} emoji={key} /> : <ReactionButton {...props} />;
}

/** Whose pictures these are is decided by who reacted, not by who wrote the message. */
function CustomReaction({ emoji, ...props }: One & { emoji: { id: string; animated: boolean } }) {
  const { message, kind, reaction } = props;
  const { channelId } = useChatContext();
  const scopes = useReactionScopes({ reaction, sourceKind: kind, sourceChannelId: channelId });
  const users = [...reaction.users].sort((a, b) => (a < b ? -1 : Number(a > b)));
  return (
    <MediaGate
      message={message}
      kind={kind}
      identity={JSON.stringify([
        kind,
        channelId,
        message.id,
        'reaction',
        reaction.emoji,
        users,
        reaction.count,
        scopes,
      ])}
      inputs={[emojiPicture(emoji)]}
      reactionScopes={scopes}
      // The web's groups show reactions as text, so there is nothing to share a label with.
      labelled={kind !== 'group'}
    >
      {(shown, openLabel) => (
        <ReactionButton {...props} emoji={emoji} shown={shown} onLabel={openLabel} />
      )}
    </MediaGate>
  );
}

type ButtonProps = One & {
  emoji?: { id: string; animated: boolean };
  shown?: boolean;
  /** Lets the reader call the picture something; behind a long press. */
  onLabel?: () => void;
};

function ReactionButton({ reaction, onPress, emoji, shown = false, onLabel }: ButtonProps) {
  const styles = useStyles();
  const { t } = useTranslation(['expressions', 'chat']);
  const userId = useAuthStore((s) => s.user?.id);
  const known = useEmojiStore((s) => (emoji ? s.byId[emoji.id]?.name : undefined));
  const mine = !!userId && reaction.users.includes(userId);
  const name = emoji ? known ?? t('unknownEmoji') : reaction.emoji;
  return (
    <Pressable
      accessibilityRole="button"
      accessibilityLabel={`${name} ${reaction.count}`}
      accessibilityState={{ selected: mine }}
      accessibilityActions={
        onLabel && [{ name: 'longpress', label: t('chat:mediaAnnotationTitle') }]
      }
      onAccessibilityAction={onLabel}
      hitSlop={6}
      onPress={() => {
        if (!mine) countEmoji(reaction.emoji);
        onPress();
      }}
      onLongPress={onLabel}
      style={[styles.reaction, mine && styles.mine]}
      testID={`reaction-${name}`}
    >
      {emoji ? (
        <Text style={styles.text}>
          <CustomEmoji emoji={{ ...emoji, name }} size={20} shown={shown} />
        </Text>
      ) : (
        <Text style={styles.emoji}>{reaction.emoji}</Text>
      )}
      <Text style={styles.text}>{reaction.count}</Text>
    </Pressable>
  );
}

const emojiPicture = ({ id, animated }: { id: string; animated: boolean }) =>
  animated
    ? { url: emojiAnimatedUrl(id), mimeType: 'image/gif' }
    : { url: emojiStaticUrl(id), mimeType: 'image/png' };

const useStyles = themed((theme) => ({
  row: { flexDirection: 'row', flexWrap: 'wrap', alignItems: 'center', gap: space[1] },
  reaction: {
    minHeight: target.touch - 12,
    flexDirection: 'row',
    alignItems: 'center',
    gap: space[1],
    paddingHorizontal: space[2],
    borderWidth: 1,
    borderColor: theme.border,
    borderRadius: radius.control,
    backgroundColor: theme.field,
  },
  mine: { borderColor: theme.primary, backgroundColor: theme.selected },
  emoji: { fontSize: 18, color: theme.title },
  text: { fontSize: 14, color: theme.title },
}));
