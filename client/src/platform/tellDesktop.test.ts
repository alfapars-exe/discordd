import { afterEach, expect, it, vi } from "vitest";
import type { DesktopAPI } from "./desktopApi";
import { tellDesktop } from "./desktop";

afterEach(() => {
  delete window.electronAPI;
  vi.restoreAllMocks();
});

it("asks the shell at once and turns a refusal into a warning", async () => {
  const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
  const flashFrame = vi.fn().mockRejectedValue(new Error("no window"));
  window.electronAPI = { flashFrame } as unknown as DesktopAPI;
  tellDesktop((api) => api.flashFrame());
  expect(flashFrame).toHaveBeenCalledOnce();
  await vi.waitFor(() => expect(warn).toHaveBeenCalledOnce());
});

it("does nothing outside a desktop shell", () => {
  const action = vi.fn();
  tellDesktop(action);
  expect(action).not.toHaveBeenCalled();
});
