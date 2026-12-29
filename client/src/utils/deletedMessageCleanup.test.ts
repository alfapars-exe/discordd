import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { listDeletedMessages } from "../api/groupDM";
import * as storage from "../crypto/keyStorage";
import { useDMStore } from "../stores/dmStore";
import { useGroupDMStore } from "../stores/groupDMStore";
import { useMessageStore } from "../stores/messageStore";
import type { DMMessage, Message } from "../types";
import type { GroupDMMessage } from "../types/groupDM";
import { endCleanupTest, kept, refuseToDelete, row, signIn, startCleanupTest } from "../test/deletedCleanup";
import { cleanupDeletedMessages } from "./deletedMessageCleanup";

vi.mock("../api/groupDM", async (original) => ({ ...await original<typeof import("../api/groupDM")>(), listDeletedMessages: vi.fn() }));
const lookup = vi.mocked(listDeletedMessages);
type Answer = Awaited<ReturnType<typeof listDeletedMessages>>;
const answer = (ids: unknown) => ({ success: true, data: { deleted_message_ids: ids } }) as Answer;

const ALL = ["c1", "c2", "d1", "d2", "g1", "g2", "l1"];

beforeEach(async () => {
  lookup.mockReset();
  await startCleanupTest([
    row("d1", "dm"), row("d2", "dm"), row("g1", "group:live"), row("g2", "group:live"),
    row("l1", "group:left"), row("c1", null, "channel"), row("c2", null, "channel"),
  ]);
});
afterEach(endCleanupTest);

it("forgets messages deleted while offline, on disk and on screen", async () => {
  useDMStore.setState({ messagesByChannel: { dm: [{ id: "d1" }, { id: "d2" }] as DMMessage[] } });
  useGroupDMStore.setState({ messages: { live: [{ id: "g1" }, { id: "g2" }] as GroupDMMessage[] } });
  for (const id of ["c1", "c2"]) useMessageStore.getState().handleMessageCreate({ id, channel_id: "channel" } as Message);
  lookup.mockResolvedValue(answer(["c1", "d1", "g1"]));
  await cleanupDeletedMessages();
  expect(lookup).toHaveBeenCalledOnce();
  expect(lookup.mock.calls[0][1]?.expectedUserId).toBe("reader");
  expect(await kept()).toEqual(["c2", "d2", "g2", "l1"]);
  expect(useMessageStore.getState().messagesByChannel.channel.map((m) => m.id)).toEqual(["c2"]);
  expect(useDMStore.getState().messagesByChannel.dm.map((m) => m.id)).toEqual(["d2"]);
  expect(useGroupDMStore.getState().messages.live.map((m) => m.id)).toEqual(["g2"]);
});

it("never asks about a group this account left, and drops only what it asked about", async () => {
  lookup.mockResolvedValue(answer(["l1", "elsewhere"]));
  await cleanupDeletedMessages();
  expect([...lookup.mock.calls[0][0]].sort()).toEqual(["c1", "c2", "d1", "d2", "g1", "g2"]);
  expect(await kept()).toEqual(ALL);
});

it.each<[string, Answer]>([
  ["an older server", { success: false, error: "Method Not Allowed" }],
  ["an error that still names messages", { success: false, data: { deleted_message_ids: ["d1"] } }],
  ["no data", { success: true }],
  ["null ids", answer(null)],
  ["text instead of a list", answer("d1")],
])("keeps everything on %s", async (_name, response) => {
  lookup.mockResolvedValue(response);
  await cleanupDeletedMessages();
  expect(lookup).toHaveBeenCalledOnce();
  expect(await kept()).toEqual(ALL);
});

it("keeps everything when the request throws, and asks again next time", async () => {
  lookup.mockRejectedValueOnce(new Error("offline"));
  await cleanupDeletedMessages();
  expect(await kept()).toEqual(ALL);
  lookup.mockResolvedValue(answer(["d1"]));
  await cleanupDeletedMessages();
  expect(await kept()).toEqual(ALL.filter((id) => id !== "d1"));
});

it("does nothing in a replacement account when the answer arrives late", async () => {
  let finish!: (value: Answer) => void;
  lookup.mockReturnValueOnce(new Promise((resolve) => { finish = resolve; }));
  const running = cleanupDeletedMessages();
  await vi.waitFor(() => expect(lookup).toHaveBeenCalled());
  signIn("replacement");
  await storage.cacheDecryptedMessages([row("d1", "dm")]);
  finish(answer(["d1"]));
  await running;
  expect(await kept()).toEqual(["d1"]);
  signIn("reader", ["live"]);
  expect(await kept()).toEqual(ALL);
});

it("keeps a group's messages when the group was left while the server was answering", async () => {
  lookup.mockImplementation(async () => {
    useGroupDMStore.setState({ groups: [] });
    return answer(["g1", "d1"]);
  });
  await cleanupDeletedMessages();
  expect(await kept()).toEqual(ALL.filter((id) => id !== "d1"));
});

it("goes on when one message cannot be deleted", async () => {
  const allowDeletes = refuseToDelete("d1");
  lookup.mockResolvedValue(answer(["c1", "d1", "d2", "g1"]));
  await cleanupDeletedMessages();
  allowDeletes();
  expect(await kept()).toEqual(["c2", "g2", "l1"]);
});

it("asks in batches the server accepts and leaves out ids it would refuse", async () => {
  await storage.cacheDecryptedMessages([...Array.from({ length: 600 }, (_, i) => row(`m${i}`, "dm")), row("a b", "dm")]);
  lookup.mockImplementation(async (ids) => answer(ids.filter((id) => id.startsWith("m"))));
  await cleanupDeletedMessages();
  expect(lookup.mock.calls.map(([ids]) => ids.length)).toEqual([500, 106]);
  expect(await kept()).toEqual([...ALL, "a b"].sort());
});
