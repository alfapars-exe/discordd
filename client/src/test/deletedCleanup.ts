import "fake-indexeddb/auto";
import { IDBFactory } from "fake-indexeddb";
import { vi } from "vitest";
import { getAuthSessionSnapshot, publishAuthGenerationChange, publishAuthOwnerChange } from "../api/authSessionEvents";
import * as storage from "../crypto/keyStorage";
import { useE2EEStore } from "../stores/e2eeStore";
import { useGroupDMStore } from "../stores/groupDMStore";
import type { GroupDM } from "../types/groupDM";

export const row = (messageId: string, dmChannelId: string | null, channelId = "") =>
  ({ messageId, channelId, dmChannelId, content: `text of ${messageId}`, timestamp: 1 });

export const kept = async () => (await storage.getAllCachedMessages()).map((message) => message.messageId).sort();

export function signIn(owner: string, groups: string[] = []) {
  publishAuthOwnerChange(owner);
  publishAuthGenerationChange(getAuthSessionSnapshot().generation + 1);
  useE2EEStore.setState({ localDeviceId: "device", initStatus: "ready" });
  useGroupDMStore.setState({ groupsReady: true, groups: groups.map((id) => ({ id }) as GroupDM) });
}

/** An empty cache with these rows, for a reader whose group list holds "live". */
export async function startCleanupTest(rows: ReturnType<typeof row>[]) {
  await storage.closeDB();
  globalThis.indexedDB = new IDBFactory();
  vi.spyOn(console, "warn").mockImplementation(() => {});
  signIn("reader", ["live"]);
  await storage.cacheDecryptedMessages(rows);
}

export async function endCleanupTest() {
  vi.restoreAllMocks();
  await storage.closeDB();
}

/** Make the cache refuse to delete one message; returns the undo. */
export function refuseToDelete(messageId: string) {
  const original = IDBObjectStore.prototype.delete;
  const hook = vi.spyOn(IDBObjectStore.prototype, "delete").mockImplementation(function (this: IDBObjectStore, key) {
    if (this.name === "messageCache" && key === messageId) throw new DOMException("Synthetic failure", "UnknownError");
    return original.call(this, key);
  });
  return () => hook.mockRestore();
}
