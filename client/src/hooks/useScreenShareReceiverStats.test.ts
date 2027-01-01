import { act, renderHook } from "@testing-library/react";
import { ConnectionState, RoomEvent, Track, type Room } from "livekit-client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { useScreenShareReceiverStats } from "./useScreenShareReceiverStats";
import { publishAuthGenerationChange, publishAuthOwnerChange } from "../api/authSessionEvents";

const mocks = vi.hoisted(() => ({ grade: vi.fn(), clear: vi.fn(), history: vi.fn(), log: vi.fn(), diagnostic: vi.fn(),
  presentation: vi.fn(), visibility: vi.fn(), deliveryCap: vi.fn(() => true) }));
vi.mock("../stores/voiceStore", () => ({ useVoiceStore: { getState: () => ({
  setScreenShareQualityGrade: mocks.grade, clearScreenShareQualityGrade: mocks.clear, pushScreenShareQualityHistoryPoint: mocks.history,
}) } }));
vi.mock("../api/clientLog", () => ({ logOptionalTelemetry: mocks.log }));
vi.mock("../webrtc/screenShareDiagnostics", () => ({ recordScreenShareDiagnostic: mocks.diagnostic }));
vi.mock("../video/videoVisibilityCoordinator", () => ({ getVideoVisibilityDiagnostics: mocks.visibility, setScreenShareDeliveryCap: mocks.deliveryCap }));
vi.mock("../video/videoPresentationDiagnostics", () => ({ getVideoPresentationDiagnostics: mocks.presentation }));

let now = 0;
beforeEach(() => {
  vi.useFakeTimers(); vi.clearAllMocks(); now = 0;
  vi.spyOn(performance, "now").mockImplementation(() => now);
  mocks.presentation.mockReturnValue({ visible: true, visibilityGeneration: "main-1" });
  mocks.visibility.mockReturnValue(null);
  publishAuthOwnerChange("viewer"); publishAuthGenerationChange(1);
});
afterEach(() => { publishAuthOwnerChange(null); vi.restoreAllMocks(); vi.useRealTimers(); });

function report(seconds: number, overrides: Record<string, unknown> = {}) {
  return new Map([["video", { id: "video", ssrc: 1, type: "inbound-rtp", kind: "video", bytesReceived: 1000 + seconds * 125000,
    framesDecoded: 100 + seconds * 30, framesReceived: 100 + seconds * 30, framesDropped: 0,
    freezeCount: 0, totalFreezesDuration: 0, pauseCount: 0, totalPausesDuration: 0,
    jitterBufferDelay: seconds * 0.9, jitterBufferEmittedCount: seconds * 30,
    packetsLost: 0, packetsReceived: 100 + seconds * 50, nackCount: 0, firCount: 0, pliCount: 0,
    frameWidth: 1920, frameHeight: 1080, totalDecodeTime: seconds * 0.15, ...overrides }]]) as unknown as RTCStatsReport;
}
function fixture(initialReport?: RTCStatsReport) {
  let seconds = 0, overrides: Record<string, unknown> = {};
  const getStats = vi.fn(async () => initialReport ?? report(seconds, overrides));
  const raw = Object.assign(new EventTarget(), { readyState: "live", muted: false });
  const track = { mediaStreamTrack: raw, receiver: { getStats }, isMuted: false, streamState: Track.StreamState.Active };
  const publication = { trackSid: "sid", source: Track.Source.ScreenShare, isSubscribed: true, isEnabled: true, isMuted: false, track };
  const participant = { identity: "publisher", name: "Publisher", trackPublications: new Map([["sid", publication]]) };
  const room = { state: ConnectionState.Connected, remoteParticipants: new Map([["publisher", participant]]), on: vi.fn(), off: vi.fn() };
  const hook = renderHook(() => useScreenShareReceiverStats(room as unknown as Room));
  return { ...hook, raw, track, publication, participant, room, getStats,
    override(next: Record<string, unknown>) { overrides = next; },
    async tick(count = 1) { for (let index = 0; index < count; index++) { seconds++; now += 1000; await act(async () => { await vi.advanceTimersByTimeAsync(1000); }); } },
    emit(event: RoomEvent, ...args: unknown[]) { room.on.mock.calls.find(([name]) => name === event)![1](...args); },
  };
}

it("samples locally each second and preserves ten-second consent-gated summaries", async () => {
  const f = fixture();
  try {
    await act(async () => {});
    await f.tick(9);
    expect(mocks.diagnostic).toHaveBeenCalledTimes(9);
    expect(mocks.log).not.toHaveBeenCalled();
    await f.tick();
    expect(mocks.log).toHaveBeenCalledExactlyOnceWith("screen_share_receiver_stats", expect.objectContaining({ intervalSec: 10, fps: 30, kbps: 1000, quality: "good", decodeMsPerFrame: 5 }));
    expect(mocks.diagnostic).toHaveBeenLastCalledWith(expect.objectContaining({ direction: "receiver", intervalMs: 1000, fps: 30, inboundProgress: true, decodedProgress: true }));
    expect(mocks.history).toHaveBeenCalledOnce();
    expect(f.getStats).toHaveBeenCalledTimes(11);
  } finally { f.unmount(); }
});

it("keeps a stationary low-traffic screen healthy without inventing a freeze", async () => {
  const f = fixture();
  f.getStats.mockImplementation(async () => report(0));
  try { await act(async () => {}); await f.tick(10);
    expect(mocks.grade).toHaveBeenLastCalledWith("publisher", "good");
    expect(mocks.log).toHaveBeenLastCalledWith("screen_share_receiver_stats", expect.objectContaining({ fps: 0, kbps: 0, quality: "good" }));
  } finally { f.unmount(); }
});

it.each(["hidden", "disabled", "publisher-muted", "unsubscribed", "reconnecting"])("does not measure intentional inactivity: %s", async kind => {
  const f = fixture();
  try { await act(async () => {}); await f.tick(); mocks.diagnostic.mockClear();
    if (kind === "hidden") mocks.presentation.mockReturnValue({ visible: false, visibilityGeneration: "hidden" });
    if (kind === "disabled") f.publication.isEnabled = false;
    if (kind === "publisher-muted") f.publication.isMuted = true;
    if (kind === "unsubscribed") f.publication.isSubscribed = false;
    if (kind === "reconnecting") f.room.state = ConnectionState.Reconnecting;
    await f.tick(3);
    expect(mocks.diagnostic).not.toHaveBeenCalled();
    expect(f.getStats).toHaveBeenCalledTimes(2);
    f.publication.isEnabled = true; f.publication.isMuted = false; f.raw.muted = false; f.track.streamState = Track.StreamState.Active;
    f.publication.isSubscribed = true; f.room.state = ConnectionState.Connected;
    mocks.presentation.mockReturnValue({ visible: true, visibilityGeneration: "main-2" });
    await f.tick(); expect(mocks.diagnostic).not.toHaveBeenCalled();
    await f.tick(); expect(mocks.diagnostic).toHaveBeenCalledOnce();
  } finally { f.unmount(); }
});

it("retains visible raw-mute evidence and reports a sustained outage without discarding its baseline", async () => {
  const f = fixture();
  try { await act(async () => {}); await f.tick();
    mocks.diagnostic.mockClear(); mocks.clear.mockClear();
    f.raw.muted = true; f.getStats.mockImplementation(async () => report(1));
    await f.tick(); expect(mocks.grade).toHaveBeenLastCalledWith("publisher", "good");
    await f.tick(); expect(mocks.grade).toHaveBeenLastCalledWith("publisher", "good");
    await f.tick();
    expect(mocks.diagnostic).toHaveBeenCalledTimes(3);
    expect(mocks.diagnostic).toHaveBeenLastCalledWith(expect.objectContaining({ transportMuted: true, transportMutedMs: 2000, visible: true, inboundProgress: false, decodedProgress: false, grade: "poor" }));
    expect(mocks.clear).not.toHaveBeenCalled();
    f.raw.muted = false; f.getStats.mockImplementation(async () => report(2));
    await f.tick();
    expect(mocks.diagnostic).toHaveBeenLastCalledWith(expect.objectContaining({ transportMuted: false, transportMutedMs: 0, inboundProgress: true, decodedProgress: true, grade: "good" }));
  } finally { f.unmount(); }
});

it("caps only a sustained poor visible subscription and restores it after stable recovery", async () => {
  const f = fixture();
  try { await act(async () => {}); await f.tick();
    f.override({ freezeCount: 1, totalFreezesDuration: 1 }); await f.tick();
    expect(mocks.deliveryCap).toHaveBeenLastCalledWith(f.publication, { width: 1280, height: 720, fps: 30 });
    // The browser's cumulative freeze counter reset re-baselines once.
    f.override({}); await f.tick(11);
    expect(mocks.deliveryCap).toHaveBeenLastCalledWith(f.publication, null);
  } finally { f.unmount(); }
});

it("preserves visible SFU congestion-pause evidence and resets its timer when running resumes", async () => {
  const f = fixture();
  try { await act(async () => {}); await f.tick();
    f.track.streamState = Track.StreamState.Paused; f.getStats.mockImplementation(async () => report(1));
    await f.tick(2); expect(mocks.grade).toHaveBeenLastCalledWith("publisher", "good");
    await f.tick();
    expect(mocks.diagnostic).toHaveBeenLastCalledWith(expect.objectContaining({ streamPaused: true, streamPausedMs: 2000, grade: "poor" }));
    f.track.streamState = Track.StreamState.Active; f.getStats.mockImplementation(async () => report(2));
    await f.tick();
    expect(mocks.diagnostic).toHaveBeenLastCalledWith(expect.objectContaining({ streamPaused: false, streamPausedMs: 0, grade: "good" }));
  } finally { f.unmount(); }
});

it("samples visible overlay demand while the main document is hidden without fabricating presented frames", async () => {
  mocks.presentation.mockReturnValue({ visible: false, visibilityGeneration: "", presentedFrames: undefined });
  mocks.visibility.mockReturnValue({ visible: true, mainVisible: false, overlayVisible: true, visibilityGeneration: 1 });
  const f = fixture();
  try { await act(async () => {}); await f.tick(2);
    expect(mocks.diagnostic).toHaveBeenCalledTimes(2);
    expect(mocks.diagnostic).toHaveBeenLastCalledWith(expect.objectContaining({ visible: true, presentedProgress: undefined, grade: "good" }));
  } finally { f.unmount(); }
});

it.each([RoomEvent.TrackUnsubscribed, RoomEvent.ParticipantDisconnected])("ignores a pending old report after %s and a reused SID", async event => {
  const f = fixture();
  try { await act(async () => {});
    let finish!: (value: RTCStatsReport) => void;
    f.getStats.mockImplementationOnce(() => new Promise(resolve => { finish = resolve; }));
    await f.tick();
    if (event === RoomEvent.ParticipantDisconnected) f.emit(event, f.participant);
    else f.emit(event, f.track, f.publication, f.participant);
    const nextGetStats = vi.fn(async () => report(20 + now / 1000));
    f.publication.track = { ...f.track, receiver: { getStats: nextGetStats } };
    await f.tick();
    await act(async () => finish(report(500)));
    expect(mocks.diagnostic).not.toHaveBeenCalled();
    await f.tick();
    expect(mocks.diagnostic).toHaveBeenCalledOnce();
    expect(mocks.diagnostic).toHaveBeenLastCalledWith(expect.objectContaining({ fps: 30, kbps: 1000 }));
  } finally { f.unmount(); }
});

it("serializes receiver sampling and drops a report after raw receiver replacement", async () => {
  const f = fixture();
  try { await act(async () => {});
    let finish!: (value: RTCStatsReport) => void;
    f.getStats.mockImplementationOnce(() => new Promise(resolve => { finish = resolve; }));
    await f.tick(3); expect(f.getStats).toHaveBeenCalledTimes(2);
    f.track.mediaStreamTrack = Object.assign(new EventTarget(), { readyState: "live", muted: false });
    await act(async () => finish(report(10)));
    expect(mocks.diagnostic).not.toHaveBeenCalled();
    await f.tick(); expect(mocks.diagnostic).not.toHaveBeenCalled();
    await f.tick(); expect(mocks.diagnostic).toHaveBeenCalledOnce();
  } finally { f.unmount(); }
});

it.each(["ssrc", "counter-reset", "visibility-cycle", "reconnect"])("rebaselines %s without false rates or telemetry", async kind => {
  const f = fixture();
  try { await act(async () => {}); await f.tick(); mocks.diagnostic.mockClear();
    if (kind === "ssrc") f.override({ ssrc: 2 });
    if (kind === "counter-reset") f.getStats.mockImplementation(async () => report(now / 1000 - 2));
    if (kind === "visibility-cycle") mocks.presentation.mockReturnValue({ visible: true, visibilityGeneration: "main-3" });
    if (kind === "reconnect") f.emit(RoomEvent.ConnectionStateChanged, ConnectionState.Reconnecting);
    await f.tick(); expect(mocks.diagnostic).not.toHaveBeenCalled();
    await f.tick(); expect(mocks.diagnostic).toHaveBeenCalledOnce();
    expect(mocks.log).not.toHaveBeenCalled();
  } finally { f.unmount(); }
});

it("distinguishes inbound frames with stalled decoding from a stationary sender", async () => {
  const f = fixture(); f.override({ framesDecoded: 100 });
  try { await act(async () => {}); await f.tick(2);
    expect(mocks.grade).toHaveBeenLastCalledWith("publisher", "poor");
    expect(mocks.diagnostic).toHaveBeenLastCalledWith(expect.objectContaining({ inboundProgress: true, decodedProgress: false, framesReceived: 30 }));
  } finally { f.unmount(); }
});

it("detects decoded progress without presentation only when compositor counters are available", async () => {
  mocks.presentation.mockReturnValue({ visible: true, visibilityGeneration: "main", presentationGeneration: 1, presentedFrames: 20 });
  const f = fixture();
  try { await act(async () => {}); await f.tick(2);
    expect(mocks.grade).toHaveBeenLastCalledWith("publisher", "poor");
    mocks.presentation.mockReturnValue({ visible: true, visibilityGeneration: "main", presentationGeneration: 2, presentedFrames: 0 });
    await f.tick(); expect(mocks.grade).toHaveBeenLastCalledWith("publisher", "good");
  } finally { f.unmount(); }
});

it("rejects nonmonotonic time and a suspended sampling window", async () => {
  const f = fixture();
  try { await act(async () => {});
    await act(async () => { await vi.advanceTimersByTimeAsync(1000); });
    expect(mocks.diagnostic).not.toHaveBeenCalled();
    now = 20_000;
    await act(async () => { await vi.advanceTimersByTimeAsync(1000); });
    expect(mocks.diagnostic).not.toHaveBeenCalled();
    await f.tick(); expect(mocks.diagnostic).not.toHaveBeenCalled();
    await f.tick(); expect(mocks.diagnostic).toHaveBeenCalledOnce();
  } finally { f.unmount(); }
});

it.each(["owner", "generation"])("an old pending sample cannot repopulate diagnostics after auth %s changes", async kind => {
  const f = fixture();
  try { await act(async () => {});
    let finish!: (value: RTCStatsReport) => void;
    f.getStats.mockImplementationOnce(() => new Promise(resolve => { finish = resolve; }));
    await f.tick();
    if (kind === "owner") publishAuthOwnerChange("other-viewer"); else publishAuthGenerationChange(2);
    await act(async () => finish(report(100)));
    await f.tick(2);
    expect(mocks.diagnostic).not.toHaveBeenCalled();
    expect(mocks.log).not.toHaveBeenCalled();
  } finally { f.unmount(); }
});

it("retires baselines even when the SDK cleared a disconnected participant's publications first", async () => {
  const f = fixture();
  try { await act(async () => {}); await f.tick(); mocks.clear.mockClear();
    f.participant.trackPublications.clear(); f.room.remoteParticipants.clear();
    f.emit(RoomEvent.ParticipantDisconnected, f.participant);
    expect(mocks.clear).toHaveBeenCalledWith("publisher");
    const count = mocks.diagnostic.mock.calls.length;
    await f.tick(2); expect(mocks.diagnostic).toHaveBeenCalledTimes(count);
  } finally { f.unmount(); }
});

it.each(["raw", "sfu"])("a brief %s recovery between polls resets the sustained-outage timer", async kind => {
  const f = fixture();
  try { await act(async () => {}); await f.tick();
    if (kind === "raw") f.raw.muted = true; else f.track.streamState = Track.StreamState.Paused;
    await f.tick(2);
    if (kind === "raw") f.raw.dispatchEvent(new Event("unmute"));
    else f.emit(RoomEvent.TrackStreamStateChanged, f.publication, Track.StreamState.Active, f.participant);
    await f.tick();
    expect(mocks.grade).toHaveBeenLastCalledWith("publisher", "good");
    expect(mocks.diagnostic).toHaveBeenLastCalledWith(expect.objectContaining(kind === "raw" ? { transportMutedMs: 0 } : { streamPausedMs: 0 }));
  } finally { f.unmount(); }
});

it.each(["raw", "sfu"])("diagnoses a visible %s outage before the first RTP row without inventing frame or bitrate measurements", async kind => {
  const f = fixture(new Map() as unknown as RTCStatsReport);
  if (kind === "raw") f.raw.muted = true; else f.track.streamState = Track.StreamState.Paused;
  try { await act(async () => {}); await f.tick(2);
    const sample = mocks.diagnostic.mock.calls.at(-1)![0];
    expect(sample).toMatchObject({ statsUnavailable: true, grade: "poor", visible: true });
    expect(sample).toMatchObject(kind === "raw" ? { transportMutedMs: 2000 } : { streamPausedMs: 2000 });
    expect(sample).not.toHaveProperty("fps"); expect(sample).not.toHaveProperty("kbps");
    expect(sample).not.toHaveProperty("decodedProgress");
    f.raw.muted = false; f.track.streamState = Track.StreamState.Active;
    f.getStats.mockImplementation(async () => report(now / 1000));
    const count = mocks.diagnostic.mock.calls.length;
    await f.tick(); expect(mocks.diagnostic).toHaveBeenCalledTimes(count);
    await f.tick();
    expect(mocks.diagnostic).toHaveBeenLastCalledWith(expect.objectContaining({ statsUnavailable: false, fps: 30, kbps: 1000, grade: "good" }));
  } finally { f.unmount(); }
});

it("retains transport status on getStats failure and never logs the exception or fake RTP values", async () => {
  const f = fixture(new Map() as unknown as RTCStatsReport); f.raw.muted = true;
  f.getStats.mockRejectedValue(new Error("private transport details"));
  try { await act(async () => {}); await f.tick(10);
    expect(mocks.grade).toHaveBeenLastCalledWith("publisher", "poor");
    expect(mocks.log).toHaveBeenCalledExactlyOnceWith("screen_share_receiver_stats", expect.objectContaining({ statsUnavailable: true, quality: "poor", intervalSec: 10 }));
    const summary = mocks.log.mock.calls[0][1];
    expect(summary).not.toHaveProperty("fps"); expect(summary).not.toHaveProperty("kbps");
    expect(JSON.stringify(mocks.diagnostic.mock.calls)).not.toContain("private transport details");
  } finally { f.unmount(); }
});

it("keeps unknown stats neutral and preserves a ten-second upload interval across missing/live report transitions", async () => {
  const f = fixture(new Map() as unknown as RTCStatsReport);
  try { await act(async () => {}); await f.tick(10);
    expect(mocks.grade).not.toHaveBeenCalled();
    expect(mocks.log).toHaveBeenCalledTimes(1);
    f.getStats.mockImplementation(async () => report(now / 1000));
    await f.tick(5);
    f.getStats.mockImplementation(async () => new Map() as unknown as RTCStatsReport);
    await f.tick(5); expect(mocks.log).toHaveBeenCalledTimes(2);
    f.getStats.mockImplementation(async () => report(now / 1000));
    await f.tick(10); expect(mocks.log).toHaveBeenCalledTimes(2);
    await f.tick(); expect(mocks.log).toHaveBeenCalledTimes(3);
    expect(mocks.log).toHaveBeenLastCalledWith("screen_share_receiver_stats", expect.objectContaining({ statsUnavailable: false, intervalSec: 10, fps: 30 }));
  } finally { f.unmount(); }
});
