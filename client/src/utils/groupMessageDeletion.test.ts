import "fake-indexeddb/auto";
import { IDBFactory } from "fake-indexeddb";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { getAuthSessionSnapshot, publishAuthGenerationChange, publishAuthOwnerChange } from "../api/authSessionEvents";
import { getAuthGeneration } from "../api/client";
import * as api from "../api/groupDM";
import { encryptGroupDMMessage } from "../crypto/dmEncryption";
import * as storage from "../crypto/keyStorage";
import { handleDMEvent } from "../hooks/ws/dmEventHandlers";
import { useAuthStore } from "../stores/authStore";
import { useE2EEStore } from "../stores/e2eeStore";
import { useGroupDMStore } from "../stores/groupDMStore";
import type { WSMessage } from "../types";
import type { GroupDM, GroupDMMessage } from "../types/groupDM";

vi.mock("../api/groupDM", async (original) => ({
  ...await original<typeof import("../api/groupDM")>(), deleteGroupDMMessage: vi.fn(), editGroupDMMessage: vi.fn(),
}));
vi.mock("../crypto/dmEncryption", async (original) => ({
  ...await original<typeof import("../crypto/dmEncryption")>(), encryptGroupDMMessage: vi.fn(async () => []),
}));

const event = { op: "group_dm_message_delete", d: { group_id: "g1", id: "gone" } } as WSMessage;
const row = (messageId: string, dmChannelId: string) =>
  ({ messageId, channelId: "", dmChannelId, content: `text of ${messageId}`, timestamp: 1 });
const cached = async () => (await storage.getAllCachedMessages()).map((message) => message.messageId).sort();
const message = (id: string) => ({
  id, group_id: "g1", user_id: "me", content: "old", ciphertext: "c", sender_device_id: "device",
  key_epoch: 1, created_at: "2026-01-01T00:00:00Z",
}) as GroupDMMessage;
const group = (keyEpoch = 1) => ({ id: "g1", key_epoch: keyEpoch, members: [{ id: "me" }], unread_count: 0 }) as GroupDM;

function signIn(owner: string) {
  useAuthStore.setState({ user: { id: owner } as never });
  publishAuthOwnerChange(owner);
  publishAuthGenerationChange(getAuthGeneration());
  useE2EEStore.setState({ localDeviceId: "device", initStatus: "ready" });
  useGroupDMStore.setState({
    ownerId: owner, authGeneration: getAuthGeneration(), groupsReady: true,
    groups: [group()], messages: { g1: [message("gone"), message("kept")] },
  });
}

beforeEach(async () => {
  await storage.closeDB(); globalThis.indexedDB = new IDBFactory();
  vi.mocked(api.deleteGroupDMMessage).mockReset().mockResolvedValue({ success: true });
  vi.mocked(api.editGroupDMMessage).mockReset();
  signIn("nobody"); signIn("me");
  await storage.cacheDecryptedMessages([row("gone", "group:g1"), row("kept", "group:g1")]);
});
afterEach(async () => { vi.restoreAllMocks(); await storage.closeDB(); });

const shown = () => useGroupDMStore.getState().messages.g1.map((item) => item.id);

it("drops the decrypted text when another member's deletion arrives", async () => {
  await handleDMEvent(event);
  expect(shown()).toEqual(["kept"]);
  expect(await cached()).toEqual(["kept"]);
});

it("drops the decrypted text after this account deletes the message", async () => {
  expect(await useGroupDMStore.getState().removeMessage("g1", "gone")).toBe(true);
  expect(shown()).toEqual(["kept"]);
  expect(await cached()).toEqual(["kept"]);
});

it("keeps everything when the server refuses the deletion", async () => {
  vi.mocked(api.deleteGroupDMMessage).mockResolvedValue({ success: false, error: "forbidden" });
  expect(await useGroupDMStore.getState().removeMessage("g1", "gone")).toBe(false);
  expect(shown()).toEqual(["gone", "kept"]);
  expect(await cached()).toEqual(["gone", "kept"]);
});

it("does not touch a message of another conversation with the same id", async () => {
  await storage.cacheDecryptedMessages([row("gone", "group:g2")]);
  await handleDMEvent(event);
  expect(await cached()).toEqual(["gone", "kept"]);
});

it("cleans up even if the group is rekeyed while the request is in flight", async () => {
  vi.mocked(api.deleteGroupDMMessage).mockImplementation(async () => {
    useGroupDMStore.setState({ groups: [group(2)] });
    return { success: true };
  });
  await useGroupDMStore.getState().removeMessage("g1", "gone");
  expect(await cached()).toEqual(["kept"]);
});

it("leaves a session that replaced the deleting one alone", async () => {
  vi.mocked(api.deleteGroupDMMessage).mockImplementation(async () => {
    publishAuthGenerationChange(getAuthSessionSnapshot().generation + 1);
    return { success: true };
  });
  const remove = vi.spyOn(storage, "deleteCachedDMMessage");
  expect(await useGroupDMStore.getState().removeMessage("g1", "gone")).toBe(false);
  expect(remove).not.toHaveBeenCalled();
});

it("reports the deletion as done when the local cleanup fails", async () => {
  vi.spyOn(storage, "deleteCachedDMMessage").mockRejectedValue(new Error("private detail"));
  const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
  expect(await useGroupDMStore.getState().removeMessage("g1", "gone")).toBe(true);
  expect(warn).toHaveBeenCalledExactlyOnceWith("[groupDM] deleted message cache cleanup failed");
});

it("does not cache the text again when an edit receipt arrives after the deletion", async () => {
  vi.mocked(encryptGroupDMMessage).mockResolvedValue([]);
  vi.mocked(api.editGroupDMMessage).mockImplementation(async () => {
    await handleDMEvent(event);
    return { success: true, data: message("gone") };
  });
  await useGroupDMStore.getState().edit("g1", "gone", "edited text");
  expect(api.editGroupDMMessage).toHaveBeenCalledOnce();
  expect(shown()).toEqual(["kept"]);
  expect(await cached()).toEqual(["kept"]);
});
