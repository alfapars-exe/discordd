import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { clearScreenShareDiagnostics, getScreenShareDiagnostics, recordScreenShareDiagnostic } from "./screenShareDiagnostics";
import { publishAuthGenerationChange, publishAuthOwnerChange } from "../api/authSessionEvents";

let now = 0;
beforeEach(() => { now = 0; clearScreenShareDiagnostics(); vi.spyOn(performance, "now").mockImplementation(() => now); });
afterEach(() => vi.restoreAllMocks());

it("keeps only the last sixty seconds and bounds samples even when a clock stalls", () => {
  recordScreenShareDiagnostic({ direction: "publisher", trackSid: "TR_one", fps: 30 });
  now = 60_001;
  expect(getScreenShareDiagnostics()).toEqual([]);
  for (let i = 0; i < 300; i++) recordScreenShareDiagnostic({ direction: "receiver", trackSid: "TR_two", fps: i });
  expect(getScreenShareDiagnostics()).toHaveLength(240);
  expect(getScreenShareDiagnostics()[0].fps).toBe(60);
  clearScreenShareDiagnostics();
  expect(getScreenShareDiagnostics()).toEqual([]);
});

it("retains metrics but drops peer identities, addresses, credentials, reports and unbounded strings", () => {
  recordScreenShareDiagnostic({ direction: "receiver", trackSid: "TR_one", fps: 30,
    candidateProtocol: "udp", candidateType: "relay", grade: "fair", visible: true,
    publisherId: "secret-user", address: "192.0.2.1", token: "secret", report: { anything: "private" },
    codec: "video/H264", decodeMsPerFrame: Infinity, constructor: "private", layers: [{ fps: 20, password: "secret" }],
  });
  expect(globalThis.__hichatScreenShareDoctor?.()).toEqual([{
    direction: "receiver", trackSid: "TR_one", fps: 30, candidateProtocol: "udp", candidateType: "relay",
    grade: "fair", visible: true, codec: "video/H264", layers: [{ fps: 20 }], ageMs: 0,
  }]);
});

it("copies nested metrics and evicts using receipt time rather than caller or wall-clock timestamps", () => {
  const layers = [{ fps: 30 }];
  recordScreenShareDiagnostic({ direction: "publisher", trackSid: "TR_one", timestamp: 999_999_999, layers });
  layers[0].fps = 1;
  const first = getScreenShareDiagnostics();
  (first[0].layers as { fps: number }[])[0].fps = 2;
  expect((getScreenShareDiagnostics()[0].layers as { fps: number }[])[0].fps).toBe(30);
  now = 61_000;
  expect(getScreenShareDiagnostics()).toEqual([]);
});

it("clears history at logout, account switch and authentication generation boundaries", () => {
  publishAuthOwnerChange("owner-a");
  recordScreenShareDiagnostic({ direction: "publisher", trackSid: "TR_one", fps: 30 });
  publishAuthOwnerChange("owner-b");
  expect(getScreenShareDiagnostics()).toEqual([]);
  recordScreenShareDiagnostic({ direction: "receiver", trackSid: "TR_two", fps: 30 });
  publishAuthOwnerChange(null);
  expect(getScreenShareDiagnostics()).toEqual([]);
  recordScreenShareDiagnostic({ direction: "receiver", trackSid: "TR_three", fps: 30 });
  publishAuthGenerationChange(10);
  expect(getScreenShareDiagnostics()).toEqual([]);
});

it("retains explicit unavailable-RTP outage evidence without adding fabricated frame measurements", () => {
  recordScreenShareDiagnostic({ direction: "receiver", trackSid: "TR_pending", statsUnavailable: true,
    transportMuted: true, transportMutedMs: 2000, streamPaused: true, streamPausedMs: 2000, grade: "poor" });
  expect(getScreenShareDiagnostics()[0]).toEqual({ direction: "receiver", trackSid: "TR_pending", statsUnavailable: true,
    transportMuted: true, transportMutedMs: 2000, streamPaused: true, streamPausedMs: 2000, grade: "poor", ageMs: 0 });
});
