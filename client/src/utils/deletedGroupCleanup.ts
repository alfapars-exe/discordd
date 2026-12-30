import { getAuthSessionSnapshot } from "../api/authSessionEvents";
import { listDeletedGroupDMs } from "../api/groupDM";
import { deleteCachedGroupMessages, listCachedGroupIds } from "../crypto/cachedGroupMessages";
import { useE2EEStore } from "../stores/e2eeStore";
import { useGroupDMStore } from "../stores/groupDMStore";

/** The server refuses more ids, or other ids, in one request. */
const BATCH = 100;
export const LOOKUP_ID = /^[A-Za-z0-9_-]{1,128}$/;

export function captureDirectMessageScope(): (() => boolean) | null {
  const { ownerId, generation } = getAuthSessionSnapshot();
  const deviceId = useE2EEStore.getState().localDeviceId;
  const isCurrent = () => {
    const now = getAuthSessionSnapshot(), crypto = useE2EEStore.getState(), groups = useGroupDMStore.getState();
    return now.ownerId === ownerId && now.generation === generation
      && crypto.initStatus === "ready" && crypto.localDeviceId === deviceId
      && groups.groupsReady && groups.ownerId === ownerId && groups.authGeneration === generation;
  };
  return ownerId && deviceId && isCurrent() ? isCurrent : null;
}

export const isLiveGroup = (groupId: string) => useGroupDMStore.getState().groups.some((group) => group.id === groupId);

async function forget(groupIds: string[], isCurrent: () => boolean): Promise<void> {
  for (const groupId of groupIds) {
    if (!isCurrent()) return;
    if (isLiveGroup(groupId)) continue;
    try { await deleteCachedGroupMessages(groupId, isCurrent); }
    catch { console.warn("[groupDM] deleted group message cleanup failed"); }
  }
}

async function run(isCurrent: () => boolean, expectedUserId: string): Promise<void> {
  const cached = (await listCachedGroupIds()).filter((id) => LOOKUP_ID.test(id) && !isLiveGroup(id));
  for (let start = 0; start < cached.length; start += BATCH) {
    if (!isCurrent()) return;
    const asked = cached.slice(start, start + BATCH);
    const res = await listDeletedGroupDMs(asked, { expectedUserId, isCurrent });
    // The text may not be recoverable. Anything but a well-formed answer keeps it.
    const deleted: unknown = res.success ? res.data?.deleted_group_ids : null;
    if (!Array.isArray(deleted)) return;
    await forget(asked.filter((id) => deleted.includes(id)), isCurrent);
  }
}

/** Calls made during a run share one further run. */
export function coalesceCleanup(
  run: (isCurrent: () => boolean, expectedUserId: string) => Promise<void>, failure: string,
): () => Promise<void> {
  let active: Promise<void> | null = null;
  let again = false;
  return () => {
    if (active) { again = true; return active; }
    active = (async () => {
      do {
        again = false;
        const isCurrent = captureDirectMessageScope(), { ownerId } = getAuthSessionSnapshot();
        if (!isCurrent || !ownerId) continue;
        try { await run(isCurrent, ownerId); }
        catch { if (isCurrent()) console.warn(failure); }
      } while (again);
    })().finally(() => { active = null; });
    return active;
  };
}

/** Forget the decrypted messages of groups that no longer exist. Leaving a
 * group, or being removed from it, keeps them for as long as the group lives.
 */
export const cleanupDeletedGroups = coalesceCleanup(run, "[groupDM] deleted group lookup failed");
