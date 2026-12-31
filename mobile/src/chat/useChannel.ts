import { useCallback, useEffect } from 'react';
import { getAuthGeneration } from '../../../client/src/api/client';
import { useChannelPermissions } from '../../../client/src/hooks/useChannelPermissions';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { useChannelPermissionStore } from '../../../client/src/stores/channelPermissionStore';
import { useChannelStore } from '../../../client/src/stores/channelStore';
import { useThreadStore } from '../../../client/src/stores/threadStore';
import { Permissions } from '../../../client/src/utils/permissions';
import { resolveChatChannel } from '../../../client/src/utils/resolveChatChannel';

/** The channel or thread of a page, and whether its messages may (still) be read. */
export function useChannel(serverId: string, channelId: string) {
  const tree = useChannelStore((s) => s.categoriesByServer[serverId]);
  const threads = useThreadStore();
  const ownerId = useAuthStore((s) => s.user?.id ?? null);
  const found = resolveChatChannel(channelId, serverId, {
    categoriesByServer: { [serverId]: tree },
    threads,
    currentOwnerId: ownerId,
    currentAuthGeneration: getAuthGeneration(),
  });
  const source = found?.permissionChannelId;
  const { hasChannelPerm, authorizationResolved } = useChannelPermissions(
    channelId,
    serverId,
    source,
  );

  // Every answer about this channel, also after another page has changed it.
  useEffect(() => {
    if (source) void useChannelPermissionStore.getState().fetchOverrides(source, serverId);
  }, [source, serverId]);

  // What is not in the list of channels is a thread, or gone.
  const isThread =
    !!tree && !tree.some((group) => group.channels.some((one) => one.id === channelId));
  const reload = useCallback(
    () => void useThreadStore.getState().loadThread(serverId, channelId, true),
    [serverId, channelId],
  );
  useEffect(() => {
    if (isThread && ownerId) reload();
  }, [isThread, ownerId, reload]);

  const thread = isThread ? threads.byID[channelId] : undefined;
  const gone = isThread && threads.statusByThread[channelId] === 'error';
  return {
    channel: found?.channel ?? thread,
    loading: isThread && !thread && !gone,
    readable:
      !gone &&
      (!authorizationResolved ||
        (hasChannelPerm(Permissions.ViewChannel) && hasChannelPerm(Permissions.ReadMessages))),
    reload,
  };
}
