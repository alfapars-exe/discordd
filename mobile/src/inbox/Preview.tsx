import { Text, type TextProps } from 'react-native';
import { useTranslation } from 'react-i18next';
import { useIgnoredMessage } from '../../../client/src/hooks/useIgnoredMessage';
import { useSpamVisibility } from '../../../client/src/hooks/useSpamVisibility';

type Props = TextProps & {
  kind: 'channel' | 'dm' | 'group';
  channelId?: string;
  message: { id: string; user_id: string; content: string | null };
  text: string;
  before?: string;
};

/** The words of a message, unless it is suspected spam or from an ignored person. */
export function Preview({ kind, channelId = '', message, text, before = '', ...rest }: Props) {
  const { t } = useTranslation('chat');
  const spam = useSpamVisibility(message, { kind, channelId });
  const { ignored } = useIgnoredMessage(message.user_id);
  const shown = spam.pending
    ? t('spamFilterPending')
    : spam.hidden
    ? t('spamHidden')
    : ignored
    ? t('ignoredMessage')
    : text;
  return (
    <Text {...rest}>
      {before}
      {shown}
    </Text>
  );
}
