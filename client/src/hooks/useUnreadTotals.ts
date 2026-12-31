import { useReadStateStore } from "../stores/readStateStore";
import { useDMStore } from "../stores/dmStore";
import { useGroupDMStore } from "../stores/groupDMStore";
import { getAuthGeneration } from "../api/client";
import { useAuthStore } from "../stores/authStore";
import { useServerStore } from "../stores/serverStore";
import { useNotificationStore } from "../stores/notificationStore";
import { usePreferencesStore } from "../stores/preferencesStore";

const NOTHING = { channels: 0, direct: 0, notices: 0 };

/** What the app-level badges count, in the web and phone apps. */
export function useUnreadTotals(): { channels: number; direct: number; notices: number } {
  const channelUnreads = useReadStateStore((s) => s.unreadCounts);
  const dmUnreads = useDMStore((s) => s.dmUnreadCounts);
  const dmChannels = useDMStore((s) => s.channels);
  const { groups, ownerId, authGeneration, groupsReady } = useGroupDMStore();
  const owner = useAuthStore((s) => s.user?.id);
  const generation = useAuthStore(() => getAuthGeneration());
  const notices = useNotificationStore((s) => s.badgeUnreadCount);
  const enabled = usePreferencesStore((s) => {
    const value = s.data.notifications;
    return !value || typeof value !== "object" || Array.isArray(value) || (value as Record<string, unknown>).unreadBadge !== false;
  });
  const serverMuted = useServerStore((s) => !!s.activeServerId && s.mutedServerIds.has(s.activeServerId));
  if (!enabled) return NOTHING;

  const channels = serverMuted ? 0 : Object.values(channelUnreads).reduce((sum, count) => sum + count, 0);
  // Muted DMs keep their per-row badge but stay out of the app-level total
  // (same contract as muted channels in CollapsedSidebar).
  const muted = new Set(dmChannels.filter((channel) => channel.is_muted).map((channel) => channel.id));
  let direct = 0;
  for (const [id, count] of Object.entries(dmUnreads)) if (!muted.has(id)) direct += count;
  if (groupsReady && owner === ownerId && generation === authGeneration) {
    for (const group of groups) {
      const counts = !group.is_muted
        && (group.read_key_epoch === undefined || group.read_key_epoch === group.key_epoch)
        && group.members.some((member) => member.id === owner)
        && Number.isSafeInteger(group.unread_count) && group.unread_count > 0;
      if (counts) direct += group.unread_count;
    }
  }
  return { channels, direct, notices };
}
