import { expect, it } from "vitest";
import { calculateReceiverDeltas, captureReceiverBaseline, receiverCountersReset, summariseReceiverReport } from "./screenShareReceiverSample";

function report(video: Record<string, unknown>, extra: Array<[string, Record<string, unknown>]> = []) {
  return new Map([["video", { type: "inbound-rtp", kind: "video", id: "video", ssrc: 1, ...video }], ...extra]) as unknown as RTCStatsReport;
}
it("reads selected media transport without retaining addresses, candidate text or unrelated pairs", () => {
  const snap = summariseReceiverReport(report({ transportId: "transport", bytesReceived: 10 }, [
    ["transport", { type: "transport", selectedCandidatePairId: "pair" }],
    ["pair", { type: "candidate-pair", currentRoundTripTime: 0.044, localCandidateId: "local" }],
    ["local", { type: "local-candidate", protocol: "udp", candidateType: "relay", address: "secret-address", url: "turn:private" }],
    ["other", { type: "candidate-pair", currentRoundTripTime: 9, nominated: true }],
  ]))!;
  expect(snap).toMatchObject({ mediaRttMs: 44, candidateProtocol: "udp", candidateType: "relay" });
  expect(JSON.stringify(snap)).not.toMatch(/secret-address|turn:private/);
});
it("reports unsupported optional measurements as unknown and handles missing inbound media", () => {
  expect(summariseReceiverReport(new Map() as unknown as RTCStatsReport)).toBeNull();
  const snap = summariseReceiverReport(report({ bytesReceived: 10, framesDecoded: 2 }))!;
  const delta = calculateReceiverDeltas(snap, captureReceiverBaseline(snap, 0));
  expect(snap.framesReceived).toBeUndefined();
  expect(snap.mediaRttMs).toBeUndefined();
  expect(delta.decodeMsPerFrame).toBeUndefined();
  expect(delta.dReceived).toBeUndefined();
});
it("calculates decoder cost and interval packet loss without treating negative loss correction as a reset", () => {
  const first = summariseReceiverReport(report({ bytesReceived: 100, framesDecoded: 100, framesReceived: 110, totalDecodeTime: 0.5, packetsReceived: 100, packetsLost: 10 }))!;
  const next = summariseReceiverReport(report({ bytesReceived: 1100, framesDecoded: 130, framesReceived: 140, totalDecodeTime: 0.65, packetsReceived: 150, packetsLost: 9 }))!;
  expect(receiverCountersReset(next, first)).toBe(false);
  expect(calculateReceiverDeltas(next, first)).toMatchObject({ dBytes: 1000, dDecoded: 30, dReceived: 30, packetLossPct: 0 });
  expect(calculateReceiverDeltas(next, first).decodeMsPerFrame).toBeCloseTo(5);
  expect(receiverCountersReset(first, next)).toBe(true);
});
it("identifies SSRC changes independently of dimensions and ignores malformed metrics", () => {
  const first = summariseReceiverReport(report({ bytesReceived: NaN, framesDecoded: Infinity, frameWidth: -1 }))!;
  const next = summariseReceiverReport(report({ ssrc: 2, bytesReceived: 12 }))!;
  expect(first).toMatchObject({ bytesReceived: 0, framesDecoded: 0, frameWidth: 0 });
  expect(first.reportIdentity).not.toBe(next.reportIdentity);
});
