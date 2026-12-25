import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { createMedia, installDisplayCapture, wantedFrom } from "./media";

const HEADER = 4096;
const SLOT = 64;

class FakeTrack extends EventTarget {
  readyState = "live";
  getSettings() { return {}; }
  getConstraints() { return {}; }
  async applyConstraints() {}
  stop() { this.readyState = "ended"; }
  clone(): FakeTrack { return new FakeTrack(); }
}

const written: { init: VideoFrameBufferInit; bytes: number[]; closed: boolean }[] = [];
const generators: FakeGenerator[] = [];

class FakeGenerator extends FakeTrack {
  desiredSize = 1;
  closed = false;
  writable = {
    getWriter: () => {
      const desiredSize = () => this.desiredSize;
      return {
        get desiredSize() { return desiredSize(); },
        write: async (frame: (typeof written)[number]) => { written.push(frame); },
        close: async () => { this.closed = true; },
      };
    },
  };
  constructor() {
    super();
    generators.push(this);
  }
}

function setup(answers: Record<string, unknown> = {}) {
  const handlers: Record<string, (event: unknown) => void> = {};
  const releaseBuffer = vi.fn();
  const calls: [string, unknown][] = [];
  const call = vi.fn(async (command: string, args?: unknown) => {
    calls.push([command, args]);
    const answer = answers[command];
    if (answer instanceof Error) throw answer;
    return await answer;
  });
  const media = createMedia(
    { chrome: { webview: { addEventListener: (type, handler) => { handlers[type] = handler as never; }, releaseBuffer } } },
    call as never,
  );
  const send = (data: object) => handlers.message({ data: { hichat: "media", ...data } });
  const ring = (id: number) => {
    const buffer = new ArrayBuffer(HEADER + 2 * SLOT);
    const states = new Int32Array(buffer, 0, 2).fill(1);
    new Uint8Array(buffer, HEADER).forEach((_, at, all) => { all[at] = at; });
    handlers.sharedbufferreceived({
      additionalData: { hichat: "media", id, header: HEADER, slotLength: SLOT }, getBuffer: () => buffer,
    });
    return { buffer, states };
  };
  const frame = (more: object = {}) =>
    send({ type: "video", capture: 1, id: 5, slot: 1, width: 4, height: 2, at: 10, revision: 0, ...more });
  return { ...media, send, ring, frame, calls, releaseBuffer, handlers };
}

const OPENED = { id: 1, width: 4, height: 2, surface: "window" };

beforeEach(() => {
  written.length = 0;
  generators.length = 0;
  vi.stubGlobal("MediaStreamTrackGenerator", FakeGenerator);
  vi.stubGlobal("MediaStream", class {
    tracks: unknown[];
    constructor(tracks: unknown[]) { this.tracks = tracks; }
    getVideoTracks() { return this.tracks; }
  });
  vi.stubGlobal("OverconstrainedError", class extends Error {
    constraint: string;
    constructor(constraint: string) { super(constraint); this.constraint = constraint; }
  });
  vi.stubGlobal("VideoFrame", class {
    init: VideoFrameBufferInit;
    bytes: number[];
    closed = false;
    constructor(bytes: Uint8Array, init: VideoFrameBufferInit) { this.bytes = [...bytes]; this.init = init; }
    close() { this.closed = true; }
  });
});
afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe("constraints", () => {
  it("become one box, one rate and the cursor", () => {
    expect(wantedFrom({})).toEqual({ width: null, height: null, frameRate: null, cursor: true });
    expect(wantedFrom({
      width: { ideal: 1920 }, height: 1080, frameRate: { ideal: 60, max: 30 }, cursor: "never",
    } as MediaTrackConstraints)).toEqual({ width: 1920, height: 1080, frameRate: 30, cursor: false });
    expect(wantedFrom({}, false).cursor).toBe(false);
    expect(wantedFrom({ cursor: { ideal: "motion" } } as MediaTrackConstraints, false).cursor).toBe(true);
    expect(() => wantedFrom({ width: { ideal: -1 } })).toThrow(TypeError);
  });
});

describe("getDisplayMedia", () => {
  it("can be wrapped like the browser's own", () => {
    const devices = {} as MediaDevices;
    const own = vi.fn();
    installDisplayCapture({ navigator: { mediaDevices: devices } }, own);
    expect(devices.getDisplayMedia).toBe(own);
    devices.getDisplayMedia = vi.fn();
    expect(devices.getDisplayMedia).not.toBe(own);
    installDisplayCapture({}, own);
  });

  it("says no as the browser does", async () => {
    const refused = setup({ open_display_capture: null });
    await expect(refused.getDisplayMedia()).rejects.toMatchObject({ name: "NotAllowedError" });
    const broken = setup({ open_display_capture: new Error("no device") });
    await expect(broken.getDisplayMedia()).rejects.toMatchObject({ name: "NotReadableError" });
    const { getDisplayMedia, calls } = setup();
    await expect(getDisplayMedia({ video: false })).rejects.toThrow(TypeError);
    await expect(getDisplayMedia({ video: { width: { exact: 5 } } })).rejects.toThrow(TypeError);
    await expect(getDisplayMedia({ video: { frameRate: { min: 5 } } })).rejects.toThrow(TypeError);
    expect(calls).toEqual([]);
  });

  it("shows pictures and gives every slot back", async () => {
    const { getDisplayMedia, ring, frame } = setup({ open_display_capture: OPENED });
    const { states } = ring(5);
    const [track] = (await getDisplayMedia({ video: { frameRate: 60 } })).getVideoTracks();
    frame();
    expect(states[1]).toBe(0);
    expect(written).toHaveLength(1);
    expect(written[0].bytes).toEqual(Array.from({ length: 12 }, (_, at) => SLOT + at));
    expect(written[0].init).toMatchObject({ format: "NV12", codedWidth: 4, codedHeight: 2, timestamp: 10 });
    expect(track.getSettings()).toMatchObject({ width: 4, height: 2, frameRate: 60, displaySurface: "window" });
    expect(track.getConstraints()).toEqual({ frameRate: 60 });

    // A consumer that is behind costs a picture, not a slot.
    generators[0].desiredSize = 0;
    states[0] = 1;
    frame({ slot: 0, width: 2 });
    expect([written.length, states[0], track.getSettings().width]).toEqual([1, 0, 2]);
  });

  it("copes with messages that overtake each other", async () => {
    let open = (_: unknown) => {};
    const { getDisplayMedia, ring, frame, send } = setup({
      open_display_capture: new Promise((done) => { open = done; }),
    });
    const stream = getDisplayMedia();
    frame({ slot: 0 });
    frame({ slot: 1, at: 11 });
    const { states } = ring(5);
    // Only the newest waits for the answer.
    expect([...states.slice(0, 2)]).toEqual([0, 1]);
    open(OPENED);
    const [track] = (await stream).getVideoTracks();
    expect(written.map(({ init }) => init.timestamp)).toEqual([11]);
    track.stop();
    states[0] = 1;
    frame({ slot: 0 });
    expect([written.length, states[0]]).toEqual([1, 0]);

    send({ type: "video-end", capture: 2 });
    const next = setup({ open_display_capture: { ...OPENED, id: 2 } });
    next.send({ type: "video-end", capture: 2 });
    await next.getDisplayMedia();
    expect(generators.at(-1)?.closed).toBe(true);
  });

  it("stops the shell's capture with the last track only", async () => {
    const { getDisplayMedia, calls } = setup({ open_display_capture: OPENED });
    const [track] = (await getDisplayMedia()).getVideoTracks();
    const copy = track.clone();
    expect(copy.getSettings().displaySurface).toBe("window");
    track.stop();
    track.stop();
    expect(calls).toHaveLength(1);
    copy.stop();
    copy.stop();
    expect(calls.slice(1)).toEqual([["stop_display_capture", { id: 1 }]]);
  });

  it("ends the tracks when the source ends, and asks nothing of the shell", async () => {
    const { getDisplayMedia, send, calls } = setup({ open_display_capture: OPENED });
    await getDisplayMedia();
    send({ type: "video-end", capture: 1 });
    expect(generators[0].closed).toBe(true);
    expect(calls).toHaveLength(1);
  });

  it("applies constraints and waits for the first such picture", async () => {
    const { getDisplayMedia, ring, frame, calls } = setup({ open_display_capture: OPENED, update_display_capture: 1 });
    ring(5);
    const video = { cursor: "never" } as MediaTrackConstraints;
    const [track] = (await getDisplayMedia({ video })).getVideoTracks();
    let done = false;
    const applied = track.applyConstraints({ width: { ideal: 2 }, frameRate: 5 }).then(() => { done = true; });
    await vi.waitFor(() => expect(calls).toHaveLength(2));
    frame();
    await Promise.resolve();
    expect(done).toBe(false);
    frame({ width: 2, revision: 1 });
    await applied;
    expect(calls[1][1]).toEqual({ id: 1, wanted: { width: 2, height: null, frameRate: 5, cursor: false } });
    expect(track.getSettings()).toMatchObject({ width: 2, frameRate: 5, cursor: "never" });
    expect(track.getConstraints()).toEqual({ width: { ideal: 2 }, frameRate: 5 });
    await expect(track.applyConstraints({ width: { exact: 9 } })).rejects.toMatchObject({ constraint: "width" });
    expect(track.getConstraints()).toEqual({ width: { ideal: 2 }, frameRate: 5 });
  });
});

describe("order", () => {
  it("sends the next command after the answer to the one before, but not after a slow start", async () => {
    let answer = (_: unknown) => {};
    const { api, calls } = setup({
      reserve_system_capture: new Promise((done) => { answer = done; }),
      start_system_capture: 7,
      wait_system_capture: new Promise(() => {}),
      stop_system_capture: new Error("no"),
      start_system_capture_diagnostic: ["token", 8],
    });
    void api.reserveSystemCaptureLease({ kind: "guild", source: "x" });
    void api.startSystemCaptureLease("a");
    const failed = expect(api.releaseSystemCaptureLease("a")).rejects.toThrow("no");
    const status = api.getSystemCaptureStatus();
    await Promise.resolve();
    expect(calls.map(([name]) => name)).toEqual(["reserve_system_capture"]);
    answer("a");
    await failed;
    await status;
    expect(calls.map(([name]) => name)).toEqual([
      "reserve_system_capture", "start_system_capture", "wait_system_capture", "stop_system_capture",
      "get_system_capture_status",
    ]);
    expect(calls[2][1]).toEqual({ run: 7 });
  });

  it("gives a diagnostic's token after its start", async () => {
    const { api, calls } = setup({ start_system_capture_diagnostic: ["token", 8] });
    expect(await api.startSystemCaptureDiagnostic()).toBe("token");
    expect(calls.at(-1)).toEqual(["wait_system_capture", { run: 8 }]);
  });
});

describe("events", () => {
  it("hands sound to its lease, or to the older listeners", () => {
    const { api, send, ring, releaseBuffer } = setup();
    const [lease, data, header] = [vi.fn(), vi.fn(), vi.fn()];
    api.onSystemCaptureLeaseEvent(lease);
    api.onCaptureAudioData(data);
    api.onCaptureAudioHeader(header);
    const chunk = { type: "audio", event: "data", value: { id: 5, slot: 0, length: 3 } };
    send({ ...chunk, lease: "a" });
    expect(lease).not.toHaveBeenCalled();
    const { buffer, states } = ring(5);
    expect(lease).toHaveBeenCalledExactlyOnceWith({ leaseId: "a", type: "data", value: new Uint8Array([0, 1, 2]) });
    expect(states[0]).toBe(0);
    // A copy: the slot is written again at once.
    new Uint8Array(buffer, HEADER)[0] = 99;
    expect(lease.mock.calls[0][0].value[0]).toBe(0);
    send({ type: "audio", event: "stopped", lease: "a", value: null });
    expect(lease).toHaveBeenLastCalledWith({ leaseId: "a", type: "stopped" });
    expect(data).not.toHaveBeenCalled();

    send({ type: "audio", event: "header", value: { channels: 2 } });
    send(chunk);
    expect(header).toHaveBeenCalledExactlyOnceWith({ channels: 2 });
    expect(data).toHaveBeenCalledOnce();
    api.removeCaptureListeners();
    send(chunk);
    expect(data).toHaveBeenCalledOnce();

    send({ type: "buffer-end", id: 5 });
    expect(releaseBuffer).toHaveBeenCalledExactlyOnceWith(buffer);
  });

  it("subscribes and unsubscribes synchronously, and ignores other messages", () => {
    const { api, send, handlers } = setup();
    const [first, second, diagnostic] = [vi.fn(), vi.fn(), vi.fn()];
    vi.spyOn(console, "error").mockImplementation(() => {});
    const stop = api.onShowScreenPicker(first.mockImplementation(() => { throw new Error("x"); }));
    api.onShowScreenPicker(second);
    api.onScreenPickerDiagnostic(diagnostic);
    send({ type: "picker-show", sources: [1] });
    stop();
    send({ type: "picker-show", sources: [2] });
    expect(first.mock.calls).toEqual([[[1]]]);
    expect(second.mock.calls).toEqual([[[1]], [[2]]]);
    send({ type: "picker-diagnostic", phase: "picker_shown", timestamp: 1 });
    expect(diagnostic).toHaveBeenCalledExactlyOnceWith({ phase: "picker_shown", timestamp: 1 });
    for (const data of [null, "text", 5, { type: "picker-show" }]) handlers.message({ data });
    expect(second).toHaveBeenCalledTimes(2);
  });

  it("does not throw where a member returns nothing", async () => {
    vi.spyOn(console, "warn").mockImplementation(() => {});
    const { api, calls } = setup({ answer_screen_picker: new Error("no") });
    api.sendScreenPickerResult(null);
    await vi.waitFor(() => expect(console.warn).toHaveBeenCalled());
    expect(calls).toEqual([["answer_screen_picker", { source: null }]]);
  });
});
