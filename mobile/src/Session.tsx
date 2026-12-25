import { createContext, useContext, useEffect, type ReactNode } from 'react';
import { useE2EE } from '../../client/src/hooks/useE2EE';
import { useWebSocket } from '../../client/src/hooks/useWebSocket';
import { useChannelStore } from '../../client/src/stores/channelStore';
import { useMemberStore } from '../../client/src/stores/memberStore';
import { useReadStateStore } from '../../client/src/stores/readStateStore';
import { useRoleStore } from '../../client/src/stores/roleStore';
import { useServerStore } from '../../client/src/stores/serverStore';

type Socket = ReturnType<typeof useWebSocket>;
const SocketContext = createContext<Socket | null>(null);

/** Holds the one live connection of a signed-in account. */
export function SessionProvider({ children }: { children: ReactNode }) {
  const socket = useWebSocket();
  useE2EE();
  const serverId = useServerStore((s) => s.activeServerId);

  // The same refetch as the web layout does when the server changes.
  useEffect(() => {
    if (!serverId) return;
    useChannelStore.getState().hydrateFromCache();
    void useServerStore.getState().fetchActiveServer();
    void useChannelStore.getState().fetchChannels();
    void useMemberStore.getState().fetchMembers(serverId);
    void useRoleStore.getState().fetchRoles(serverId);
    void useReadStateStore.getState().fetchUnreadCounts(serverId);
  }, [serverId]);

  return <SocketContext.Provider value={socket}>{children}</SocketContext.Provider>;
}

export function useSocket(): Socket {
  const socket = useContext(SocketContext);
  if (!socket) throw new Error('useSocket outside of a session');
  return socket;
}
