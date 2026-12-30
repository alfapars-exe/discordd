import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { act, cleanup, render } from "@testing-library/react";
import WaveformTrimmer from "./WaveformTrimmer";

const contexts: { close: ReturnType<typeof vi.fn>; decodeAudioData: ReturnType<typeof vi.fn> }[] = [];
const channelData = vi.fn(() => new Float32Array(100));

beforeEach(() => {
  contexts.length = 0;
  channelData.mockClear();
  vi.stubGlobal("ResizeObserver", class { observe() {} disconnect() {} });
  vi.stubGlobal("AudioContext", class {
    close = vi.fn().mockResolvedValue(undefined);
    decodeAudioData = vi.fn().mockResolvedValue({ getChannelData: channelData });
    constructor() { contexts.push(this); }
  });
  vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(null);
});
afterEach(() => { cleanup(); vi.unstubAllGlobals(); vi.restoreAllMocks(); });

const trimmer = <WaveformTrimmer fileUrl="blob:a" totalDurationMs={1000} maxDurationMs={1000} trimStart={0}
  trimEnd={1000} onTrimChange={() => {}} isPlaying={false} onTogglePlay={() => {}} />;

it.each([
  ["a decoded file", () => Promise.resolve({ arrayBuffer: async () => new ArrayBuffer(8) })],
  ["a file that cannot be read", () => Promise.reject(new Error("gone"))],
])("closes the audio context exactly once after %s", async (_name, load) => {
  vi.stubGlobal("fetch", vi.fn(load));
  render(trimmer);
  await act(async () => { await new Promise((done) => setTimeout(done, 0)); });
  expect(contexts.length).toBeGreaterThan(0);
  for (const context of contexts) expect(context.close).toHaveBeenCalledTimes(1);
});

it("ignores audio that arrives after the trimmer closed", async () => {
  let deliver!: (value: unknown) => void;
  vi.stubGlobal("fetch", vi.fn(() => new Promise((resolve) => { deliver = resolve; })));
  const view = render(trimmer);
  view.unmount();
  deliver({ arrayBuffer: async () => new ArrayBuffer(8) });
  await act(async () => { await new Promise((done) => setTimeout(done, 0)); });
  expect(channelData).not.toHaveBeenCalled();
  expect(contexts.at(-1)!.close).toHaveBeenCalledTimes(1);
});
