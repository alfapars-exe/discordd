import { createContext, useContext, useEffect, type ReactNode } from 'react';
import { useE2EE } from '../../client/src/hooks/useE2EE';
import { useGroupSendRestoration } from '../../client/src/hooks/useGroupSendRestoration';
import { useIdleDetection } from '../../client/src/hooks/useIdleDetection';
import { useServerCosmeticsSync } from '../../client/src/hooks/useServerCosmeticsSync';
import { useThreadReconnectRefresh } from '../../client/src/hooks/useThreadReconnectRefresh';
import { useWebSocket } from '../../client/src/hooks/useWebSocket';
import { useChannelStore } from '../../client/src/stores/channelStore';
import { useGameJoinStore } from '../../client/src/stores/gameJoinStore';
import { useInviteStore } from '../../client/src/stores/inviteStore';
import { useMemberStore } from '../../client/src/stores/memberStore';
import { useReadStateStore } from '../../client/src/stores/readStateStore';
import { useRoleStore } from '../../client/src/stores/roleStore';
import { useServerStore } from '../../client/src/stores/serverStore';
import { useSoundboardStore } from '../../client/src/stores/soundboardStore';
import { useVoiceStore } from '../../client/src/stores/voiceStore';
import { followDestinations } from './navigation';

type Socket = ReturnType<typeof useWebSocket>;
const SocketContext = createContext<Socket | null>(null);

/** Holds the one live connection of a signed-in account. */
export function SessionProvider({ children }: { children: ReactNode }) {
  const socket = useWebSocket();
  const { connectionStatus, sendPresenceUpdate, sendWS } = socket;
  const connected = connectionStatus === 'connected';
  useE2EE();
  useThreadReconnectRefresh(connected);
  useGroupSendRestoration();
  useIdleDetection({ sendPresenceUpdate });
  useServerCosmeticsSync();
  useEffect(followDestinations, []);
  useEffect(() => {
    useGameJoinStore.getState().register(connected ? sendWS : null);
    return () => useGameJoinStore.getState().register(null);
  }, [connected, sendWS]);
  // Voice states, status and voice commands leave through the voice store.
  useEffect(() => {
    useVoiceStore.getState().registerWsSend(sendWS);
    return () => useVoiceStore.getState().registerWsSend(null);
  }, [sendWS]);
  const serverId = useServerStore((s) => s.activeServerId);

  // The same refetch as the web layout does when the server changes.
  useEffect(() => {
    if (!serverId) return;
    useChannelStore.getState().hydrateFromCache();
    useInviteStore.getState().clearForServerSwitch();
    useSoundboardStore.getState().clearForServerSwitch();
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
