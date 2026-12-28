import { useEffect } from "react";
import { useAuthStore } from "../stores/authStore";
import { useE2EEStore } from "../stores/e2eeStore";
import { useGroupDMStore } from "../stores/groupDMStore";
import { cleanupDeletedGroups } from "../utils/deletedGroupCleanup";
import { cleanupDeletedMessages } from "../utils/deletedMessageCleanup";

/** Both run on start, on reconnect and after a restore (it registers a new
 * device id); the group cleanup also whenever a group enters or leaves this
 * account's list. The message cleanup asks about every cached message, and
 * while connected the live events cover it.
 */
export function useDeletedGroupCleanup(connected: boolean): void {
  const accountId = useAuthStore((state) => state.user?.id);
  const deviceId = useE2EEStore((state) => state.localDeviceId);
  const cryptoReady = useE2EEStore((state) => state.initStatus === "ready");
  const groupsReady = useGroupDMStore((state) => state.groupsReady);
  const signature = useGroupDMStore((state) => JSON.stringify(state.groups.map((group) => group.id).sort()));
  const ready = Boolean(connected && accountId && deviceId && cryptoReady && groupsReady);
  useEffect(() => { if (ready) void cleanupDeletedGroups(); }, [ready, accountId, deviceId, signature]);
  useEffect(() => { if (ready) void cleanupDeletedMessages(); }, [ready, accountId, deviceId]);
}
