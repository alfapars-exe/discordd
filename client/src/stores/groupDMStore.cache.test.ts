import "fake-indexeddb/auto";
import { beforeEach, expect, it, vi } from "vitest";
vi.mock("../api/groupDM", () => ({ listGroupDMMessages: vi.fn(), getGroupDMMessagesAround: vi.fn(), deleteGroupDMMessage: vi.fn(), editGroupDMMessage: vi.fn() }));
vi.mock("../crypto/signalProtocol", async original => ({ ...await original<typeof import("../crypto/signalProtocol")>(), decryptMessage: vi.fn(async () => { throw new Error("no key") }) }));
vi.mock("../crypto/dmEncryption", async original => ({ ...await original<typeof import("../crypto/dmEncryption")>(), encryptGroupDMMessage: vi.fn() }));
import * as api from "../api/groupDM";
import { encryptGroupDMMessage } from "../crypto/dmEncryption";
import { getAuthGeneration } from "../api/client";
import { publishAuthOwnerChange } from "../api/authSessionEvents";
import { cacheGroupMessage } from "../crypto/groupMessageCache";
import { closeDB, getAllCachedMessages, getCachedDecryptedMessage } from "../crypto/keyStorage";
import { handleDMEvent } from "../hooks/ws/dmEventHandlers";
import type { GroupDM, GroupDMMessage } from "../types/groupDM";
import type { User } from "../types";
import { useAuthStore } from "./authStore";
import { useE2EEStore } from "./e2eeStore";
import { useGroupDMStore } from "./groupDMStore";

const store = () => useGroupDMStore.getState();
const message = (n: number, more: Partial<GroupDMMessage> = {}) => ({ id: `m${n}`, group_id: "g1", user_id: "peer", content: null, encryption_version: 1, ciphertext: `[${n}]`, sender_device_id: "d2", e2ee_metadata: null, key_epoch: 1, reply_to_id: null, edited_at: null, created_at: "2026-01-01T00:00:00Z", source_sequence: String(n), reactions: [], attachments: [], ...more }) as GroupDMMessage;
const pages = (from: number, count: number) => Array.from({ length: count }, (_, i) => message(from + i));
const keep = (...list: GroupDMMessage[]) => Promise.all(list.map(m => cacheGroupMessage(m, { content: `secret ${m.id}`, file_keys: [{ key: "file key" } as never] }, () => true)));
const kept = async () => (await getAllCachedMessages()).filter(row => row.content).map(row => row.messageId).sort();
const answer = (messages: GroupDMMessage[]) => vi.mocked(api.listGroupDMMessages).mockResolvedValueOnce({ success: true, data: { messages } });
const deletedElsewhere = (id: string) => handleDMEvent({ op: "group_dm_message_delete", d: { group_id: "g1", id } } as never, () => true);
let account = 0;

beforeEach(async () => {
  vi.clearAllMocks();
  await closeDB();
  const id = `cache-owner-${++account}`;
  publishAuthOwnerChange(id);
  useAuthStore.setState({ user: { id } as User });
  useE2EEStore.setState({ localDeviceId: "d1", initStatus: "ready" });
  useGroupDMStore.setState({ ownerId: id, authGeneration: getAuthGeneration(), groupsReady: true, restoreStatus: "ready", messages: {}, hasMoreByGroup: {}, hasMoreAfterByGroup: {}, groups: [{ id: "g1", key_epoch: 1, members: [{ id }, { id: "peer" }], unread_count: 0 } as GroupDM] });
});

it("forgets the text and file keys of a message that is deleted by someone", async () => {
  await keep(message(1), message(2));
  await deletedElsewhere("m1");
  expect(await getCachedDecryptedMessage("m1")).toBeNull();
  expect(await kept()).toEqual(["m2"]);
});
it("forgets a message deleted here, but not when the server refuses", async () => {
  await keep(message(1));
  vi.mocked(api.deleteGroupDMMessage).mockResolvedValueOnce({ success: false, error: "no" });
  expect(await store().removeMessage("g1", "m1")).toBe(false);
  expect(await kept()).toEqual(["m1"]);
  vi.mocked(api.deleteGroupDMMessage).mockResolvedValueOnce({ success: true });
  expect(await store().removeMessage("g1", "m1")).toBe(true);
  expect(await kept()).toEqual([]);
});
it("leaves another conversation's record with the same id alone", async () => {
  await keep(message(1, { group_id: "g2" }));
  await deletedElsewhere("m1");
  expect(await kept()).toEqual(["m1"]);
});
it("forgets what the newest page no longer has, only as far as that page reaches", async () => {
  await keep(message(5), message(120), message(170));
  answer(pages(100, 50).filter(m => m.id !== "m120").concat(message(150)));
  expect(await store().fetchMessages("g1")).toBe(true);
  expect(await kept()).toEqual(["m5"]);
});
it("keeps a message that was stored while the page was on its way", async () => {
  vi.mocked(api.listGroupDMMessages).mockImplementationOnce(async () => {
    await new Promise(resolve => setTimeout(resolve, 20));
    await keep(message(3));
    return { success: true, data: { messages: [message(1)] } };
  });
  await store().fetchMessages("g1");
  expect(await kept()).toEqual(["m3"]);
});
it("forgets what an older page no longer has, but nothing when its anchor is gone", async () => {
  await keep(message(5), message(60), message(170));
  useGroupDMStore.setState({ messages: { g1: [message(100)] }, hasMoreByGroup: { g1: true } });
  answer([]);
  await store().fetchOlderMessages("g1");
  expect(await kept()).toEqual(["m170", "m5", "m60"]);
  useGroupDMStore.setState({ hasMoreByGroup: { g1: true } });
  answer(pages(49, 51).filter(m => m.id !== "m60"));
  await store().fetchOlderMessages("g1");
  expect(await kept()).toEqual(["m170", "m5"]);
});
it("forgets what a window around one message no longer has", async () => {
  await keep(message(5), message(21), message(90));
  vi.mocked(api.getGroupDMMessagesAround).mockResolvedValueOnce({ success: true, data: { messages: [message(20), message(22), message(23)], has_more: true, has_more_after: true } });
  expect(await store().fetchMessagesAround("g1", "m22")).toBe(true);
  expect(await kept()).toEqual(["m5", "m90"]);
});
it("forgets everything a search through the whole group did not meet", async () => {
  await keep(message(5), message(120), message(260));
  answer(pages(100, 100).filter(m => m.id !== "m120").concat(message(200)));
  answer([message(4), message(6)]);
  await store().searchMessages("g1", "");
  expect(await kept()).toEqual([]);
});
it("keeps no old text after an edit it cannot read, whatever part of the group is open", async () => {
  const edited = (n: number) => message(n, { ciphertext: "[]", edited_at: "2026-01-02T00:00:00Z" });
  await keep(message(1), message(2));
  await store().handleMessageUpdate(edited(1));
  expect(await kept()).toEqual(["m2"]);
  expect(store().messages.g1[0]).toMatchObject({ content: null, decryption_error: "version_unavailable" });
  answer([edited(1)]);
  useGroupDMStore.setState({ messages: {} });
  await store().fetchMessages("g1");
  expect(store().messages.g1[0].decryption_error).toBe("version_unavailable");
  await keep(message(2));
  useGroupDMStore.setState({ messages: { g1: [] }, hasMoreAfterByGroup: { g1: true } });
  await store().handleMessageUpdate(edited(2));
  expect(await kept()).toEqual([]);
  expect(store().messages.g1).toEqual([]);
});
it("does not keep the text of an edit when the message is deleted meanwhile", async () => {
  await keep(message(1));
  useGroupDMStore.setState({ messages: { g1: [message(1, { user_id: useAuthStore.getState().user!.id, content: "secret m1" })] } });
  vi.mocked(encryptGroupDMMessage).mockResolvedValueOnce([]);
  vi.mocked(api.editGroupDMMessage).mockImplementationOnce(async () => {
    await deletedElsewhere("m1");
    return { success: true, data: message(1, { edited_at: "2026-01-02T00:00:00Z" }) };
  });
  await store().edit("g1", "m1", "new secret");
  expect(api.editGroupDMMessage).toHaveBeenCalled();
  expect(await kept()).toEqual([]);
});
