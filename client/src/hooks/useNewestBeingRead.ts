import { useEffect } from "react";
import { useMessageStore } from "../stores/messageStore";
import { useReadStateStore } from "../stores/readStateStore";

type View = { channelId: string; shown: boolean };

/** The lists of messages on screen. One channel can have more than one. */
const views = new Set<View>();
const missed = new Set<string>();

/** Whether a new message of the open channel is seen as it arrives. */
export function isNewestBeingRead(channelId: string): boolean {
  const own = [...views].filter((view) => view.channelId === channelId);
  return own.length === 0 || own.some((view) => view.shown);
}

/** Counts a message the open channel did not show; showing the end reads it. */
export function countMissed(channelId: string): void {
  missed.add(channelId);
  useReadStateStore.getState().incrementUnread(channelId);
}

/** Says whether a channel's newest message is on screen, in front of the reader. */
export function useNewestBeingRead(channelId: string | undefined, shown: boolean): void {
  useEffect(() => {
    if (!channelId) return;
    const view = { channelId, shown };
    views.add(view);
    if (shown && missed.delete(channelId)) {
      const newest = useMessageStore.getState().messagesByChannel[channelId]?.at(-1);
      if (newest) useReadStateStore.getState().markAsRead(channelId, newest.id);
    }
    return () => { views.delete(view); };
  }, [channelId, shown]);
}
