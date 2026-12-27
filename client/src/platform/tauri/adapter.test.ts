import { readFileSync } from "node:fs";
import { runInNewContext } from "node:vm";
import { afterEach, describe, expect, it, vi } from "vitest";
// @ts-expect-error -- a build script without types
import { buildAdapter, output } from "../../../scripts/build-tauri-adapter.mjs";
import type { DesktopAPI } from "../desktopApi";
import { createDesktopApi, installDesktopApi, type ShellWindow } from "./adapter";
import { tauriContract } from "./contract";

type Page = ShellWindow & { electronAPI?: DesktopAPI; hichatDesktopShell?: string };

function page(address = "app://hichat/index.html") {
  const callbacks: ((message: unknown) => void)[] = [];
  const invoke = vi.fn(async (): Promise<unknown> => undefined);
  const { protocol, host } = new URL(address);
  const shell: Page = {
    location: { protocol, host },
    top: null,
    __TAURI_INTERNALS__: { invoke, transformCallback: (callback) => callbacks.push(callback) - 1 },
  };
  shell.top = shell;
  return { shell, invoke, callbacks };
}

afterEach(() => vi.restoreAllMocks());

describe("Tauri contract list", () => {
  const source = readFileSync("src/platform/desktopApi.ts", "utf8").replaceAll("\r\n", "\n");
  const body = source.split("export interface DesktopAPI {")[1].split("\n}")[0];
  const members = [...body.matchAll(/^ {2}([A-Za-z0-9_]+)(\??)\s*[:(]/gm)];
  const names = (status: string) =>
    Object.entries(tauriContract).filter(([, value]) => value === status).map(([name]) => name);

  it("names every member of the contract", () => {
    expect(members.length).toBeGreaterThan(100);
    expect(Object.keys(tauriContract).sort()).toEqual(members.map(([, name]) => name).sort());
  });

  it("omits only optional members", () => {
    const optional = new Set(members.filter(([, , mark]) => mark).map(([, name]) => name));
    expect(names("omitted").filter((name) => !optional.has(name))).toEqual([]);
  });

  it("matches the adapter", async () => {
    vi.spyOn(console, "warn").mockImplementation(() => {});
    const members = () => {
      const { shell, invoke } = page();
      return { api: createDesktopApi(shell) as unknown as Record<string, (...args: unknown[]) => unknown>, invoke };
    };
    const { api, invoke } = members();
    expect(Object.keys(api).sort()).toEqual([...names("implemented"), ...names("missing")].sort());

    for (const name of names("missing")) {
      const result = api[name](() => {});
      if (result instanceof Promise) {
        await expect(result, name).rejects.toThrow(`${name} is not available in this shell yet`);
      } else if (name.startsWith("on")) {
        expect(result, name).toBeTypeOf("function");
      } else {
        expect(result, name).toBeUndefined();
      }
    }
    expect(invoke).not.toHaveBeenCalled();

    // They only forget, or hear what the shell sends without asking for it.
    const passive = new Set([
      "removeMaximizedListener", "removePTTListeners", "removeMuteHotkeyListeners",
      "removeCaptureListeners", "removeScreenPickerRefreshListener",
    ]);
    const heard = /^on(ShowScreenPicker|ScreenPicker|SystemCapture|CaptureAudio)/;
    for (const name of names("implemented").filter((member) => !passive.has(member) && !heard.test(member))) {
      // A page of its own: some members share one subscription.
      const fresh = members();
      Promise.resolve(fresh.api[name](() => {})).catch(() => {});
      await vi.waitFor(() => expect(fresh.invoke, name).toHaveBeenCalled());
    }
  });
});

describe("Tauri adapter", () => {
  it("is built into the shell in its current form", () => {
    expect(readFileSync(output, "utf8").replaceAll("\r\n", "\n"), "run: npm run build:tauri-adapter")
      .toBe(buildAdapter());
  });

  it("runs as a plain script", () => {
    const { shell } = page();
    runInNewContext(buildAdapter(), { window: shell });
    expect(shell.electronAPI?.getVersion).toBeTypeOf("function");
    expect(shell.hichatDesktopShell).toBe("tauri");
  });

  it("installs a fixed API on the app's own top page only", () => {
    const own = page().shell;
    installDesktopApi(own);
    expect(Object.isFrozen(own.electronAPI)).toBe(true);
    expect(() => { own.electronAPI = undefined; }).toThrow(TypeError);

    for (const address of ["https://hichat/", "app://evil/", "app://hichat:1/", "http://ipc.localhost/"]) {
      const other = page(address).shell;
      installDesktopApi(other);
      expect(other.electronAPI, address).toBeUndefined();
    }
    const framed = page().shell;
    framed.top = {};
    installDesktopApi(framed);
    expect(framed.electronAPI).toBeUndefined();
  });

  it("turns the shell's refusals into errors", async () => {
    const { shell, invoke } = page();
    invoke.mockRejectedValue("unknown app setting: x");
    await expect(createDesktopApi(shell).setAppSetting("x", true)).rejects.toThrow(
      new Error("unknown app setting: x"),
    );
    shell.__TAURI_INTERNALS__ = undefined;
    await expect(createDesktopApi(shell).getVersion()).rejects.toThrow("not connected");
  });

  it("takes the diagnostic upload apart", async () => {
    const { shell, invoke } = page();
    invoke.mockResolvedValue(new TextEncoder().encode("a.json.gz\nx\ny").buffer);
    const { filename, data } = await createDesktopApi(shell).buildDiagnosticUpload();
    expect(filename).toBe("a.json.gz");
    expect(new TextDecoder().decode(data)).toBe("x\ny");
  });

  it("keeps a failed log entry to itself", async () => {
    const { shell, invoke } = page();
    invoke.mockRejectedValue("no");
    expect(createDesktopApi(shell).appendDiagnostic({ level: "info", msg: "x" })).toBeUndefined();
    await Promise.resolve();
  });

  it("shares one native subscription and unsubscribes synchronously", () => {
    const { shell, invoke, callbacks } = page();
    const api = createDesktopApi(shell);
    const [first, second] = [vi.fn(), vi.fn()];
    const stopFirst = api.onMaximizedChange(first);
    api.onMaximizedChange(second);
    expect(invoke).toHaveBeenCalledExactlyOnceWith("subscribe_maximized", { channel: "__CHANNEL__:0" });

    callbacks[0]({ message: true, index: 0 });
    stopFirst();
    callbacks[0]({ message: false, index: 2 });
    callbacks[0]({ message: true, index: 1 });
    callbacks[0]({ end: true, index: 3 });
    expect(first.mock.calls).toEqual([[true]]);
    expect(second.mock.calls).toEqual([[true], [false]]);

    api.removeMaximizedListener();
    callbacks[0]({ message: true, index: 4 });
    expect(second).toHaveBeenCalledTimes(2);
  });

  it("puts hotkey signals in order and keeps the two interfaces apart", async () => {
    const { shell, invoke, callbacks } = page();
    const api = createDesktopApi(shell);
    const heard: string[] = [];
    const listener = () => heard.push("down");
    const stop = api.onPTTGlobalDown(listener) as unknown as () => void;
    api.onPTTGlobalDown(listener);
    api.onPTTGlobalUp(() => heard.push("up"));
    api.onMuteHotkeyGlobal?.(() => heard.push("mute"));
    api.onPTTLeaseSignal(({ leaseId, pressed }) => heard.push(`${leaseId} ${pressed}`));
    expect(invoke).toHaveBeenCalledExactlyOnceWith("subscribe_hotkeys", { channel: "__CHANNEL__:0" });

    callbacks[0]({ message: { type: "ptt-up" }, index: 1 });
    expect(heard).toEqual([]);
    callbacks[0]({ message: { type: "ptt-down" }, index: 0 });
    expect(heard.splice(0)).toEqual(["down", "down", "up"]);

    stop();
    callbacks[0]({ message: { type: "ptt-down" }, index: 2 });
    expect(heard.splice(0)).toEqual(["down"]);

    api.removePTTListeners();
    api.removeMuteHotkeyListeners?.();
    callbacks[0]({ message: { type: "ptt-down" }, index: 3 });
    callbacks[0]({ message: { type: "mute-toggle" }, index: 4 });
    callbacks[0]({ message: { type: "lease", leaseId: "a", pressed: true }, index: 5 });
    callbacks[0]({ message: { type: "lease", leaseId: "a", pressed: false }, index: 6 });
    callbacks[0]({ end: true, index: 7 });
    expect(heard).toEqual(["a true", "a false"]);
  });

  it("asks for a key only after the subscription, and in order", async () => {
    vi.spyOn(console, "warn").mockImplementation(() => {});
    const { shell, invoke } = page();
    const api = createDesktopApi(shell);
    void api.registerPTTShortcut("KeyV");
    await api.unregisterPTTShortcut();
    expect((invoke.mock.calls as unknown[][]).map(([command]) => command)).toEqual([
      "subscribe_hotkeys", "register_ptt_shortcut", "unregister_ptt_shortcut",
    ]);

    const refused = page();
    refused.invoke.mockRejectedValueOnce("no");
    const other = createDesktopApi(refused.shell);
    await expect(other.registerPTTShortcut("KeyV")).rejects.toThrow("no");
    expect(refused.invoke).toHaveBeenCalledOnce();
    await other.registerPTTShortcut("KeyV");
    expect(refused.invoke).toHaveBeenCalledTimes(3);
  });

  it("gives each overlay event to its own listeners, in the order sent", async () => {
    const { shell, invoke, callbacks } = page();
    const api = createDesktopApi(shell);
    const heard: unknown[] = [];
    const stop = api.onOverlayMedia?.((value) => heard.push(["media", value]));
    api.onVoiceOverlayUpdate?.((value) => heard.push(["snapshot", value]));
    await api.setOverlayMediaReceiverReady?.(true);
    expect(invoke.mock.calls as unknown[][]).toEqual([
      ["subscribe_overlay", { channel: "__CHANNEL__:0" }],
      ["set_overlay_media_receiver_ready", { ready: true }],
    ]);

    callbacks[0]({ message: { channel: "overlay-media", value: 2 }, index: 1 });
    callbacks[0]({ message: { channel: "overlay-open-chat", value: 0 }, index: 2 });
    expect(heard).toEqual([]);
    callbacks[0]({ message: { channel: "voice-overlay-update", value: 1 }, index: 0 });
    expect(heard.splice(0)).toEqual([["snapshot", 1], ["media", 2]]);

    stop?.();
    callbacks[0]({ message: { channel: "overlay-media", value: 3 }, index: 3 });
    expect(heard).toEqual([]);
  });

  it("subscribes again after a refused subscription", async () => {
    vi.spyOn(console, "warn").mockImplementation(() => {});
    const { shell, invoke } = page();
    invoke.mockRejectedValueOnce("no");
    const api = createDesktopApi(shell);
    api.onMaximizedChange(() => {});
    await vi.waitFor(() => expect(console.warn).toHaveBeenCalled());
    api.onMaximizedChange(() => {});
    expect(invoke).toHaveBeenCalledTimes(2);
  });
});
