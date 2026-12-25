import type { ReactNode } from 'react';
import { Pressable, Text, View } from 'react-native';
import { useTranslation } from 'react-i18next';
import { useTimeFormatStore } from '../../../client/src/stores/timeFormatStore';
import { formatFullDateTime } from '../../../client/src/utils/dateFormat';
import { Preview } from '../inbox/Preview';
import { memberName } from '../people/names';
import { Avatar } from '../ui/Avatar';
import { space, target, themed } from '../ui/theme';

export type FoundMessage = {
  id: string;
  user_id: string;
  content: string | null;
  created_at: string;
  encryption_version?: number;
  attachments?: { filename: string }[];
};
type Writer = { username: string; display_name?: string | null; avatar_url?: string | null };

/** One message outside its conversation, among the pins or what a search found. */
export function Found({
  kind,
  channelId,
  message,
  writer,
  end,
  onPress,
}: {
  kind: 'dm' | 'group';
  channelId: string;
  message: FoundMessage;
  writer: Writer | null | undefined;
  end?: ReactNode;
  onPress: () => void;
}) {
  const styles = useStyles();
  const { t, i18n } = useTranslation('common');
  useTimeFormatStore((s) => s.timeFormat); // read by the date helper
  const name = writer ? memberName(writer) : '?';
  const locked = message.encryption_version === 1 && message.content === null;
  const files = message.attachments?.map((file) => file.filename).join(', ');
  return (
    <View style={styles.row}>
      <Pressable
        accessibilityRole="button"
        onPress={onPress}
        style={styles.open}
        testID={`found-${message.id}`}
      >
        <Avatar name={name} url={writer?.avatar_url} size={40} />
        <View style={styles.words}>
          <Text style={styles.time}>
            <Text style={styles.name}>{name}</Text>
            {'  '}
            {formatFullDateTime(message.created_at, i18n.language)}
          </Text>
          <Preview
            kind={kind}
            channelId={channelId}
            message={message}
            text={locked ? t('encryptedMessageUnavailable') : message.content || files || ''}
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
  open: {
    flex: 1,
    minHeight: target.touch,
    flexDirection: 'row',
    gap: space[3],
    paddingHorizontal: space[4],
    paddingVertical: space[2],
  },
  words: { flex: 1 },
  name: { color: theme.title, fontSize: 16, fontWeight: '700' },
  time: { color: theme.muted, fontSize: 12 },
  text: { color: theme.text, fontSize: 16 },
}));
