import { listDeletedMessages } from "../api/groupDM";
import { GROUP_PREFIX, listCachedMessages, type CachedMessageRef } from "../crypto/cachedGroupMessages";
import { deleteCachedChannelMessage, deleteCachedDMMessage } from "../crypto/keyStorage";
import { useDMStore } from "../stores/dmStore";
import { useGroupDMStore } from "../stores/groupDMStore";
import { useMessageStore } from "../stores/messageStore";
import { completeMessageDeletion } from "./completeMessageDeletion";
import { coalesceCleanup, isLiveGroup, LOOKUP_ID } from "./deletedGroupCleanup";
import { completeGroupMessageDeletion } from "./groupMessageDeletion";

/** The server refuses more ids in one request. */
const BATCH = 500;

const groupOf = (row: CachedMessageRef) => row.kind === "dm" && row.channelId.startsWith(GROUP_PREFIX) ? row.channelId.slice(GROUP_PREFIX.length) : null;

/** A group this account left keeps its messages for as long as the group
 * lives, whatever happens to them there; the group cleanup handles its end.
 * A cached channel message does not say which server it is from, so one this
 * account left cannot be told apart: its messages go only once deleted there.
 */
function covered(row: CachedMessageRef): boolean {
  const groupId = groupOf(row);
  return LOOKUP_ID.test(row.messageId) && (groupId === null || isLiveGroup(groupId));
}

async function forget(row: CachedMessageRef, isCurrent: () => boolean): Promise<void> {
  const { kind, messageId, channelId } = row, groupId = groupOf(row);
  if (kind === "channel") {
    await completeMessageDeletion(
      [() => useMessageStore.getState().handleMessageDelete({ id: messageId, channel_id: channelId })],
      async () => { await deleteCachedChannelMessage(messageId, channelId, isCurrent); }, isCurrent, { kind, channelId });
    return;
  }
  if (groupId !== null) {
    await completeGroupMessageDeletion(groupId, messageId,
      [() => useGroupDMStore.getState().handleMessageDelete(groupId, messageId)], isCurrent);
    return;
  }
  await completeMessageDeletion(
    [() => useDMStore.getState().handleDMMessageDelete({ id: messageId, dm_channel_id: channelId })],
    async () => { await deleteCachedDMMessage(messageId, channelId, isCurrent); }, isCurrent, { kind, channelId });
}

async function forgetDeleted(asked: CachedMessageRef[], deleted: Set<unknown>, isCurrent: () => boolean): Promise<void> {
  for (const row of asked) {
    if (!deleted.has(row.messageId) || !covered(row)) continue;
    if (!isCurrent()) return;
    try { await forget(row, isCurrent); }
    catch { if (isCurrent()) console.warn("[messages] deleted message cleanup failed"); }
  }
}

async function run(isCurrent: () => boolean, expectedUserId: string): Promise<void> {
  const cached = (await listCachedMessages()).filter(covered);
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

/** Forget the decrypted channel, 1:1 and group messages that were deleted while this
 * device was offline and so never received the deletion event.
 */
export const cleanupDeletedMessages = coalesceCleanup(run, "[messages] deleted message lookup failed");
