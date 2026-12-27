import { useEffect } from "react";
import { useAuthStore } from "../stores/authStore";
import { useE2EEStore } from "../stores/e2eeStore";
import { useGroupDMStore } from "../stores/groupDMStore";
import { cleanupDeletedGroups } from "../utils/deletedGroupCleanup";

/** Runs on start, on reconnect, after a restore (it registers a new device id)
 * and whenever a group enters or leaves this account's list.
 */
export function useDeletedGroupCleanup(connected: boolean): void {
  const accountId = useAuthStore((state) => state.user?.id);
  const deviceId = useE2EEStore((state) => state.localDeviceId);
  const cryptoReady = useE2EEStore((state) => state.initStatus === "ready");
  const groupsReady = useGroupDMStore((state) => state.groupsReady);
  const signature = useGroupDMStore((state) => JSON.stringify(state.groups.map((group) => group.id).sort()));
  useEffect(() => {
    if (connected && accountId && deviceId && cryptoReady && groupsReady) void cleanupDeletedGroups();
  }, [connected, accountId, deviceId, cryptoReady, groupsReady, signature]);
}
