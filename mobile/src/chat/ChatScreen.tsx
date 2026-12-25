import { useEffect } from 'react';
import type { NativeStackScreenProps } from '@react-navigation/native-stack';
import { useTranslation } from 'react-i18next';
import ChannelChatProvider from '../../../client/src/components/chat/ChannelChatProvider';
import { useMessageStore } from '../../../client/src/stores/messageStore';
import { useReadStateStore } from '../../../client/src/stores/readStateStore';
import { useServerStore } from '../../../client/src/stores/serverStore';
import type { Routes } from '../routes';
import { useSocket } from '../Session';
import { Conversation } from './Conversation';

/** One text channel. */
export function ChatScreen({ route }: NativeStackScreenProps<Routes, 'Chat'>) {
  const { serverId, channelId, name } = route.params;
  const { t } = useTranslation('chat');
  const { sendTyping } = useSocket();
  const newest = useMessageStore((s) => s.messagesByChannel[channelId]?.at(-1)?.id);
  const encrypted = useServerStore(
    (s) => s.activeServer?.id === serverId && !!s.activeServer.e2ee_enabled,
  );

  useEffect(() => {
    if (newest) useReadStateStore.getState().markAsRead(channelId, newest);
  }, [channelId, newest]);

  return (
    <ChannelChatProvider
      channelId={channelId}
      channelName={name}
      serverId={serverId}
      sendTyping={sendTyping}
    >
      <Conversation
        encrypted={encrypted}
        welcome={t('welcomeChannel', { channel: name })}
        placeholder={t('messagePlaceholder', { channel: name })}
      />
    </ChannelChatProvider>
  );
}
