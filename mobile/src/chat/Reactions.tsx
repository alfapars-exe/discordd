import { Pressable, Text, View } from 'react-native';
import { useTranslation } from 'react-i18next';
import { useChatContext, type ChatMessage } from '../../../client/src/hooks/useChatContext';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { useEmojiStore } from '../../../client/src/stores/emojiStore';
import { useFriendStore } from '../../../client/src/stores/friendStore';
import { getAuthGeneration } from '../../../client/src/api/client';
import type { ReactionGroup } from '../../../client/src/types';
import { parseReactionKey } from '../../../client/src/utils/expressionTokens';
import { reactionMediaScopes } from '../../../client/src/utils/reactionMediaPolicy';
import { IconButton } from '../ui/controls';
import { radius, space, target, themed } from '../ui/theme';
import { CustomEmoji } from './Expression';
import { countEmoji } from './frequentEmoji';
import { emojiPicture, useAnalysedMode } from './media';

type Props = { message: ChatMessage; onAdd: () => void };

export function Reactions({ message, onAdd }: Props) {
  const styles = useStyles();
  const { t } = useTranslation('chat');
  const { toggleReaction } = useChatContext();
  if (!message.reactions?.length) return null;
  return (
    <View style={styles.row}>
      {message.reactions.map((reaction) => (
        <Reaction
          key={reaction.emoji}
          reaction={reaction}
          onPress={() => void toggleReaction(message.id, reaction.emoji)}
        />
      ))}
      <IconButton icon="smile" label={t('addReaction')} onPress={onAdd} testID="add-reaction" />
    </View>
  );
}

function Reaction({ reaction, onPress }: { reaction: ReactionGroup; onPress: () => void }) {
  const styles = useStyles();
  const { t } = useTranslation('expressions');
  const userId = useAuthStore((s) => s.user?.id);
  const key = parseReactionKey(reaction.emoji);
  const known = useEmojiStore((s) => (key.custom ? s.byId[key.id]?.name : undefined));
  const shown = useReactionShown(reaction);
  const mine = !!userId && reaction.users.includes(userId);
  const name = key.custom ? known ?? t('unknownEmoji') : reaction.emoji;
  return (
    <Pressable
      accessibilityRole="button"
      accessibilityLabel={`${name} ${reaction.count}`}
      accessibilityState={{ selected: mine }}
      hitSlop={6}
      onPress={() => {
        if (!mine) countEmoji(reaction.emoji);
        onPress();
      }}
      style={[styles.reaction, mine && styles.mine]}
      testID={`reaction-${name}`}
    >
      {key.custom ? (
        <Text style={styles.text}>
          <CustomEmoji
            emoji={{ id: key.id, animated: key.animated, name }}
            size={20}
            shown={shown}
          />
        </Text>
      ) : (
        <Text style={styles.emoji}>{reaction.emoji}</Text>
      )}
      <Text style={styles.text}>{reaction.count}</Text>
    </Pressable>
  );
}

/** Whose pictures these are is decided by who reacted, not by who wrote the message. */
function useReactionShown(reaction: ReactionGroup): boolean {
  const { mode, members } = useChatContext();
  const viewerId = useAuthStore((s) => s.user?.id);
  const { ownerId, authGeneration, friendsStatus, friends } = useFriendStore();
  const key = parseReactionKey(reaction.emoji);
  const { mode: shownAs } = useAnalysedMode(
    reactionMediaScopes({
      kind: mode,
      viewerId,
      users: reaction.users,
      count: reaction.count,
      friendIds: friends.map((friend) => friend.user_id),
      friendsReady:
        ownerId === viewerId && authGeneration === getAuthGeneration() && friendsStatus === 'ready',
      participantIds: members.map((member) => member.id),
      participantsReady: members.length > 0,
    }),
    key.custom ? [emojiPicture(key)] : [],
  );
  return shownAs === 'show';
}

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
