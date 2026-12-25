import { getAuthSessionSnapshot } from "../../api/authSessionEvents";
import type { CategoryWithChannels, Channel } from "../../types";
import { useThreadStore } from "../threadStore";

/** The threads of a server that this session knows. The channel tree omits them. */
export function knownServerThreads(serverId: string): Channel[] {
  const threads = useThreadStore.getState();
  const session = getAuthSessionSnapshot();
  if (!session.ownerId || threads.ownerId !== session.ownerId || threads.authGeneration !== session.generation) return [];
  return Object.values(threads.byID).filter((thread) => threads.serverIdByThread[thread.id] === serverId);
}

/** A channel of the tree, or a known thread of one. */
export function isOpenableChannel(serverId: string, tree: CategoryWithChannels[], channelId: string): boolean {
  const listed = (id: string) => tree.some((group) => group.channels.some((channel) => channel.id === id));
  if (listed(channelId)) return true;
  const parent = knownServerThreads(serverId).find((thread) => thread.id === channelId)?.parent_channel_id;
  return !!parent && listed(parent);
}
