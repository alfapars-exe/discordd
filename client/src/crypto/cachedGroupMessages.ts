import { reserveCachedMessageDeletion } from "./cachedMessageDeletions";
import { getDB } from "./keyDatabase";
import { deleteCachedDMMessage } from "./keyStorage";

export const GROUP_PREFIX = "group:";

/** Group ids with decrypted messages on this device. Reads keys, never text. */
export async function listCachedGroupIds(): Promise<string[]> {
  const db = await getDB();
  const ids: string[] = [];
  const range = IDBKeyRange.bound(GROUP_PREFIX, `${GROUP_PREFIX}\uffff`);
  const tx = db.transaction("messageCache", "readonly");
  let cursor = await tx.store.index("byDMChannel").openKeyCursor(range, "nextunique");
  while (cursor) {
    ids.push((cursor.key as string).slice(GROUP_PREFIX.length));
    cursor = await cursor.continue();
  }
  await tx.done;
  return ids;
}

/** Drops every decrypted message of one group through the single-message
 * deletion, so its journal keeps a concurrent backup restore from bringing
 * them back. One failure does not keep the rest: what remains is found again
 * by the next run.
 */
export async function deleteCachedGroupMessages(groupId: string, isCurrent: () => boolean): Promise<void> {
  const channelId = GROUP_PREFIX + groupId;
  const finish = reserveCachedMessageDeletion("dm", channelId);
  try {
    if (!isCurrent()) return;
    const db = await getDB();
    const messageIds = await db.getAllKeysFromIndex("messageCache", "byDMChannel", channelId);
    const failures: unknown[] = [];
    for (const messageId of messageIds) {
      if (!isCurrent()) return;
      try { await deleteCachedDMMessage(messageId as string, channelId, isCurrent); }
      catch (error) { failures.push(error); }
    }
    if (failures.length) throw new AggregateError(failures, "group_message_cleanup_failed");
  } finally { finish(); }
}

export type CachedMessageRef = { kind: "channel" | "dm"; messageId: string; channelId: string };

/** Every decrypted message on this device, with its cache channel ("group:<id>"
 * for a group). Reads keys, never text. A direct message has "" as its server
 * channel, and a channel message has no entry in the other index.
 */
export async function listCachedMessages(): Promise<CachedMessageRef[]> {
  const db = await getDB();
  const rows: CachedMessageRef[] = [];
  const tx = db.transaction("messageCache", "readonly");
  for (const [kind, index] of [["dm", "byDMChannel"], ["channel", "byChannel"]] as const) {
    let cursor = await tx.store.index(index).openKeyCursor(IDBKeyRange.lowerBound("", true));
    while (cursor) {
      rows.push({ kind, messageId: cursor.primaryKey as string, channelId: cursor.key as string });
      cursor = await cursor.continue();
    }
  }
  await tx.done;
  return rows;
}
