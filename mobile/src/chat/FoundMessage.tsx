import type { ReactNode } from 'react';
import { Pressable, Text, View } from 'react-native';
import { useTranslation } from 'react-i18next';
import type { Message } from '../../../client/src/types';
import { formatRelativePast } from '../../../client/src/utils/dateFormat';
import { plainPreview } from '../../../client/src/utils/expressionTokens';
import { Preview } from '../inbox/Preview';
import { memberName } from '../people/names';
import { Avatar } from '../ui/Avatar';
import { space, themed } from '../ui/theme';

type Props = {
  message: Pick<Message, 'id' | 'user_id' | 'content' | 'created_at'> &
    Partial<Pick<Message, 'author' | 'encryption_version'>>;
  onPress: () => void;
  end?: ReactNode;
};

/** A message in a list of pins or search results; a press goes to it. */
export function FoundMessage({ message, onPress, end }: Props) {
  const styles = useStyles();
  const { t, i18n } = useTranslation(['chat', 'common']);
  const { author } = message;
  // What this phone has found among its own messages comes without its author.
  const name = author?.username ? memberName(author) : '';
  const locked = message.encryption_version === 1 && message.content === null;
  return (
    <View style={styles.row}>
      <Pressable
        accessibilityRole="button"
        onPress={onPress}
        style={styles.press}
        testID={`found-${message.id}`}
      >
        {!!name && <Avatar name={name} url={author?.avatar_url} size={36} />}
        <View style={styles.body}>
          <Text numberOfLines={1} style={styles.muted}>
            {!!name && <Text style={styles.name}>{name} </Text>}
            {formatRelativePast(message.created_at, i18n.language)}
          </Text>
          <Preview
            kind="channel"
            message={message}
            text={
              locked
                ? t('common:encryptedMessageUnavailable')
                : plainPreview(message.content) || t('chat:noContent')
            }
            numberOfLines={3}
            style={styles.text}
          />
        </View>
      </Pressable>
      {end}
    </View>
  );
}

const useStyles = themed((theme) => ({
  row: { flexDirection: 'row', alignItems: 'center', paddingRight: space[2] },
  press: { flex: 1, flexDirection: 'row', gap: space[3], padding: space[4] },
  body: { flex: 1 },
  name: { color: theme.title, fontWeight: '700' },
  muted: { color: theme.muted, fontSize: 12 },
  text: { color: theme.text, fontSize: 15 },
}));
