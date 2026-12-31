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
