/** The updater's part of window.electronAPI; crates/desktop/src/update_commands.rs. */
import type { DesktopAPI } from "../desktopApi";

type First<K extends keyof DesktopAPI> =
  Required<DesktopAPI>[K] extends (listener: (value: infer V) => void) => unknown ? V : never;
type Info = First<"onUpdateDownloaded">;
type Progress = First<"onUpdateProgress">;

type UpdateEvent =
  | { type: "available" | "downloaded"; info: Info }
  | ({ type: "progress" } & Progress)
  | { type: "error"; message: string };

interface Connection {
  call<T>(command: string, args?: Record<string, unknown>): Promise<T>;
  /** Gives the shell a way to send; the text goes into the command. */
  channel(receive: (raw: unknown) => void): string;
}

type Updates = Pick<DesktopAPI,
  | "wasUpdateChecked" | "checkUpdate" | "downloadUpdate" | "installUpdate"
  | "onUpdateAvailable" | "onUpdateProgress" | "onUpdateDownloaded" | "onUpdateError">;

export function createUpdates({ call, channel }: Connection): Updates {
  const listeners = {
    available: new Set<(info: Info) => void>(),
    downloaded: new Set<(info: Info) => void>(),
    progress: new Set<(progress: Progress) => void>(),
    error: new Set<(message: string) => void>(),
  };
  /** For a component that comes after the news. */
  const heard: { available?: Info; downloaded?: Info } = {};
  let subscribed = false;

  function deliver(event: UpdateEvent) {
    if (event.type === "error") for (const listener of [...listeners.error]) listener(event.message);
    else if (event.type === "progress") {
      const { percent, bytesPerSecond, transferred, total } = event;
      for (const listener of [...listeners.progress]) listener({ percent, bytesPerSecond, transferred, total });
    } else {
      heard[event.type] = event.info;
      for (const listener of [...listeners[event.type]]) listener(event.info);
    }
  }

  /** One native subscription; the shell answers it with what it knows. */
  function subscribe() {
    if (subscribed) return;
    subscribed = true;
    const failed = (error: unknown) => {
      subscribed = false;
      console.warn("Updates are not available", error);
    };
    // Messages can overtake each other: "downloaded" must stay the last word.
    const early = new Map<number, UpdateEvent>();
    let next = 0;
    // After this task, so that listeners added together all hear the answer.
    queueMicrotask(() => {
      try {
        const receive = (raw: unknown) => {
          const { message, index } = raw as { message?: UpdateEvent; index: number };
          if (!message) return;
          early.set(index, message);
          for (let event = early.get(next); event; event = early.get(next)) {
            early.delete(next);
            next += 1;
            deliver(event);
          }
        };
        call("subscribe_updates", { channel: channel(receive) }).catch(failed);
      } catch (error) {
        failed(error);
      }
    });
  }

  function listen<V>(set: Set<(value: V) => void>, listener: (value: V) => void) {
    const entry = (value: V) => listener(value);
    set.add(entry);
    subscribe();
    return () => {
      set.delete(entry);
    };
  }

  function listenInfo(type: "available" | "downloaded", listener: (info: Info) => void) {
    let wanted = true;
    const stop = listen(listeners[type], listener);
    const known = heard[type];
    if (known) queueMicrotask(() => { if (wanted) listener(known); });
    return () => {
      wanted = false;
      stop();
    };
  }

  return {
    wasUpdateChecked: () => call("was_update_checked"),
    checkUpdate: () => call("check_update"),
    downloadUpdate: () => call("download_update"),
    installUpdate: () => call("install_update"),
    onUpdateAvailable: (listener) => listenInfo("available", listener),
    onUpdateProgress: (listener) => listen(listeners.progress, listener),
    onUpdateDownloaded: (listener) => listenInfo("downloaded", listener),
    onUpdateError: (listener) => listen(listeners.error, listener),
  };
}
