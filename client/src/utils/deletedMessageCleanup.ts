import { listDeletedMessages } from "../api/groupDM";
import { GROUP_PREFIX, listCachedDirectMessages } from "../crypto/cachedGroupMessages";
import { deleteCachedDMMessage } from "../crypto/keyStorage";
import { useDMStore } from "../stores/dmStore";
import { useGroupDMStore } from "../stores/groupDMStore";
import { completeMessageDeletion } from "./completeMessageDeletion";
import { coalesceCleanup, isLiveGroup, LOOKUP_ID } from "./deletedGroupCleanup";
import { completeGroupMessageDeletion } from "./groupMessageDeletion";

/** The server refuses more ids in one request. */
const BATCH = 500;
type Row = { messageId: string; channelId: string };

const groupOf = (row: Row) => row.channelId.startsWith(GROUP_PREFIX) ? row.channelId.slice(GROUP_PREFIX.length) : null;

/** A group this account left keeps its messages for as long as the group
 * lives, whatever happens to them there; the group cleanup handles its end.
 */
function covered(row: Row): boolean {
  const groupId = groupOf(row);
  return LOOKUP_ID.test(row.messageId) && (groupId === null || isLiveGroup(groupId));
}

async function forget(row: Row, isCurrent: () => boolean): Promise<void> {
  const { messageId, channelId } = row, groupId = groupOf(row);
  if (groupId !== null) {
    await completeGroupMessageDeletion(groupId, messageId,
      [() => useGroupDMStore.getState().handleMessageDelete(groupId, messageId)], isCurrent);
    return;
  }
  await completeMessageDeletion(
    [() => useDMStore.getState().handleDMMessageDelete({ id: messageId, dm_channel_id: channelId })],
    async () => { await deleteCachedDMMessage(messageId, channelId, isCurrent); }, isCurrent, { kind: "dm", channelId });
}

async function forgetDeleted(asked: Row[], deleted: Set<unknown>, isCurrent: () => boolean): Promise<void> {
  for (const row of asked) {
    if (!deleted.has(row.messageId) || !covered(row)) continue;
    if (!isCurrent()) return;
    try { await forget(row, isCurrent); }
    catch { if (isCurrent()) console.warn("[dm] deleted message cleanup failed"); }
  }
}

async function run(isCurrent: () => boolean, expectedUserId: string): Promise<void> {
  const cached = (await listCachedDirectMessages()).filter(covered);
  for (let start = 0; start < cached.length; start += BATCH) {
    if (!isCurrent()) return;
    const asked = cached.slice(start, start + BATCH);
    const res = await listDeletedMessages(asked.map((row) => row.messageId), { expectedUserId, isCurrent });
    // The text may not be recoverable. Anything but a well-formed answer keeps it.
    const answer: unknown = res.success ? res.data?.deleted_message_ids : null;
    if (!Array.isArray(answer)) return;
    await forgetDeleted(asked, new Set<unknown>(answer), isCurrent);
  }
}

/** Forget the decrypted 1:1 and group messages that were deleted while this
 * device was offline and so never received the deletion event.
 */
export const cleanupDeletedMessages = coalesceCleanup(run, "[dm] deleted message lookup failed");
