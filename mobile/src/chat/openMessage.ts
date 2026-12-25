import { useTranslation } from 'react-i18next';
import { getAuthGeneration } from '../../../client/src/api/client';
import { useOpenAtMessage } from '../../../client/src/hooks/useOpenAtMessage';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { useChannelStore } from '../../../client/src/stores/channelStore';
import { useServerStore } from '../../../client/src/stores/serverStore';
import { useThreadStore } from '../../../client/src/stores/threadStore';
import { useToastStore } from '../../../client/src/stores/toastStore';
import { useUIStore } from '../../../client/src/stores/uiStore';
import type { Channel } from '../../../client/src/types';

export function openThread(thread: Channel, serverId: string) {
  useThreadStore.getState().remember(thread, serverId);
  const server = useServerStore.getState().servers.find((one) => one.id === serverId);
  if (!server) return;
  useUIStore.getState().openTab(thread.id, 'text', thread.name, {
    serverId,
    serverName: server.name,
    serverIconUrl: server.icon_url,
  });
}

const treeOf = (serverId: string) => useChannelStore.getState().categoriesByServer[serverId];

/** Goes to a message of a channel or a thread. False: it is no longer there. */
export function useOpenMessage() {
  const { t } = useTranslation('common');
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
      return openAtMessage(serverId, channelId, messageId, undefined, { isCurrent });

    // Shared code only opens the threads it knows.
    await useThreadStore.getState().loadThread(serverId, channelId);
    if (!isCurrent()) return false;
    const { byID, serverIdByThread } = useThreadStore.getState();
    if (byID[channelId] && serverIdByThread[channelId] === serverId)
      return openAtMessage(serverId, channelId, messageId, byID[channelId].name, { isCurrent });
    useToastStore.getState().addToast('error', t('shellChannelUnavailable'));
    return false;
  };
}
