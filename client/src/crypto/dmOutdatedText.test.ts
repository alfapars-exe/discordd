import "fake-indexeddb/auto";
import { beforeEach, expect, it, vi } from "vitest";
vi.mock("./signalProtocol", async original => ({ ...await original<typeof import("./signalProtocol")>(), decryptMessage: vi.fn() }));
import { publishAuthOwnerChange } from "../api/authSessionEvents";
import { handleDMEvent } from "../hooks/ws/dmEventHandlers";
import { useAuthStore } from "../stores/authStore";
import { useDMStore } from "../stores/dmStore";
import { useE2EEStore } from "../stores/e2eeStore";
import type { DMChannelWithUser, DMMessage, User } from "../types";
import { decryptDMMessages } from "./dmEncryption";
import { cacheDMMessage } from "./dmMessageCache";
import { cacheDecryptedMessage, closeDB, getAllCachedMessages, getCachedDecryptedMessage } from "./keyStorage";
import { decryptMessage } from "./signalProtocol";

const envelope = (text: string) => JSON.stringify([{ recipient_device_id: "d1", ciphertext: JSON.stringify(text) }]);
const message = (id = "m1", more: Partial<DMMessage> = {}) => ({ id, dm_channel_id: "dm", user_id: "peer", content: null, encryption_version: 1, ciphertext: envelope("first"), sender_device_id: "d2", e2ee_metadata: null, edited_at: null, created_at: "2026-01-01T00:00:00Z", attachments: [], reactions: [], ...more }) as unknown as DMMessage;
const edited = (more: Partial<DMMessage> = {}) => message("m1", { ciphertext: envelope("second"), edited_at: "2026-01-02T00:00:00Z", ...more });
const keep = (one: DMMessage, content = `secret ${one.id}`) => cacheDMMessage(one, { content, file_keys: [{ key: "file key" } as never] }, () => true);
const live = (d: DMMessage, current = () => true) => handleDMEvent({ op: "dm_message_update", d } as never, current);
const kept = async () => (await getAllCachedMessages()).map(row => `${row.messageId}:${row.content}`).sort();
let account = 0;

beforeEach(async () => {
  vi.mocked(decryptMessage).mockReset().mockRejectedValue(new Error("no key"));
  await closeDB();
  const id = `outdated-owner-${++account}`;
  publishAuthOwnerChange(id);
  useAuthStore.setState({ user: { id } as User });
  useE2EEStore.setState({ localDeviceId: "d1", initStatus: "ready" });
  const last_message = { id: "m1", user_id: "peer", content: "secret m1", encryption_version: 1 };
  useDMStore.setState({ channels: [{ id: "dm", e2ee_enabled: true, other_user: { id: "peer" }, last_message } as unknown as DMChannelWithUser], messagesByChannel: { dm: [message("m1", { content: "secret m1" })] } });
});

it("forgets the old text after an edit that cannot be read here", async () => {
  await keep(message()); await keep(message("m2"));
  await live(edited());
  expect(await kept()).toEqual(["m2:secret m2"]);
  expect(useDMStore.getState().messagesByChannel.dm[0].content).toBeNull();
  expect(useDMStore.getState().channels[0].last_message?.content).toBeNull();
});
it("forgets it too when this device was not addressed", async () => {
  await keep(message());
  await live(edited({ ciphertext: "[]" }));
  expect(await kept()).toEqual([]);
});
it("forgets the old text when a page loaded later has such an edit", async () => {
  await keep(message()); await keep(message("m2"));
  const page = await decryptDMMessages([edited(), message("m2")]);
  expect(page.map(one => one.content)).toEqual([null, "secret m2"]);
  expect(await kept()).toEqual(["m2:secret m2"]);
});
it("replaces the old text by an edit it can read, also in the preview", async () => {
  await keep(message());
  vi.mocked(decryptMessage).mockResolvedValue(JSON.stringify({ content: "new words" }));
  await live(edited());
  await vi.waitFor(async () => expect(await kept()).toEqual(["m1:new words"]));
  expect(useDMStore.getState().channels[0].last_message?.content).toBe("new words");
});
it("keeps the text of the version it has, whatever else fails", async () => {
  await keep(edited(), "second");
  await decryptDMMessages([edited({ attachments: [{ id: "file" }] as DMMessage["attachments"] })]);
  await decryptDMMessages([message("m2")]);
  await live(edited());
  expect(await kept()).toEqual(["m1:second"]);
});
it("keeps a newer text when an older edit is delivered again", async () => {
  await keep(edited({ ciphertext: envelope("third"), edited_at: "2026-01-03T00:00:00Z" }), "third");
  await live(edited());
  expect(await kept()).toEqual(["m1:third"]);
});
it("drops a text of unknown version on a live edit, but not for a page: it may be the current one", async () => {
  await cacheDecryptedMessage({ messageId: "m1", channelId: "", dmChannelId: "dm", content: "legacy", timestamp: 1 });
  await decryptDMMessages([edited()]);
  expect(await kept()).toEqual(["m1:legacy"]);
  await live(edited());
  expect(await kept()).toEqual([]);
});
it("leaves another conversation, and a session that ended, alone", async () => {
  await keep(message("m1", { dm_channel_id: "other" }));
  await live(edited());
  expect(await getCachedDecryptedMessage("m1")).not.toBeNull();
  await keep(message());
  await live(edited(), () => false);
  expect(await kept()).toEqual(["m1:secret m1"]);
});
