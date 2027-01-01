import { act, cleanup, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { LocalParticipant, LocalVideoTrack } from "livekit-client";
import { useScreenShareStats } from "./useScreenShareStats";
import { publishAuthGenerationChange, publishAuthOwnerChange } from "../api/authSessionEvents";

const state = vi.hoisted(() => ({
  isStreaming: true,
  screenSharePublisherWarning: null as "cpu" | "bandwidth" | null,
  setScreenSharePublisherWarning: vi.fn(),
}));
const record = vi.hoisted(() => vi.fn());
const telemetry = vi.hoisted(() => vi.fn());
vi.mock("../stores/voiceStore", () => ({ useVoiceStore: Object.assign((select: (value: typeof state) => unknown) => select(state), { getState: () => state }) }));
vi.mock("../webrtc/screenShareDiagnostics", () => ({ recordScreenShareDiagnostic: record }));
vi.mock("../api/clientLog", () => ({ logOptionalTelemetry: telemetry }));

function stats(reason = "none") {
  const seconds = performance.now() / 1000;
  return new Map([["video", { id: "video", type: "outbound-rtp", kind: "video", timestamp: performance.now(), ssrc: 1,
    bytesSent: seconds * 10_000, framesSent: seconds * 30, framesEncoded: seconds * 30, qualityLimitationReason: reason,
  }]]) as unknown as RTCStatsReport;
}
function makeSender() {
  return { getStats: vi.fn(async () => stats()), getParameters: vi.fn(() => ({ encodings: [{ active: true }] })) };
}
function fixture() {
  const primary = makeSender();
  const backup = makeSender();
  const track = { sender: primary, simulcastCodecs: new Map([["h264", { sender: backup }]]) } as unknown as LocalVideoTrack;
  const publication = { track, trackSid: "TR_screen" };
  const participant = { getTrackPublication: () => publication } as unknown as LocalParticipant;
  return { primary, backup, publication, participant };
}
async function advance(ms: number) { await act(() => vi.advanceTimersByTimeAsync(ms)); }

beforeEach(() => {
  vi.useFakeTimers({ toFake: ["setInterval", "clearInterval", "performance"] });
  state.isStreaming = true;
  state.screenSharePublisherWarning = null;
  state.setScreenSharePublisherWarning.mockReset().mockImplementation(reason => { state.screenSharePublisherWarning = reason; });
  record.mockClear(); telemetry.mockClear();
  publishAuthOwnerChange("sender-owner");
  publishAuthGenerationChange(1);
});
afterEach(() => { cleanup(); vi.useRealTimers(); });

it("records every second with primary and backup FPS separated and emits only a ten-second aggregate", async () => {
  const f = fixture();
  renderHook(() => useScreenShareStats(f.participant));
  await advance(1000);
  expect(record).toHaveBeenCalledOnce();
  expect(record.mock.calls[0][0]).toMatchObject({ direction: "publisher", trackSid: "TR_screen", fps: 30, kbps: 160,
    layers: [expect.objectContaining({ role: "primary", fps: 30 }), expect.objectContaining({ role: "backup", fps: 30 })] });
  expect(telemetry).not.toHaveBeenCalled();
  await advance(9000);
  expect(record).toHaveBeenCalledTimes(10);
  expect(telemetry).toHaveBeenCalledExactlyOnceWith("screen_share_stats", expect.objectContaining({ intervalSec: 10, fps: 30, kbps: 160 }));
});

it("waits for twenty seconds of sustained limitation and recovery, including backup encoders", async () => {
  const f = fixture();
  f.backup.getStats.mockImplementation(async () => stats("cpu"));
  renderHook(() => useScreenShareStats(f.participant));
  await advance(20_000);
  expect(state.screenSharePublisherWarning).toBeNull();
  await advance(1000);
  expect(state.screenSharePublisherWarning).toBe("cpu");
  f.backup.getStats.mockImplementation(async () => stats());
  await advance(20_000);
  expect(state.screenSharePublisherWarning).toBe("cpu");
  await advance(1000);
  expect(state.screenSharePublisherWarning).toBeNull();
});

it("does not overlap polls or accept a late report from the old publication", async () => {
  const f = fixture();
  let release!: (report: RTCStatsReport) => void;
  f.primary.getStats.mockImplementationOnce(() => new Promise(resolve => { release = resolve; }));
  renderHook(() => useScreenShareStats(f.participant));
  await advance(3000);
  expect(f.primary.getStats).toHaveBeenCalledOnce();
  expect(f.backup.getStats).toHaveBeenCalledOnce();
  const replacement = makeSender();
  f.publication.track = { sender: replacement } as unknown as LocalVideoTrack;
  f.publication.trackSid = "TR_new";
  await act(async () => release(stats()));
  expect(record).not.toHaveBeenCalled();
  await advance(2000);
  expect(record).toHaveBeenCalledOnce();
  expect(record.mock.calls[0][0]).toMatchObject({ trackSid: "TR_new", fps: 30 });
});

it("waits for remaining requests after one sender fails, and ignores reports after unmount", async () => {
  const f = fixture();
  let release!: (report: RTCStatsReport) => void;
  f.primary.getStats.mockRejectedValueOnce(new Error("renegotiating"));
  f.backup.getStats.mockImplementationOnce(() => new Promise(resolve => { release = resolve; }));
  const hook = renderHook(() => useScreenShareStats(f.participant));
  await advance(3000);
  expect(f.primary.getStats).toHaveBeenCalledOnce();
  hook.unmount();
  await act(async () => release(stats()));
  await advance(5000);
  expect(record).not.toHaveBeenCalled();
  expect(telemetry).not.toHaveBeenCalled();
});

it("rebaselines sender replacement and skips a disabled backup without spurious network traffic", async () => {
  const f = fixture();
  f.backup.getParameters.mockReturnValue({ encodings: [{ active: false }] });
  renderHook(() => useScreenShareStats(f.participant));
  await advance(1000);
  expect(f.backup.getStats).not.toHaveBeenCalled();
  expect(record.mock.calls[0][0]).toMatchObject({ kbps: 80, fps: 30 });
  const replacement = makeSender();
  f.publication.track.sender = replacement as unknown as RTCRtpSender;
  await advance(1000);
  expect(record).toHaveBeenCalledOnce();
  await advance(1000);
  expect(record).toHaveBeenCalledTimes(2);
  expect(record.mock.calls[1][0]).toMatchObject({ kbps: 80, fps: 30 });
});

it("does not upload early when an RTC report timestamp jumps, and clears warnings on stop", async () => {
  const f = fixture();
  for (const sender of [f.primary, f.backup]) sender.getStats.mockImplementation(async () => {
    const report = stats();
    const video = report.get("video");
    video.timestamp *= 20;
    return report;
  });
  const hook = renderHook(() => useScreenShareStats(f.participant));
  await advance(1000);
  expect(record).not.toHaveBeenCalled();
  expect(telemetry).not.toHaveBeenCalled();
  state.screenSharePublisherWarning = "cpu";
  state.isStreaming = false;
  hook.rerender();
  expect(state.screenSharePublisherWarning).toBeNull();
  await advance(20_000);
  expect(record).not.toHaveBeenCalled();
  expect(telemetry).not.toHaveBeenCalled();
});

it.each(["owner", "generation"])("rejects late reports after an auth %s change", async kind => {
  const f = fixture();
  let release!: (report: RTCStatsReport) => void;
  f.primary.getStats.mockImplementationOnce(() => new Promise(resolve => { release = resolve; }));
  renderHook(() => useScreenShareStats(f.participant));
  await advance(1000);
  if (kind === "owner") publishAuthOwnerChange("new-owner");
  else publishAuthGenerationChange(2);
  await act(async () => release(stats()));
  await advance(10_000);
  expect(record).not.toHaveBeenCalled();
  expect(telemetry).not.toHaveBeenCalled();
  expect(f.primary.getStats).toHaveBeenCalledOnce();
});

it("clears a warning when every sender is paused without mutating a newer session on cleanup", async () => {
  const f = fixture();
  renderHook(() => useScreenShareStats(f.participant));
  await advance(1000);
  state.screenSharePublisherWarning = "cpu";
  f.primary.getParameters.mockReturnValue({ encodings: [{ active: false }] });
  f.backup.getParameters.mockReturnValue({ encodings: [{ active: false }] });
  await advance(1000);
  expect(state.screenSharePublisherWarning).toBeNull();
  expect(record).toHaveBeenCalledOnce();
  state.screenSharePublisherWarning = "bandwidth";
  cleanup();
  expect(state.screenSharePublisherWarning).toBe("bandwidth");
});

it("clears a stale warning when outbound reports mark all video layers inactive", async () => {
  const f = fixture();
  renderHook(() => useScreenShareStats(f.participant));
  await advance(1000);
  state.screenSharePublisherWarning = "cpu";
  for (const sender of [f.primary, f.backup]) sender.getStats.mockImplementation(async () => {
    const report = stats("cpu"); report.get("video").active = false; return report;
  });
  await advance(1000);
  expect(state.screenSharePublisherWarning).toBeNull();
});
