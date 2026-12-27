/**
 * Screen capture and system audio for the Tauri shell.
 *
 * Pictures and sound come in memory shared with the shell: a message names a
 * slot, this side copies it out and sets the slot's state word back to zero.
 * The shell drops what finds no free slot, so nothing here may keep one.
 */
import type { DesktopAPI } from "../desktopApi";

type Call = <T>(command: string, args?: Record<string, unknown>) => Promise<T>;
type Data = Record<string, unknown>;

interface Bridge {
  addEventListener(type: "message" | "sharedbufferreceived", listener: (event: BridgeEvent) => void): void;
  releaseBuffer(buffer: ArrayBuffer): void;
}

interface BridgeEvent {
  data?: unknown;
  additionalData?: unknown;
  getBuffer?(): ArrayBuffer;
}

export interface MediaWindow {
  chrome?: { webview?: Bridge };
  navigator?: { mediaDevices?: MediaDevices };
}

type MediaMembers =
  | "getDesktopSources" | "onShowScreenPicker" | "refreshScreenPickerSources" | "onScreenPickerRefreshResult"
  | "removeScreenPickerRefreshListener" | "onScreenPickerDismissed" | "sendScreenPickerResult"
  | "onScreenPickerDiagnostic" | "reserveSystemCaptureLease" | "startSystemCaptureLease"
  | "releaseSystemCaptureLease" | "onSystemCaptureLeaseEvent" | "startSystemCapture" | "stopSystemCapture"
  | "getSystemCaptureStatus" | "startSystemCaptureDiagnostic" | "stopSystemCaptureDiagnostic"
  | "removeCaptureListeners" | "onCaptureAudioHeader" | "onCaptureAudioData" | "onCaptureAudioStopped"
  | "onCaptureAudioError";

/** The wishes as the shell takes them: a box, a rate and the cursor. */
export interface Wanted {
  width: number | null;
  height: number | null;
  frameRate: number | null;
  cursor: boolean;
}

/** Chromium only, and not in TypeScript's library. */
interface Generator extends MediaStreamTrack {
  readonly writable: WritableStream<VideoFrame>;
}
declare const MediaStreamTrackGenerator: new (init: { kind: "video" }) => Generator;

const DEFAULT_RATE = 30;
/** How long applyConstraints waits for the first picture of the new kind. */
const APPLY_LIMIT_MS = 1_000;

function bound(value: unknown, name: string): number | null {
  if (value === undefined || value === null) return null;
  if (typeof value === "number") return value;
  const { ideal, max } = value as ConstrainULongRange;
  const wanted = Math.min(ideal ?? Infinity, max ?? Infinity);
  if (Number.isNaN(wanted) || wanted <= 0) throw new TypeError(`${name} is not valid`);
  return wanted === Infinity ? null : wanted;
}

/** The first of the constraints that says "exactly" or "at least". */
function strict(video: MediaTrackConstraints): string | undefined {
  return ["width", "height", "frameRate"].find((name) => {
    const value = video[name as "width"];
    return typeof value === "object" && (value.exact !== undefined || value.min !== undefined);
  });
}

function cursorOf(video: MediaTrackConstraints, before: boolean): boolean {
  let { cursor } = video as { cursor?: unknown };
  if (typeof cursor === "object" && cursor !== null) {
    const { exact, ideal } = cursor as { exact?: unknown; ideal?: unknown };
    cursor = exact ?? ideal;
  }
  return cursor === undefined ? before : cursor !== "never";
}

export function wantedFrom(video: MediaTrackConstraints, cursorBefore = true): Wanted {
  return {
    width: bound(video.width, "width"),
    height: bound(video.height, "height"),
    frameRate: bound(video.frameRate, "frameRate"),
    cursor: cursorOf(video, cursorBefore),
  };
}

interface Slots {
  buffer: ArrayBuffer;
  states: Int32Array;
  header: number;
  slotLength: number;
}

interface Picture {
  capture: number;
  id: number;
  slot: number;
  width: number;
  height: number;
  at: number;
  revision: number;
}

export function createMedia(shell: MediaWindow, call: Call) {
  const bridge = shell.chrome?.webview;

  // ─── Events ───

  const listeners = new Map<string, Set<(value: never) => void>>();
  const on = <T>(event: string, listener: (value: T) => void) => {
    // A wrapper of its own, so that one function registered twice is two
    // subscriptions, as with ipcRenderer.on.
    const entry = (value: T) => listener(value);
    const all = listeners.get(event) ?? new Set();
    listeners.set(event, all.add(entry));
    return () => {
      all.delete(entry);
    };
  };
  const emit = (event: string, value?: unknown) => {
    for (const listener of [...(listeners.get(event) ?? [])]) {
      try {
        listener(value as never);
      } catch (error) {
        console.error(error);
      }
    }
  };
  /**
   * The shell runs commands on several threads, so two that are sent together
   * may arrive in either order. These have an order, and quick answers: each
   * waits for the one before.
   */
  let busy = 0;
  let previous: Promise<unknown> = Promise.resolve();
  const inOrder = <T>(command: string, args?: Data): Promise<T> => {
    const answer = busy === 0 ? call<T>(command, args) : previous.then(() => call<T>(command, args));
    busy += 1;
    const done = () => { busy -= 1; };
    previous = answer.then(done, done);
    return answer;
  };
  const wait = (run: number) => call<void>("wait_system_capture", { run });

  const act = (command: string, args?: Data, send = inOrder) => {
    send(command, args).catch((error: unknown) => console.warn(`${command} failed`, error));
  };

  // ─── Shared memory ───

  const rings = new Map<number, Slots>();
  /** Messages that overtook their buffer. The shell has few slots. */
  const early = new Map<number, Data[]>();

  /** Runs `take` on a slot's bytes, which it must not keep, and frees it. */
  function read<T>({ id, slot, length }: { id: number; slot: number; length: number }, take: (bytes: Uint8Array<ArrayBuffer>) => T) {
    const ring = rings.get(id);
    if (!ring) return undefined;
    try {
      return take(new Uint8Array(ring.buffer, ring.header + slot * ring.slotLength, length));
    } finally {
      Atomics.store(ring.states, slot, 0);
    }
  }

  // ─── Video ───

  const captures = new Map<number, Capture>();
  let lastCapture = 0;
  /** The newest picture of a capture whose id is still on its way here. */
  const unclaimed = new Map<number, Picture>();

  const drop = ({ id, slot }: Picture) => read({ id, slot, length: 0 }, () => {});

  function picture(message: Picture) {
    const capture = captures.get(message.capture);
    if (capture) {
      capture.show(message);
    } else if (message.capture <= lastCapture) {
      drop(message);
    } else {
      const older = unclaimed.get(message.capture);
      if (older) drop(older);
      unclaimed.set(message.capture, message);
    }
  }

  /** One native capture and the tracks that show it. */
  class Capture {
    private readonly id: number;
    private readonly surface: string;
    private wanted: Wanted;
    /** The page never gets it: closing it is what ends the tracks. */
    private readonly generator: Generator;
    private readonly writer: WritableStreamDefaultWriter<VideoFrame>;
    private readonly tracks = new Set<MediaStreamTrack>();
    private readonly waiting = new Set<{ revision: number; done(): void }>();
    private revision = 0;
    private ended = false;
    private size: { width: number; height: number };

    constructor(id: number, surface: string, size: { width: number; height: number }, wanted: Wanted) {
      this.id = id;
      this.surface = surface;
      this.size = size;
      this.wanted = wanted;
      this.generator = new MediaStreamTrackGenerator({ kind: "video" });
      this.writer = this.generator.writable.getWriter();
    }

    track(constraints: MediaTrackConstraints): MediaStreamTrack {
      return this.adopt(this.generator.clone(), constraints);
    }

    private adopt(track: MediaStreamTrack, first: MediaTrackConstraints): MediaStreamTrack {
      let constraints = first;
      const { stop, clone } = track;
      if (track.readyState === "live") this.tracks.add(track);
      const own = {
        getSettings: () => this.settings(),
        getConstraints: () => structuredClone(constraints),
        applyConstraints: async (next?: MediaTrackConstraints) => {
          const copy = structuredClone(next ?? {});
          if (track.readyState === "live") await this.apply(copy);
          constraints = copy;
        },
        stop: () => {
          stop.call(track);
          this.tracks.delete(track);
          if (this.tracks.size === 0) this.finish(true);
        },
        clone: () => this.adopt(clone.call(track), constraints),
      };
      for (const [name, value] of Object.entries(own)) {
        Object.defineProperty(track, name, { value, writable: true, configurable: true });
      }
      return track;
    }

    private settings(): MediaTrackSettings {
      const { width, height } = this.size;
      return {
        width,
        height,
        aspectRatio: width / height,
        frameRate: this.wanted.frameRate ?? DEFAULT_RATE,
        deviceId: `${this.surface}:${this.id}`,
        displaySurface: this.surface,
        resizeMode: "crop-and-scale",
        cursor: this.wanted.cursor ? "always" : "never",
      } as MediaTrackSettings;
    }

    private async apply(constraints: MediaTrackConstraints) {
      const name = strict(constraints);
      if (name) throw new OverconstrainedError(name, "A screen capture takes only ideal and max");
      const wanted = wantedFrom(constraints, this.wanted.cursor);
      const revision = await inOrder<number | null>("update_display_capture", { id: this.id, wanted });
      if (revision === null) return;
      this.wanted = wanted;
      if (this.revision >= revision || this.ended) return;
      // So that getSettings tells the new size when this resolves.
      await new Promise<void>((resolve) => {
        const entry = { revision, done: () => { clearTimeout(timer); this.waiting.delete(entry); resolve(); } };
        const timer = setTimeout(entry.done, APPLY_LIMIT_MS);
        this.waiting.add(entry);
      });
    }

    show(message: Picture) {
      const { width, height } = message;
      // A consumer that is behind gets the next one.
      if (this.ended || (this.writer.desiredSize ?? 0) <= 0) {
        drop(message);
      } else {
        const length = (width * height * 3) / 2;
        const frame = read({ ...message, length }, (bytes) => new VideoFrame(bytes, {
          format: "NV12",
          codedWidth: width,
          codedHeight: height,
          timestamp: message.at,
          colorSpace: { primaries: "bt709", transfer: "bt709", matrix: "bt709", fullRange: false },
        }));
        if (frame) this.writer.write(frame).catch(() => frame.close());
      }
      this.size = { width, height };
      this.revision = message.revision;
      for (const entry of [...this.waiting]) if (entry.revision <= message.revision) entry.done();
    }

    /** Asked: the page stopped its last track, and hears no `ended`. */
    finish(asked: boolean) {
      if (this.ended) return;
      this.ended = true;
      captures.delete(this.id);
      for (const entry of [...this.waiting]) entry.done();
      if (asked) act("stop_display_capture", { id: this.id });
      this.writer.close().catch(() => {});
      this.tracks.clear();
    }
  }

  /** As the browser's, but with HiChat's picker. Sound comes another way. */
  async function getDisplayMedia(options?: DisplayMediaStreamOptions): Promise<MediaStream> {
    const { video = true } = options ?? {};
    if (video === false) throw new TypeError("video must be requested");
    const constraints = typeof video === "object" ? structuredClone(video) : {};
    const name = strict(constraints);
    if (name) throw new TypeError(`${name}: exact and min are not allowed here`);
    const wanted = wantedFrom(constraints);
    let opened: { id: number; width: number; height: number; surface: string } | null;
    try {
      opened = await call("open_display_capture", { wanted });
    } catch (error) {
      throw new DOMException(`Could not start the capture: ${(error as Error).message}`, "NotReadableError");
    }
    if (!opened) throw new DOMException("Permission denied", "NotAllowedError");
    const { id, surface, ...size } = opened;
    const capture = new Capture(id, surface, size, wanted);
    captures.set(id, capture);
    lastCapture = Math.max(lastCapture, id);
    const track = capture.track(constraints);
    const first = unclaimed.get(id);
    unclaimed.delete(id);
    if (first) capture.show(first);
    if (gone.delete(id)) capture.finish(false);
    return new MediaStream([track]);
  }

  /** Captures that ended before the page knew them. */
  const gone = new Set<number>();

  // ─── Messages ───

  function sound(message: Data) {
    const type = message.event as "header" | "data" | "error" | "stopped";
    let value = message.value;
    if (type === "data") {
      value = read(value as { id: number; slot: number; length: number }, (bytes) => bytes.slice());
      if (!value) return;
    }
    if (typeof message.lease === "string") {
      emit("lease", { leaseId: message.lease, type, ...(type === "stopped" ? {} : { value }) });
    } else {
      emit(`audio-${type}`, value);
    }
  }

  function receive(message: Data) {
    const ring = message.type === "audio" ? (message.value as { id?: number } | null)?.id : message.id;
    const hasSlot = message.type === "video" || (message.type === "audio" && message.event === "data");
    if (hasSlot && !rings.has(ring as number)) {
      early.set(ring as number, [...(early.get(ring as number) ?? []), message]);
      return;
    }
    switch (message.type) {
      case "audio": return sound(message);
      case "video": return picture(message as unknown as Picture);
      case "video-end": {
        const id = message.capture as number;
        if (captures.has(id)) captures.get(id)?.finish(false);
        else if (id > lastCapture) gone.add(id);
        return;
      }
      case "buffer-end": {
        const old = rings.get(message.id as number);
        rings.delete(message.id as number);
        early.delete(message.id as number);
        if (old) bridge?.releaseBuffer(old.buffer);
        return;
      }
      case "picker-show": return emit("picker-show", message.sources);
      case "picker-refresh": return emit("picker-refresh", message.sources);
      case "picker-dismissed": return emit("picker-dismissed");
      case "picker-diagnostic": {
        const { hichat: _, type: __, ...event } = message;
        return emit("picker-diagnostic", event);
      }
    }
  }

  const ours = (data: unknown): data is Data =>
    typeof data === "object" && data !== null && (data as Data).hichat === "media";

  bridge?.addEventListener("message", ({ data }) => {
    if (ours(data)) receive(data);
  });
  bridge?.addEventListener("sharedbufferreceived", (event) => {
    const about = event.additionalData;
    const buffer = event.getBuffer?.();
    if (!ours(about) || !buffer) return;
    const { id, header, slotLength } = about as { id: number; header: number; slotLength: number };
    rings.set(id, { buffer, header, slotLength, states: new Int32Array(buffer, 0, header / 4) });
    const waiting = early.get(id) ?? [];
    early.delete(id);
    waiting.forEach(receive);
  });

  const api = {
    getDesktopSources: () => call("get_desktop_sources"),
    onShowScreenPicker: (listener) => on("picker-show", listener),
    refreshScreenPickerSources: () => act("refresh_screen_picker", undefined, call),
    onScreenPickerRefreshResult: (listener) => on("picker-refresh", listener),
    removeScreenPickerRefreshListener: () => listeners.get("picker-refresh")?.clear(),
    onScreenPickerDismissed: (listener) => on("picker-dismissed", listener),
    sendScreenPickerResult: (source) => act("answer_screen_picker", { source: source ?? null }),
    onScreenPickerDiagnostic: (listener) => on("picker-diagnostic", listener),

    reserveSystemCaptureLease: (request) => inOrder("reserve_system_capture", { request }),
    startSystemCaptureLease: async (id) => wait(await inOrder("start_system_capture", { lease: id ?? "" })),
    releaseSystemCaptureLease: (id) => inOrder("stop_system_capture", { lease: id ?? "" }),
    onSystemCaptureLeaseEvent: (listener) => on("lease", listener),
    startSystemCapture: async () => wait(await inOrder("start_system_capture")),
    stopSystemCapture: async () => {
      await inOrder("stop_system_capture");
    },
    getSystemCaptureStatus: () => inOrder("get_system_capture_status"),
    startSystemCaptureDiagnostic: async () => {
      const [token, run] = await inOrder<[string, number]>("start_system_capture_diagnostic");
      await wait(run);
      return token;
    },
    stopSystemCaptureDiagnostic: (token) => inOrder("stop_system_capture_diagnostic", { token: token ?? null }),
    removeCaptureListeners: () => {
      for (const type of ["header", "data", "stopped", "error"]) listeners.get(`audio-${type}`)?.clear();
    },
    onCaptureAudioHeader: (listener) => on("audio-header", listener),
    onCaptureAudioData: (listener) => on("audio-data", listener),
    onCaptureAudioStopped: (listener) => on("audio-stopped", listener),
    onCaptureAudioError: (listener) => on("audio-error", listener),
  } satisfies Pick<DesktopAPI, MediaMembers>;

  return { api, getDisplayMedia };
}

/** Writable, as the browser's: the client wraps it for its cursor setting. */
export function installDisplayCapture(
  shell: MediaWindow,
  getDisplayMedia: MediaDevices["getDisplayMedia"],
): void {
  const devices = shell.navigator?.mediaDevices;
  if (!devices) return;
  Object.defineProperty(devices, "getDisplayMedia", {
    value: getDisplayMedia,
    writable: true,
    configurable: true,
    enumerable: true,
  });
}
