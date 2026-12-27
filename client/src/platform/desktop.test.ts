import { afterEach, expect, it } from "vitest";
import { isDesktopShell, isElectron, isNativeApp } from "../utils/constants";
import { isTauriShell } from "./desktop";

const page = window as unknown as Record<string, unknown>;
afterEach(() => {
  delete page.electronAPI;
  delete page.hichatDesktopShell;
});

const answers = () => [isDesktopShell(), isElectron(), isTauriShell(), isNativeApp()];

it("tells a browser, Electron and Tauri apart", () => {
  expect(answers()).toEqual([false, false, false, false]);
  page.electronAPI = {};
  expect(answers()).toEqual([true, true, false, true]);
  page.hichatDesktopShell = "tauri";
  expect(answers()).toEqual([true, false, true, true]);
});
