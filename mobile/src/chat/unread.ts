import { useReadStateStore } from '../../../client/src/stores/readStateStore';

let cleared: { channelId: string; count: number; at: number } | undefined;

// Going to a channel clears its number before its page exists.
useReadStateStore.subscribe((now, before) => {
  for (const [channelId, count] of Object.entries(before.unreadCounts)) {
    if (count > 0 && !now.unreadCounts[channelId]) cleared = { channelId, count, at: Date.now() };
  }
});

/** How many messages of a channel were unread when its page was asked for. */
export function unreadOnOpen(channelId: string): number {
  const now = useReadStateStore.getState().unreadCounts[channelId];
  if (now) return now;
  const just = cleared?.channelId === channelId && Date.now() - cleared.at < 1000;
  return just ? cleared!.count : 0;
}

/**
 * The shared handler counts a new message of an open thread as unread, because a
 * thread cannot be `uiStore.destination`, and does so after the page has read it.
 */
export function readInThread(channelId: string, messageId: string) {
  const { markAsRead } = useReadStateStore.getState();
  markAsRead(channelId, messageId);
  const stop = useReadStateStore.subscribe(({ unreadCounts }) => {
    if (!unreadCounts[channelId]) return;
    stop();
    markAsRead(channelId, messageId);
  });
  setTimeout(stop, 1000);
}
