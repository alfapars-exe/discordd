import { useServerStore } from '../../../client/src/stores/serverStore';
import { useThreadStore } from '../../../client/src/stores/threadStore';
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
