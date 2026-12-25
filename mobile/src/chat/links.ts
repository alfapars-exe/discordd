import { Linking } from 'react-native';
import { useNavigation } from '@react-navigation/native';
import { useTranslation } from 'react-i18next';
import { useOpenAtMessage } from '../../../client/src/hooks/useOpenAtMessage';
import { useToastStore } from '../../../client/src/stores/toastStore';
import { SERVER_URL } from '../../../client/src/utils/constants';
import {
  buildMessageRoute,
  parseMessageRoute,
  type MessageLinkTarget,
} from '../../../client/src/utils/messageLinks';
import { INVITE_REGEX } from '../../../client/src/utils/messagePatterns';
import { useOpenMessage } from './openMessage';

const home = SERVER_URL.replace(/\/+$/, '');

/** An address the web app opens too. */
export const messageLink = (target: MessageLinkTarget) => home + buildMessageRoute(target);

/** Messages of this server are opened here, in either form the web app writes them. */
export function messageOf(url: string): MessageLinkTarget | null {
  if (!url.startsWith(`${home}/`)) return null;
  const path = url.slice(home.length).replace(/^\/#/, '');
  return parseMessageRoute(path.split(/[?#]/)[0]!);
}

/** Opens a link of a message: invites and messages here, the web outside, nothing else. */
export function useOpenLink() {
  const { t } = useTranslation('common');
  const navigation = useNavigation();
  const { openAtDMMessage } = useOpenAtMessage();
  const openMessage = useOpenMessage();
  return (url: string) => {
    const invite = INVITE_REGEX.exec(url);
    if (invite) return navigation.navigate('Invite', { code: invite[1]! });
    const target = messageOf(url);
    if (target?.kind === 'channel')
      return void openMessage(target.serverId, target.channelId, target.messageId);
    if (target) return void openAtDMMessage(target.channelId, target.messageId);
    if (!/^(https?:\/\/|mailto:)/i.test(url)) return;
    Linking.openURL(url).catch(() =>
      useToastStore.getState().addToast('error', t('somethingWentWrong')),
    );
  };
}
