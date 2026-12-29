import { getAuthSessionSnapshot } from "../api/authSessionEvents";
import { deleteCachedDMMessage } from "../crypto/keyStorage";
import { useE2EEStore } from "../stores/e2eeStore";
import { completeMessageDeletion } from "./completeMessageDeletion";

/** Capture before the deletion is requested. It follows the account and its
 * device, not the group: a rekey or leaving must not keep the deleted text.
 */
export function captureGroupMessageDeletion(isCurrent: () => boolean = () => true): () => boolean {
  const { ownerId, generation } = getAuthSessionSnapshot();
  const deviceId = useE2EEStore.getState().localDeviceId;
  return () => {
    const now = getAuthSessionSnapshot();
    return Boolean(ownerId) && isCurrent() && now.ownerId === ownerId && now.generation === generation
      && useE2EEStore.getState().localDeviceId === deviceId;
  };
}

/** Publish a committed group message deletion, then drop its decrypted text and
 * file keys from this device. A failed cleanup does not undo the deletion.
 */
export async function completeGroupMessageDeletion(
  groupId: string, messageId: string, publications: readonly (() => void)[], isCurrent: () => boolean,
): Promise<void> {
  const channelId = `group:${groupId}`;
  await completeMessageDeletion(publications, async () => {
    try { await deleteCachedDMMessage(messageId, channelId, isCurrent); }
    catch { if (isCurrent()) console.warn("[groupDM] deleted message cache cleanup failed"); }
  }, isCurrent, { kind: "dm", channelId });
}
