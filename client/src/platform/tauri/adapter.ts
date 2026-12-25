/**
 * window.electronAPI for the Tauri shell in crates/desktop.
 *
 * This file is not part of the client bundle. scripts/build-tauri-adapter.mjs
 * turns it into crates/desktop/adapter/adapter.js, which the shell runs in
 * every new document before the client's own scripts. It may therefore import
 * types only.
 */
import type { DesktopAPI } from "../desktopApi";

type Promised<K extends keyof DesktopAPI> =
  Required<DesktopAPI>[K] extends (...args: never[]) => Promise<unknown> ? K : never;

/** The part of Tauri's own page script this adapter needs. */
interface TauriInternals {
  invoke(command: string, args?: Record<string, unknown>): Promise<unknown>;
  transformCallback(callback: (message: unknown) => void): number;
}

export interface ShellWindow {
  location: { protocol: string; host: string };
  top: unknown;
  __TAURI_INTERNALS__?: TauriInternals;
}

const ignore = () => {};

export function createDesktopApi(shell: ShellWindow): DesktopAPI {
  const internals = () => {
    if (!shell.__TAURI_INTERNALS__) throw new Error("The desktop shell is not connected");
    return shell.__TAURI_INTERNALS__;
  };

  /** Tauri rejects with a plain string; callers expect an Error. */
  async function call<T>(command: string, args?: Record<string, unknown>): Promise<T> {
    try {
      return (await internals().invoke(command, args)) as T;
    } catch (error) {
      throw error instanceof Error ? error : new Error(String(error));
    }
  }

  const explain = (member: keyof DesktopAPI) => `${member} is not available in this shell yet`;

  /** A member the contract requires and the shell does not have yet. */
  const missing =
    <K extends keyof DesktopAPI>(member: K & Promised<K>) =>
    (): Promise<never> =>
      Promise.reject(new Error(explain(member)));

  /** The same for members that return nothing: said once, in the console. */
  const missingAction = (member: keyof DesktopAPI) => {
    let said = false;
    return () => {
      if (!said) console.warn(explain(member));
      said = true;
    };
  };

  /** An event that never comes. Nothing failed, so nothing is said. */
  const missingEvent = () => ignore;

  const maximizedListeners = new Set<(isMaximized: boolean) => void>();
  let subscribed = false;

  /** One native subscription; listeners come and go here, synchronously. */
  function subscribeMaximized() {
    if (subscribed) return;
    subscribed = true;
    let last = -1;
    const failed = (error: unknown) => {
      subscribed = false;
      console.warn("Window state is not available", error);
    };
    try {
      const id = internals().transformCallback((raw) => {
        const { message, index } = raw as { message?: unknown; index: number };
        // Messages can overtake each other; only the newest state matters.
        if (typeof message !== "boolean" || index <= last) return;
        last = index;
        for (const listener of [...maximizedListeners]) listener(message);
      });
      call("subscribe_maximized", { channel: `__CHANNEL__:${id}` }).catch(failed);
    } catch (error) {
      failed(error);
    }
  }

  return {
    reserveApiRequest: (binding) => call("reserve_api_request", { binding }),
    cancelApiRequest: (id) => call("cancel_api_request", { id }),
    getVersion: () => call("get_version"),
    relaunch: () => call("relaunch"),
    getDisplayInfo: () => call("get_display_info"),
    getAppSettings: () => call("get_app_settings"),
    setAppSetting: (key, value) => call("set_app_setting", { key, value: value ?? null }),
    minimizeWindow: () => call("minimize_window"),
    maximizeWindow: () => call("maximize_window"),
    closeWindow: () => call("close_window"),
    onMaximizedChange: (listener) => {
      // A wrapper of its own, so that one function registered twice is two
      // subscriptions, as with ipcRenderer.on.
      const entry = (isMaximized: boolean) => listener(isMaximized);
      maximizedListeners.add(entry);
      subscribeMaximized();
      return () => {
        maximizedListeners.delete(entry);
      };
    },
    removeMaximizedListener: () => maximizedListeners.clear(),
    setBadgeCount: (count, icon) => call("set_badge_count", { count, icon: icon ?? null }),
    flashFrame: () => call("flash_frame"),
    writeClipboard: (text) => call("write_clipboard", { text: text ?? null }),

    consumeLastCrash: () => call("consume_last_crash"),
    // Nobody waits for this one, and a log that fails must not be a new error.
    appendDiagnostic: (entry) => {
      call("append_diagnostic", { entry: entry ?? null }).catch(ignore);
    },
    buildDiagnosticUpload: async () => {
      // Raw bytes: the file's name, a line feed, the file.
      const bytes = new Uint8Array(await call<ArrayBuffer>("build_diagnostic_upload"));
      const end = bytes.indexOf(10);
      return { filename: new TextDecoder().decode(bytes.subarray(0, end)), data: bytes.slice(end + 1) };
    },
    exportDiagnostics: () => call("export_diagnostics"),
    openLogsDir: () => call("open_logs_dir"),
    getDiagnosticVerbose: () => call("get_diagnostic_verbose"),
    setDiagnosticVerbose: (value) => call("set_diagnostic_verbose", { value: value ?? null }),
    capturePerformanceTrace: () => call("capture_performance_trace"),
    cancelPerformanceTrace: () => call("cancel_performance_trace"),

    wasUpdateChecked: missing("wasUpdateChecked"),
    checkUpdate: missing("checkUpdate"),
    downloadUpdate: missing("downloadUpdate"),
    installUpdate: missing("installUpdate"),
    onUpdateAvailable: missingEvent,
    onUpdateProgress: missingEvent,
    onUpdateDownloaded: missingEvent,
    onUpdateError: missingEvent,

    getDesktopSources: missing("getDesktopSources"),
    onShowScreenPicker: missingEvent,
    sendScreenPickerResult: missingAction("sendScreenPickerResult"),
    reserveSystemCaptureLease: missing("reserveSystemCaptureLease"),
    startSystemCaptureLease: missing("startSystemCaptureLease"),
    releaseSystemCaptureLease: missing("releaseSystemCaptureLease"),
    onSystemCaptureLeaseEvent: missingEvent,
    startSystemCapture: missing("startSystemCapture"),
    stopSystemCapture: missing("stopSystemCapture"),
    removeCaptureListeners: ignore,
    onCaptureAudioHeader: missingEvent,
    onCaptureAudioData: missingEvent,
    onCaptureAudioStopped: missingEvent,
    onCaptureAudioError: missingEvent,

    acquirePTTLease: missing("acquirePTTLease"),
    releasePTTLease: missing("releasePTTLease"),
    onPTTLeaseSignal: missingEvent,
    registerPTTShortcut: missing("registerPTTShortcut"),
    unregisterPTTShortcut: missing("unregisterPTTShortcut"),
    onPTTGlobalDown: missingEvent,
    onPTTGlobalUp: missingEvent,
    removePTTListeners: ignore,

    saveCredentials: (username, password, origin) =>
      call("save_credentials", { username: username ?? null, password: password ?? null, origin: origin ?? null }),
    loadCredentials: () => call("load_credentials"),
    loginWithSavedCredentials: (origin) =>
      call("login_with_saved_credentials", { origin: origin ?? null }),
    clearCredentials: () => call("clear_credentials"),
  };
}

/** Only the app's own top page gets the API; Tauri runs scripts everywhere. */
export function installDesktopApi(shell: ShellWindow): void {
  const own = shell.location.protocol === "app:" && shell.location.host === "hichat";
  if (!own || shell.top !== shell) return;
  Object.defineProperty(shell, "electronAPI", { value: Object.freeze(createDesktopApi(shell)) });
  Object.defineProperty(shell, "hichatDesktopShell", { value: "tauri" });
}
