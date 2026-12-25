import { StackActions } from '@react-navigation/native';
import { useTranslation } from 'react-i18next';
import { getAuthGeneration } from '../../../client/src/api/client';
import { useOpenAtMessage } from '../../../client/src/hooks/useOpenAtMessage';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { useChannelStore } from '../../../client/src/stores/channelStore';
import { useMessageStore } from '../../../client/src/stores/messageStore';
import { useThreadStore } from '../../../client/src/stores/threadStore';
import { useToastStore } from '../../../client/src/stores/toastStore';
import type { Channel } from '../../../client/src/types';
import { navigation } from '../navigation';

/**
 * Opened as a page and not with `openTab`: the shared `uiStore.navigate` sends
 * every channel that is not in the tree, so every thread, to the server's start.
 */
export function openThread(thread: Channel, serverId: string) {
  useThreadStore.getState().remember(thread, serverId);
  const page = { serverId, channelId: thread.id, name: thread.name };
  navigation.dispatch(StackActions.push('Chat', page));
}

const treeOf = (serverId: string) => useChannelStore.getState().categoriesByServer[serverId];

/** Goes to a message of a channel or a thread. False: it is no longer there. */
export function useOpenMessage() {
  const { t } = useTranslation(['saved', 'common']);
  const { openAtMessage } = useOpenAtMessage();
  return async (serverId: string, channelId: string, messageId: string): Promise<boolean> => {
    const owner = useAuthStore.getState().user?.id;
    const session = getAuthGeneration();
    const isCurrent = () =>
      useAuthStore.getState().user?.id === owner && getAuthGeneration() === session;
    if (!treeOf(serverId)) await useChannelStore.getState().fetchChannels(serverId);
    if (!isCurrent()) return false;
    const tree = treeOf(serverId);
    if (!tree || tree.some((group) => group.channels.some((one) => one.id === channelId)))
      return openAtMessage(serverId, channelId, messageId);

    await useThreadStore.getState().loadThread(serverId, channelId);
    if (!isCurrent()) return false;
    const { byID, serverIdByThread } = useThreadStore.getState();
    const thread = serverIdByThread[channelId] === serverId ? byID[channelId] : undefined;
    const { addToast } = useToastStore.getState();
    if (!thread) {
      addToast('error', t('common:shellChannelUnavailable'));
      return false;
    }
    openThread(thread, serverId);
    const { fetchAroundMessage, setScrollToMessageId } = useMessageStore.getState();
    const found = await fetchAroundMessage(serverId, channelId, messageId, { isCurrent });
    if (!isCurrent()) return false;
    const top = navigation.getCurrentRoute()?.params as { channelId?: string } | undefined;
    if (!found) addToast('info', t('messageGone'));
    else if (top?.channelId === channelId) setScrollToMessageId(messageId);
    return found;
  };
}
