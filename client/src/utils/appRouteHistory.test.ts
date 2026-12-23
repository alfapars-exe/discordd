import { beforeEach, describe, expect, it, vi } from "vitest";
import { getAppRouteHistoryState, observeAppRoute, replaceAppRoute, resetAppRouteHistory, stepAppRouteHistory } from "./appRouteHistory";

beforeEach(() => resetAppRouteHistory());

it("keeps back and forward inside observed app routes", () => {
  observeAppRoute("/channels/@me/friends");
  observeAppRoute("/channels/server/s1/text/c1");
  expect(stepAppRouteHistory(-1)).toBe("/channels/@me/friends");
  expect(stepAppRouteHistory(-1)).toBeUndefined();
  expect(stepAppRouteHistory(1)).toBe("/channels/server/s1/text/c1");
  expect(stepAppRouteHistory(1)).toBeUndefined();
});

it("recognizes observed browser back/forward and truncates after a new route", () => {
  observeAppRoute("/a"); observeAppRoute("/b"); observeAppRoute("/c");
  observeAppRoute("/b");
  expect(stepAppRouteHistory(1)).toBe("/c");
  observeAppRoute("/d");
  expect(stepAppRouteHistory(1)).toBeUndefined();
});

describe("app route history state", () => {
  it("reports back/forward availability and notifies only on change", async () => {
    const mod = await import("./appRouteHistory");
    mod.resetAppRouteHistory();
    const listener = vi.fn();
    const off = mod.subscribeAppRouteHistory(listener);
    expect(mod.getAppRouteHistoryState()).toEqual({ canGoBack: false, canGoForward: false });
    mod.observeAppRoute("/a");
    expect(listener).not.toHaveBeenCalled();
    mod.observeAppRoute("/b");
    expect(mod.getAppRouteHistoryState()).toEqual({ canGoBack: true, canGoForward: false });
    expect(listener).toHaveBeenCalledTimes(1);
    const before = mod.getAppRouteHistoryState();
    mod.observeAppRoute("/b");
    expect(mod.getAppRouteHistoryState()).toBe(before);
    expect(mod.stepAppRouteHistory(-1)).toBe("/a");
    expect(mod.getAppRouteHistoryState()).toEqual({ canGoBack: false, canGoForward: true });
    mod.resetAppRouteHistory();
    expect(mod.getAppRouteHistoryState()).toEqual({ canGoBack: false, canGoForward: false });
    off();
  });
});

it("lets a canonical redirect replace its entry instead of adding a no-op step", () => {
  observeAppRoute("/channels");
  replaceAppRoute("/channels/@me/friends");
  expect(getAppRouteHistoryState()).toEqual({ canGoBack: false, canGoForward: false });
  observeAppRoute("/channels/server/s1");
  replaceAppRoute("/channels/server/s1/text/c1");
  expect(stepAppRouteHistory(-1)).toBe("/channels/@me/friends");
  expect(stepAppRouteHistory(1)).toBe("/channels/server/s1/text/c1");
  // A redirect that lands on the previous page collapses into it.
  observeAppRoute("/channels/server/gone");
  replaceAppRoute("/channels/server/s1/text/c1");
  expect(stepAppRouteHistory(-1)).toBe("/channels/@me/friends");
});
