import { act, renderHook } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import { useAuthStore } from "../stores/authStore";
import { useE2EEStore } from "../stores/e2eeStore";
import { useGroupDMStore } from "../stores/groupDMStore";
import type { GroupDM } from "../types/groupDM";
import { cleanupDeletedGroups } from "../utils/deletedGroupCleanup";
import { cleanupDeletedMessages } from "../utils/deletedMessageCleanup";
import { useDeletedGroupCleanup } from "./useDeletedGroupCleanup";

vi.mock("../utils/deletedGroupCleanup", () => ({ cleanupDeletedGroups: vi.fn(async () => {}) }));
vi.mock("../utils/deletedMessageCleanup", () => ({ cleanupDeletedMessages: vi.fn(async () => {}) }));
const messages = vi.mocked(cleanupDeletedMessages);
const cleanup = vi.mocked(cleanupDeletedGroups);
const group = (id: string, unread = 0) => ({ id, unread_count: unread }) as GroupDM;

beforeEach(() => {
  cleanup.mockClear();
  messages.mockClear();
  useAuthStore.setState({ user: { id: "reader" } as NonNullable<ReturnType<typeof useAuthStore.getState>["user"]> });
  useE2EEStore.setState({ localDeviceId: "device", initStatus: "initializing" });
  useGroupDMStore.setState({ groups: [group("a"), group("b")], groupsReady: false });
});

it("waits for the connection, the keys and the group list", () => {
  const { rerender } = renderHook(({ on }) => useDeletedGroupCleanup(on), { initialProps: { on: false } });
  act(() => useE2EEStore.setState({ initStatus: "ready" }));
  act(() => useGroupDMStore.setState({ groupsReady: true }));
  expect(cleanup).not.toHaveBeenCalled();
  expect(messages).not.toHaveBeenCalled();
  rerender({ on: true });
  expect(cleanup).toHaveBeenCalledTimes(1);
  expect(messages).toHaveBeenCalledTimes(1);
});

it("runs again on reconnect, after a restore and when a group leaves the list, not for unread counts", () => {
  useE2EEStore.setState({ initStatus: "ready" });
  useGroupDMStore.setState({ groupsReady: true });
  const { rerender } = renderHook(({ on }) => useDeletedGroupCleanup(on), { initialProps: { on: true } });
  expect(cleanup).toHaveBeenCalledTimes(1);
  act(() => useGroupDMStore.setState({ groups: [group("a", 4), group("b")] }));
  expect(cleanup).toHaveBeenCalledTimes(1);
  act(() => useGroupDMStore.getState().handleDelete("b"));
  expect(cleanup).toHaveBeenCalledTimes(2);
  // Asking about every message again is for the times events were missed.
  expect(messages).toHaveBeenCalledTimes(1);
  rerender({ on: false });
  rerender({ on: true });
  expect(cleanup).toHaveBeenCalledTimes(3);
  expect(messages).toHaveBeenCalledTimes(2);
  act(() => useE2EEStore.setState({ localDeviceId: "restored-device" }));
  expect(cleanup).toHaveBeenCalledTimes(4);
  expect(messages).toHaveBeenCalledTimes(3);
});
