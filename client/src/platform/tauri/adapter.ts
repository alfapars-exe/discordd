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

  type HotkeyEvent =
    | { type: "lease"; leaseId: string; pressed: boolean }
    | { type: "ptt-down" | "ptt-up" | "mute-toggle" };
  const leaseListeners = new Set<(event: { leaseId: string; pressed: boolean }) => void>();
  const pttDownListeners = new Set<() => void>();
  const pttUpListeners = new Set<() => void>();
  const muteListeners = new Set<() => void>();
  let hotkeys: Promise<unknown> | null = null;

  function deliverHotkey(event: HotkeyEvent) {
    if (event.type === "lease") {
      const { leaseId, pressed } = event;
      for (const listener of [...leaseListeners]) listener({ leaseId, pressed });
      return;
    }
    const listeners = { "ptt-down": pttDownListeners, "ptt-up": pttUpListeners, "mute-toggle": muteListeners }[event.type];
    for (const listener of [...listeners]) listener();
  }

  /** One native subscription for every hotkey event of this page. */
  function subscribeHotkeys(): Promise<unknown> {
    if (hotkeys) return hotkeys;
    // Messages can overtake each other, and a release heard before its press
    // would leave the microphone open: they are put back in order.
    const early = new Map<number, HotkeyEvent>();
    let next = 0;
    const subscription = (async () => {
      const id = internals().transformCallback((raw) => {
        const { message, index } = raw as { message?: HotkeyEvent; index: number };
        if (!message) return;
        early.set(index, message);
        for (let event = early.get(next); event; event = early.get(next)) {
          early.delete(next);
          next += 1;
          deliverHotkey(event);
        }
      });
      await call("subscribe_hotkeys", { channel: `__CHANNEL__:${id}` });
    })();
    hotkeys = subscription;
    subscription.catch((error) => {
      hotkeys = null;
      console.warn("Hotkeys are not available", error);
    });
    return subscription;
  }

  /** After the subscription, so no signal is lost, and in the order asked. */
  async function callHotkeys<T>(command: string, args?: Record<string, unknown>): Promise<T> {
    await subscribeHotkeys();
    return call<T>(command, args);
  }

  /** Each call is a subscription of its own, as with ipcRenderer.on. */
  function listenHotkeys<A extends unknown[]>(listeners: Set<(...args: A) => void>, listener: (...args: A) => void) {
    const entry = (...args: A) => listener(...args);
    listeners.add(entry);
    subscribeHotkeys().catch(ignore);
    return () => {
      listeners.delete(entry);
    };
  }

  type OverlayEvent = { channel: string; value: unknown };
  const overlayListeners = new Map<string, Set<(value: never) => void>>();
  let overlay: Promise<unknown> | null = null;

  /**
   * One native subscription for every overlay event of this page. For a page
   * of the overlay it also says that the page is ready for its first snapshot.
   */
  function subscribeOverlay(): Promise<unknown> {
    if (overlay) return overlay;
    // Large messages are fetched and can be overtaken by small ones.
    const early = new Map<number, OverlayEvent>();
    let next = 0;
    const subscription = (async () => {
      const id = internals().transformCallback((raw) => {
        const { message, index } = raw as { message?: OverlayEvent; index: number };
        if (!message) return;
        early.set(index, message);
        for (let event = early.get(next); event; event = early.get(next)) {
          early.delete(next);
          next += 1;
          for (const listener of [...(overlayListeners.get(event.channel) ?? [])]) listener(event.value as never);
        }
      });
      await call("subscribe_overlay", { channel: `__CHANNEL__:${id}` });
    })();
    overlay = subscription;
    subscription.catch((error) => {
      overlay = null;
      console.warn("The overlay is not available", error);
    });
    return subscription;
  }

  /** After the subscription, so no event is lost, and in the order asked. */
  async function callOverlay<T>(command: string, args?: Record<string, unknown>): Promise<T> {
    await subscribeOverlay();
    return call<T>(command, args);
  }

  function listenOverlay<V>(channel: string, listener: (value: V) => void) {
    const entry = (value: V) => listener(value);
    const listeners = overlayListeners.get(channel) ?? new Set();
    overlayListeners.set(channel, listeners);
    listeners.add(entry);
    subscribeOverlay().catch(ignore);
    return () => {
      listeners.delete(entry);
    };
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

    acquirePTTLease: (request) => callHotkeys("acquire_ptt_lease", { request: request ?? null }),
    releasePTTLease: (id) => callHotkeys("release_ptt_lease", { id: id ?? null }),
    onPTTLeaseSignal: (listener) => listenHotkeys(leaseListeners, listener),
    registerPTTShortcut: (code) => callHotkeys("register_ptt_shortcut", { code: code ?? null }),
    unregisterPTTShortcut: () => callHotkeys("unregister_ptt_shortcut"),
    onPTTGlobalDown: (listener) => listenHotkeys(pttDownListeners, listener),
    onPTTGlobalUp: (listener) => listenHotkeys(pttUpListeners, listener),
    // Lease listeners stay, as in electron/preload.ts.
    removePTTListeners: () => {
      pttDownListeners.clear();
      pttUpListeners.clear();
    },
    registerMuteHotkeyShortcut: (code) => callHotkeys("register_mute_hotkey_shortcut", { code: code ?? null }),
    unregisterMuteHotkeyShortcut: () => callHotkeys("unregister_mute_hotkey_shortcut"),
    onMuteHotkeyGlobal: (listener) => listenHotkeys(muteListeners, listener),
    removeMuteHotkeyListeners: () => muteListeners.clear(),

    getRegisteredGames: () => call("get_registered_games"),
    getRegisteredGameActivity: () => call("get_registered_game_activity"),
    setRegisteredGamesBackgroundDetection: (enabled) =>
      call("set_registered_games_background_detection", { enabled: enabled ?? null }),
    addRegisteredGame: () => call("add_registered_game"),
    removeRegisteredGame: (id) => call("remove_registered_game", { id: id ?? null }),
    setRegisteredGameName: (id, name) => call("set_registered_game_name", { id: id ?? null, name: name ?? null }),
    setRegisteredGameJoinAdapter: (id, adapter) =>
      call("set_registered_game_join_adapter", { id: id ?? null, adapter: adapter ?? null }),
    setRegisteredGameSharing: (id, allowed) =>
      call("set_registered_game_sharing", { id: id ?? null, allowed: allowed ?? null }),
    setRegisteredGameOverlay: (id, allowed) =>
      call("set_registered_game_overlay", { id: id ?? null, allowed: allowed ?? null }),

    onVoiceOverlayUpdate: (listener) => listenOverlay("voice-overlay-update", listener),
    sendVoiceOverlaySnapshot: (snapshot) => callOverlay("voice_overlay_snapshot", { snapshot: snapshot ?? null }),
    clearOverlayGameNotices: () => callOverlay("clear_overlay_game_notices"),
    setOverlayShortcut: (binding) => callOverlay("set_overlay_shortcut", { binding: binding ?? null }),
    resetOverlayLayout: () => callOverlay("reset_overlay_layout"),
    openOverlayMediaLease: (lease) => callOverlay("open_overlay_media_lease", { lease: lease ?? null }),
    sendOverlayMedia: (envelope) => callOverlay("send_overlay_media", { envelope: envelope ?? null }),
    sendOverlayMediaViewport: (viewport) => callOverlay("send_overlay_media_viewport", { viewport: viewport ?? null }),
    setOverlayMediaReceiverReady: (ready) => callOverlay("set_overlay_media_receiver_ready", { ready: ready ?? null }),
    getOverlayMediaAvailability: () => callOverlay("get_overlay_media_availability"),
    onOverlayMedia: (listener) => listenOverlay("overlay-media", listener),
    onOverlayMediaLease: (listener) => listenOverlay("overlay-media-lease", listener),
    onOverlayMediaViewport: (listener) => listenOverlay("overlay-media-viewport", listener),
    onOverlayMediaAvailability: (listener) => listenOverlay("overlay-media-availability", listener),
    sendOverlayVoiceAction: (action, session) =>
      callOverlay("overlay_voice_action", { action: action ?? null, session: session ?? null }),
    onOverlayVoiceAction: (listener) => listenOverlay("overlay-voice-action", listener),
    sendOverlayOpenInbox: (session) => callOverlay("overlay_open_inbox", { session: session ?? null }),
    confirmOverlayOpenInbox: (session) => callOverlay("confirm_overlay_open_inbox", { session: session ?? null }),
    onOverlayOpenInbox: (listener) => listenOverlay("overlay-open-inbox", listener),
    sendOverlayPrepareNotificationReply: (request) =>
      callOverlay("overlay_prepare_notification_reply", { request: request ?? null }),
    confirmOverlayPrepareNotificationReply: (request) =>
      callOverlay("confirm_overlay_prepare_notification_reply", { request: request ?? null }),
    onOverlayPrepareNotificationReply: (listener) => listenOverlay("overlay-prepare-notification-reply", listener),
    sendOverlayOpenChat: (session) => callOverlay("overlay_open_chat", { session: session ?? null }),
    confirmOverlayOpenChat: (session) => callOverlay("confirm_overlay_open_chat", { session: session ?? null }),
    onOverlayOpenChat: (listener) => listenOverlay("overlay-open-chat", listener),
    sendOverlayOpenChatComposer: (session) => callOverlay("overlay_open_chat_composer", { session: session ?? null }),
    sendOverlayChatMessage: (request) => callOverlay("overlay_chat_send", { request: request ?? null }),
    closeOverlayChatComposer: (session) => callOverlay("close_overlay_chat_composer", { session: session ?? null }),
    onOverlayChatSend: (listener) => listenOverlay("overlay-chat-send", listener),
    onOverlayChatComposerClosed: (listener) => listenOverlay("overlay-chat-composer-closed", listener),
    resolveOverlayChatSend: (request) => callOverlay("resolve_overlay_chat_send", { request: request ?? null }),

    syncGameJoinContext: (context) => call("sync_game_join_context", { context: context ?? null }),
    launchCS2GameJoin: (request) => call("launch_cs2_game_join", { request: request ?? null }),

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
