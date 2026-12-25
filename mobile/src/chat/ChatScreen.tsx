import { useCallback, useEffect, useLayoutEffect, useState } from 'react';
import { StyleSheet, Text, View } from 'react-native';
import { useNavigation } from '@react-navigation/native';
import type { NativeStackScreenProps } from '@react-navigation/native-stack';
import { useTranslation } from 'react-i18next';
import ChannelChatProvider from '../../../client/src/components/chat/ChannelChatProvider';
import { usePinStore } from '../../../client/src/stores/pinStore';
import { useReadStateStore } from '../../../client/src/stores/readStateStore';
import { useServerStore } from '../../../client/src/stores/serverStore';
import { useThreadStore } from '../../../client/src/stores/threadStore';
import type { Channel } from '../../../client/src/types';
import type { Routes } from '../routes';
import { ChannelMenu } from '../servers/ChannelMenu';
import { useSocket } from '../Session';
import { IconButton, Row } from '../ui/controls';
import { ListState } from '../ui/ListState';
import { Sheet } from '../ui/Sheet';
import { space, themed } from '../ui/theme';
import { Conversation } from './Conversation';
import { useCanStartThread } from './MessageMenu';
import { readInThread, unreadOnOpen } from './unread';
import { useChannel } from './useChannel';
import { useOpenMessage } from './openMessage';

/** One text channel, or a thread of one. */
export function ChatScreen({ navigation, route }: NativeStackScreenProps<Routes, 'Chat'>) {
  const { serverId, channelId } = route.params;
  const styles = useStyles();
  const { t } = useTranslation(['chat', 'common']);
  const { sendTyping } = useSocket();
  const { channel, loading, readable, reload } = useChannel(serverId, channelId);
  const name = channel?.name ?? route.params.name;
  const isThread = channel?.type === 'thread';
  const encrypted = useServerStore(
    (s) => s.activeServer?.id === serverId && !!s.activeServer.e2ee_enabled,
  );
  const [unread] = useState(() => unreadOnOpen(channelId));
  const onRead = useCallback(
    (messageId: string) =>
      isThread
        ? readInThread(channelId, messageId)
        : useReadStateStore.getState().markAsRead(channelId, messageId),
    [channelId, isThread],
  );
  useEffect(() => {
    if (readable) void usePinStore.getState().fetchPins(channelId, serverId);
  }, [channelId, serverId, readable]);
  useLayoutEffect(() => {
    navigation.setOptions({
      title: isThread ? name : `# ${name}`,
      headerRight: readable
        ? () => <HeaderButtons serverId={serverId} channelId={channelId} channel={channel} />
        : undefined,
    });
  }, [navigation, serverId, channelId, channel, name, isThread, readable]);

  if (loading || !readable) {
    return (
      <ListState
        loading={loading}
        error={t('common:shellChannelUnavailable')}
        empty=""
        onRetry={reload}
      />
    );
  }
  return (
    <ChannelChatProvider
      channelId={channelId}
      channelName={name}
      serverId={serverId}
      archived={!!channel?.archived_at}
      sendTyping={sendTyping}
    >
      {isThread ? (
        <ThreadSource serverId={serverId} thread={channel} />
      ) : (
        <Threads serverId={serverId} channelId={channelId} />
      )}
      <Conversation
        encrypted={encrypted}
        welcome={t('welcomeChannel', { channel: name })}
        placeholder={t('messagePlaceholder', { channel: name })}
        notice={
          channel?.archived_at && (
            <Text style={styles.notice} testID="thread-archived">
              {t('threadArchivedReadOnly')}
            </Text>
          )
        }
        unread={unread}
        onRead={onRead}
      />
    </ChannelChatProvider>
  );
}

/** Learns which messages of the channel have started a thread. */
function Threads({ serverId, channelId }: { serverId: string; channelId: string }) {
  const allowed = useCanStartThread();
  useEffect(() => {
    if (allowed) void useThreadStore.getState().loadParent(serverId, channelId);
  }, [allowed, serverId, channelId]);
  return null;
}

function ThreadSource({ serverId, thread }: { serverId: string; thread: Channel }) {
  const { t } = useTranslation('chat');
  const openMessage = useOpenMessage();
  const { parent_channel_id: parent, starter_message_id: starter } = thread;
  if (!parent || !starter) return null;
  return (
    <Row
      icon="thread"
      title={t('threadSource')}
      onPress={() => void openMessage(serverId, parent, starter)}
      testID="thread-source"
    />
  );
}

type Place = { serverId: string; channelId: string; channel?: Channel };

function HeaderButtons({ serverId, channelId, channel }: Place) {
  const styles = useStyles();
  const { t } = useTranslation(['chat', 'common', 'saved', 'phone']);
  const navigation = useNavigation();
  const pins = usePinStore((s) => s.pins[channelId]?.length ?? 0);
  const [open, setOpen] = useState<'more' | 'channel'>();
  const go = (page: () => void) => () => {
    setOpen(undefined);
    page();
  };
  return (
    <View style={styles.buttons}>
      <IconButton
        icon="search"
        label={t('chat:searchMessages')}
        onPress={() => navigation.navigate('Search', { serverId, channelId })}
        testID="chat-search"
      />
      <IconButton
        icon="more"
        label={t('phone:chat.about')}
        onPress={() => setOpen('more')}
        testID="chat-more"
      />
      <Sheet
        open={open === 'more'}
        onClose={() => setOpen(undefined)}
        title={channel?.name ?? t('phone:chat.about')}
      >
        {!!channel?.topic && (
          <Text style={styles.topic} testID="chat-topic">
            {channel.topic}
          </Text>
        )}
        <Row
          icon="pin"
          title={t('chat:pinnedMessages')}
          detail={pins ? String(pins) : undefined}
          onPress={go(() => navigation.navigate('Pins', { serverId, channelId }))}
          testID="chat-pins"
        />
        <Row
          icon="members"
          title={t('common:members')}
          onPress={go(() => navigation.navigate('Members', { serverId }))}
          testID="chat-members"
        />
        <Row
          icon="bookmark"
          title={t('saved:saved')}
          onPress={go(() => navigation.navigate('Saved'))}
          testID="chat-saved"
        />
        {channel && channel.type !== 'thread' && (
          <Row
            icon="bell"
            title={t('phone:chat.channelOptions')}
            onPress={() => setOpen('channel')}
            testID="chat-channel"
          />
        )}
      </Sheet>
      <ChannelMenu
        serverId={serverId}
        channel={open === 'channel' && channel ? channel : null}
        onClose={() => setOpen(undefined)}
      />
    </View>
  );
}

const useStyles = themed((theme) => ({
  buttons: { flexDirection: 'row' },
  topic: { padding: space[4], color: theme.text, fontSize: 15 },
  notice: {
    padding: space[4],
    borderTopWidth: StyleSheet.hairlineWidth,
    borderColor: theme.border,
    color: theme.muted,
    textAlign: 'center',
  },
}));
