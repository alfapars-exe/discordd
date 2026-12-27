import "fake-indexeddb/auto";
import { IDBFactory } from "fake-indexeddb";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { getAuthSessionSnapshot, publishAuthGenerationChange, publishAuthOwnerChange } from "../api/authSessionEvents";
import { listDeletedGroupDMs } from "../api/groupDM";
import { deleteCachedGroupMessages, listCachedGroupIds } from "../crypto/cachedGroupMessages";
import * as storage from "../crypto/keyStorage";
import { useE2EEStore } from "../stores/e2eeStore";
import { useGroupDMStore } from "../stores/groupDMStore";
import type { GroupDM } from "../types/groupDM";
import { cleanupDeletedGroups } from "./deletedGroupCleanup";

vi.mock("../api/groupDM", async (original) => ({ ...await original<typeof import("../api/groupDM")>(), listDeletedGroupDMs: vi.fn() }));
const lookup = vi.mocked(listDeletedGroupDMs);
type Answer = Awaited<ReturnType<typeof listDeletedGroupDMs>>;
const answer = (ids: unknown) => ({ success: true, data: { deleted_group_ids: ids } }) as Answer;

const row = (messageId: string, dmChannelId: string | null, channelId = "") =>
  ({ messageId, channelId, dmChannelId, content: `text of ${messageId}`, timestamp: 1 });
const kept = async () => (await storage.getAllCachedMessages()).map((message) => message.messageId).sort();
const ALL = ["ch", "dm", "g1", "g2", "h1", "l1"];

function signIn(owner: string, groups: string[] = []) {
  publishAuthOwnerChange(owner);
  publishAuthGenerationChange(getAuthSessionSnapshot().generation + 1);
  useE2EEStore.setState({ localDeviceId: "device", initStatus: "ready" });
  useGroupDMStore.setState({ groupsReady: true, groups: groups.map((id) => ({ id }) as GroupDM) });
}

beforeEach(async () => {
  await storage.closeDB(); globalThis.indexedDB = new IDBFactory();
  lookup.mockReset();
  vi.spyOn(console, "warn").mockImplementation(() => {});
  signIn("reader", ["live"]);
  await storage.cacheDecryptedMessages([
    row("g1", "group:gone"), row("g2", "group:gone"), row("h1", "group:here"), row("l1", "group:live"),
    row("dm", "gone"), row("ch", null, "gone"),
  ]);
});
afterEach(async () => { vi.restoreAllMocks(); await storage.closeDB(); });

it("forgets a deleted group and keeps groups this account only left", async () => {
  lookup.mockResolvedValue(answer(["gone"]));
  await cleanupDeletedGroups();
  expect(lookup).toHaveBeenCalledOnce();
  expect(lookup.mock.calls[0][0]).toEqual(["gone", "here"]);
  expect(lookup.mock.calls[0][1]?.expectedUserId).toBe("reader");
  expect(await kept()).toEqual(["ch", "dm", "h1", "l1"]);
  expect(await listCachedGroupIds()).toEqual(["here", "live"]);
});

it("forgets only groups it asked about", async () => {
  lookup.mockResolvedValue(answer(["live", "dm", "elsewhere"]));
  await cleanupDeletedGroups();
  expect(await kept()).toEqual(ALL);
});

it.each<[string, Answer]>([
  ["an older server's 404", { success: false, error: "not found" }],
  ["an error that still names groups", { success: false, data: { deleted_group_ids: ["gone"] } }],
  ["no data", { success: true }],
  ["null ids", answer(null)],
  ["text instead of a list", answer("gone")],
])("keeps everything on %s", async (_name, response) => {
  lookup.mockResolvedValue(response);
  await cleanupDeletedGroups();
  expect(lookup).toHaveBeenCalled();
  expect(await kept()).toEqual(ALL);
});

it("keeps everything when the request throws, and asks again next time", async () => {
  lookup.mockRejectedValueOnce(new Error("offline"));
  await cleanupDeletedGroups();
  expect(await kept()).toEqual(ALL);
  lookup.mockResolvedValue(answer(["gone"]));
  await cleanupDeletedGroups();
  expect(await kept()).toEqual(["ch", "dm", "h1", "l1"]);
});

it("does nothing in a replacement account when the answer arrives late", async () => {
  let finish!: (value: Answer) => void;
  lookup.mockReturnValueOnce(new Promise((resolve) => { finish = resolve; }));
  const running = cleanupDeletedGroups();
  await vi.waitFor(() => expect(lookup).toHaveBeenCalled());
  signIn("replacement");
  await storage.cacheDecryptedMessages([row("other", "group:gone")]);
  finish(answer(["gone"]));
  await running;
  expect(await kept()).toEqual(["other"]);
  signIn("reader", ["live"]);
  expect(await kept()).toEqual(ALL);
});

it("keeps a group that joined the list while the server was answering", async () => {
  lookup.mockImplementation(async () => {
    useGroupDMStore.setState({ groups: [{ id: "live" }, { id: "gone" }] as GroupDM[] });
    return answer(["gone"]);
  });
  await cleanupDeletedGroups();
  expect(await kept()).toEqual(ALL);
});

it("asks nothing before the group list and the keys are ready, or with nothing to ask", async () => {
  useGroupDMStore.setState({ groupsReady: false });
  await cleanupDeletedGroups();
  useGroupDMStore.setState({ groupsReady: true, groups: ["live", "gone", "here"].map((id) => ({ id }) as GroupDM) });
  await cleanupDeletedGroups();
  useGroupDMStore.setState({ groups: [] });
  useE2EEStore.setState({ initStatus: "initializing" });
  await cleanupDeletedGroups();
  expect(lookup).not.toHaveBeenCalled();
});

it("asks in batches the server accepts and leaves out ids it would refuse", async () => {
  await storage.cacheDecryptedMessages([
    ...Array.from({ length: 120 }, (_, i) => row(`m${i}`, `group:b${i}`)), row("odd", "group:a b"),
  ]);
  lookup.mockImplementation(async (ids) => answer(ids.filter((id) => id.startsWith("b"))));
  await cleanupDeletedGroups();
  expect(lookup.mock.calls.map(([ids]) => ids.length)).toEqual([100, 22]);
  expect(await kept()).toEqual([...ALL, "odd"].sort());
});

it("runs once more for calls made during a run", async () => {
  lookup.mockResolvedValue(answer([]));
  await Promise.all([cleanupDeletedGroups(), cleanupDeletedGroups(), cleanupDeletedGroups()]);
  expect(lookup).toHaveBeenCalledTimes(2);
});

it("deletes the rest when one message cannot be deleted, and hides that one", async () => {
  const original = IDBObjectStore.prototype.delete;
  const hook = vi.spyOn(IDBObjectStore.prototype, "delete").mockImplementation(function (this: IDBObjectStore, key) {
    if (this.name === "messageCache" && key === "g1") throw new DOMException("Synthetic failure", "UnknownError");
    return original.call(this, key);
  });
  await expect(deleteCachedGroupMessages("gone", () => true)).rejects.toThrow("group_message_cleanup_failed");
  hook.mockRestore();
  expect(await kept()).toEqual(["ch", "dm", "h1", "l1"]);
  // Its row is still there, so the next run finds the group again.
  expect(await listCachedGroupIds()).toContain("gone");
});
