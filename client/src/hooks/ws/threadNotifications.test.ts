import { beforeEach, expect, it, vi } from "vitest";
import { clearTokens } from "../../api/client";
import { publishAuthOwnerChange } from "../../api/authSessionEvents";
import { getThread } from "../../api/threads";
import { useAuthStore } from "../../stores/authStore";
import { useChannelStore } from "../../stores/channelStore";
import { useMessageStore } from "../../stores/messageStore";
import { useReadStateStore } from "../../stores/readStateStore";
import { useServerStore } from "../../stores/serverStore";
import { useThreadStore } from "../../stores/threadStore";
import { useUIStore } from "../../stores/uiStore";
import { showNotification } from "../../utils/notifications";
import type { CategoryWithChannels, Channel, Message, WSMessage } from "../../types";
import { handleChannelEvent } from "./channelEventHandlers";

vi.mock("../../utils/notifications", () => ({ showNotification: vi.fn() }));
vi.mock("../../utils/sounds", () => ({ playNotificationSound: vi.fn() }));
vi.mock("../../api/threads", () => ({ getThread: vi.fn(), listThreads: vi.fn() }));

const thread = { id: "thread", name: "Topic", type: "thread", parent_channel_id: "parent" } as Channel;
const tree = (...ids: string[]) => [{ channels: ids.map((id) => ({ id, type: "text" })) }] as CategoryWithChannels[];
const arrive = (channelId: string) => handleChannelEvent({ op: "message_create", server_id: "server", d: {
  id: `in-${channelId}`, channel_id: channelId, server_id: "server", user_id: "peer", content: "hello",
  edited_at: null, created_at: "2026-10-25T00:00:00Z", author: { id: "peer", username: "Peer" },
} as Message } as WSMessage);
const eligible = () => vi.mocked(showNotification).mock.calls.at(-1)![0].isStillEligible!();

beforeEach(() => {
  vi.clearAllMocks();
  clearTokens();
  publishAuthOwnerChange(null);
  publishAuthOwnerChange("me");
  useAuthStore.setState({ user: { id: "me" } as never });
  useMessageStore.setState({ messagesByChannel: {} });
  useReadStateStore.setState({ unreadCounts: {} });
  useServerStore.setState({ servers: [{ id: "server", name: "Server", icon_url: null }], activeServerId: "server", mutedServerIds: new Set() } as never);
  useChannelStore.setState({ mutedChannelIds: new Set(), categoriesByServer: { server: tree("parent") } });
  useUIStore.setState({ destination: { type: "friends", channelId: "friends", label: "" } });
});

it("announces a message of a known thread until its parent channel is lost", async () => {
  useThreadStore.getState().remember(thread, "server");
  await arrive("thread");
  expect(eligible()).toBe(true);
  expect(getThread).not.toHaveBeenCalled();
  useChannelStore.setState({ categoriesByServer: { server: tree("elsewhere") } });
  expect(eligible()).toBe(false);
});

it("loads a thread this session has not seen before announcing its message", async () => {
  vi.mocked(getThread).mockResolvedValue({ success: true, data: thread });
  await arrive("thread");
  await vi.waitFor(() => expect(showNotification).toHaveBeenCalledOnce());
  expect(getThread).toHaveBeenCalledWith("server", "thread", expect.anything());
  expect(eligible()).toBe(true);
});

it("does not announce a thread or a channel that may not be opened", async () => {
  vi.mocked(getThread).mockResolvedValue({ success: false, error: "forbidden" });
  await arrive("thread");
  await vi.waitFor(() => expect(showNotification).toHaveBeenCalledOnce());
  expect(eligible()).toBe(false);
  await arrive("parent");
  expect(eligible()).toBe(true);
  useChannelStore.setState({ categoriesByServer: { server: tree() } });
  expect(eligible()).toBe(false);
});
