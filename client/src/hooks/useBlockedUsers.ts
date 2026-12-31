import { useEffect, useState } from "react";
import * as blockApi from "../api/block";
import { getAuthGeneration } from "../api/client";
import { useAuthStore } from "../stores/authStore";
import { useBlockStore } from "../stores/blockStore";
import type { FriendshipWithUser } from "../types";

/** Full blocked-user rows shared by friends and settings, scoped to the session. */
export function useBlockedUsers() {
  const ownerId = useAuthStore((state) => state.user?.id);
  const generation = useBlockStore((state) => state.authGeneration);
  const blockedIds = useBlockStore((state) => state.blockedUserIds);
  const [snapshot, setSnapshot] = useState<{
    ownerId: string | undefined;
    generation: number;
    blockedIds: string[];
    users: FriendshipWithUser[];
    failed?: boolean;
  } | null>(null);
  const [round, setRound] = useState(0);

  useEffect(() => {
    let cancelled = false;
    const isCurrent = () => !cancelled && ownerId === useAuthStore.getState().user?.id && generation === getAuthGeneration();
    if (ownerId) {
      void blockApi.listBlocked({ expectedUserId: ownerId, isCurrent }).then((response) => {
        if (isCurrent()) {
          setSnapshot({ ownerId, generation, blockedIds, users: response.data ?? [], failed: !response.success });
        }
      }).catch(() => {
        if (isCurrent()) setSnapshot({ ownerId, generation, blockedIds, users: [], failed: true });
      });
    }
    return () => { cancelled = true; };
  }, [ownerId, generation, blockedIds, round]);

  // Hide the prior session or relationship revision immediately, before effects run.
  const current = snapshot?.ownerId === ownerId && snapshot?.generation === generation && snapshot?.blockedIds === blockedIds;
  const retry = () => {
    setSnapshot(null);
    setRound((n) => n + 1);
  };
  return {
    blockedUsers: current && snapshot ? snapshot.users : [],
    isLoading: Boolean(ownerId) && !current,
    failed: current && snapshot?.failed === true,
    retry,
  };
}
