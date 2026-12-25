import { afterEach, describe, expect, it, vi } from "vitest";
import { createUpdates } from "./updates";

function setup(subscribe: () => Promise<unknown> = async () => undefined) {
  let receive: (raw: unknown) => void = () => {};
  const call = vi.fn((command: string) => (command === "subscribe_updates" ? subscribe() : Promise.resolve(command)));
  const updates = createUpdates({
    call: call as never,
    channel: (callback) => {
      receive = callback;
      return "__CHANNEL__:1";
    },
  });
  return { updates, call, send: (index: number, message: unknown) => receive({ index, message }) };
}

const info = { version: "3.0.0" };

afterEach(() => vi.restoreAllMocks());

describe("updates in the Tauri adapter", () => {
  it("subscribes once, after all listeners of a component are there", async () => {
    const { updates, call } = setup();
    updates.onUpdateAvailable(() => {});
    updates.onUpdateDownloaded(() => {});
    expect(call).not.toHaveBeenCalled();
    await Promise.resolve();
    expect(call.mock.calls).toEqual([["subscribe_updates", { channel: "__CHANNEL__:1" }]]);
  });

  it("delivers the news in order and stops when asked", async () => {
    const { updates, send } = setup();
    const heard: unknown[] = [];
    updates.onUpdateAvailable((value) => heard.push(["available", value]));
    const stop = updates.onUpdateProgress((value) => heard.push(["progress", value]));
    updates.onUpdateDownloaded((value) => heard.push(["downloaded", value]));
    updates.onUpdateError((message) => heard.push(["error", message]));
    await Promise.resolve();
    const progress = { percent: 50, bytesPerSecond: 1, transferred: 5, total: 10 };
    send(2, { type: "downloaded", info });
    send(1, { type: "progress", ...progress });
    send(0, { type: "available", info });
    expect(heard).toEqual([["available", info], ["progress", progress], ["downloaded", info]]);
    stop();
    send(3, { type: "progress", ...progress });
    send(4, { type: "error", message: "no" });
    expect(heard.slice(3)).toEqual([["error", "no"]]);
  });

  it("tells a component that comes late", async () => {
    const { updates, send } = setup();
    updates.onUpdateError(() => {});
    await Promise.resolve();
    send(0, { type: "downloaded", info });
    const late = vi.fn();
    const gone = vi.fn();
    updates.onUpdateDownloaded(late);
    updates.onUpdateDownloaded(gone)();
    await Promise.resolve();
    expect(late).toHaveBeenCalledExactlyOnceWith(info);
    expect(gone).not.toHaveBeenCalled();
  });

  it("tries again after a refused subscription", async () => {
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    const { updates, call } = setup(() => Promise.reject(new Error("no")));
    updates.onUpdateError(() => {});
    await vi.waitFor(() => expect(warn).toHaveBeenCalled());
    updates.onUpdateError(() => {});
    await vi.waitFor(() => expect(call).toHaveBeenCalledTimes(2));
  });
});
