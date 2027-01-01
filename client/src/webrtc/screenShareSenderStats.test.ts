import { expect, it } from "vitest";
import { ScreenShareSenderStats, summarizePublisherLayers } from "./screenShareSenderStats";

function report(timestamp: number, entries: Record<string, unknown>[]) {
  return new Map(entries.map((entry, i) => [entry.id ?? `layer-${i}`, { id: `layer-${i}`, type: "outbound-rtp", kind: "video", timestamp, ...entry }])) as unknown as RTCStatsReport;
}
const layer = (n: number, extra = {}) => ({ ssrc: 1, bytesSent: n * 10_000, framesSent: n * 30, framesEncoded: n * 30, totalEncodeTime: n * 0.3, ...extra });

it("counts bitrate across layers but reports actual layer FPS and stable limitation reasons", () => {
  const sampler = new ScreenShareSenderStats();
  sampler.sample(report(0, [layer(0), layer(0, { ssrc: 2 })]), 0, "primary");
  const layers = sampler.sample(report(1000, [layer(1, { qualityLimitationReason: "cpu", frameWidth: 1920, frameHeight: 1080 }), layer(1, { ssrc: 2, qualityLimitationReason: "none" })]), 1000, "primary");
  expect(layers[0]).toMatchObject({ fps: 30, kbps: 80, encodeMsPerFrame: 10, encodeLoad: 0.3, frameWidth: 1920, frameHeight: 1080 });
  expect(summarizePublisherLayers(layers)).toMatchObject({ kbps: 160, fps: 30, qualityLimitationReason: "cpu", limitationReasons: ["cpu", "none"] });
  expect(summarizePublisherLayers([...layers].reverse()).qualityLimitationReason).toBe("cpu");
});

it("rebaselines counter resets, SSRC replacement, disappeared layers and inactive encoders", () => {
  const sampler = new ScreenShareSenderStats();
  sampler.sample(report(0, [layer(5)]), 0, "primary");
  expect(sampler.sample(report(1000, [layer(0)]), 1000, "primary")).toEqual([]);
  expect(sampler.sample(report(2000, [layer(1)]), 2000, "primary")[0].fps).toBe(30);
  expect(sampler.sample(report(3000, [layer(3, { ssrc: 2 })]), 3000, "primary")).toEqual([]);
  expect(sampler.sample(report(4000, [layer(4, { ssrc: 2, active: false })]), 4000, "primary")).toEqual([]);
  expect(sampler.sample(report(5000, [layer(5, { ssrc: 2 })]), 5000, "primary")).toEqual([]);
  sampler.sample(report(6000, []), 6000, "primary");
  expect(sampler.sample(report(7000, [layer(7, { ssrc: 2 })]), 7000, "primary")).toEqual([]);
});

it("ignores stale timestamps and obtains backup codec without retaining its report identity", () => {
  const sampler = new ScreenShareSenderStats();
  const entries = (n: number) => [layer(n, { codecId: "codec-private" }), { id: "codec-private", type: "codec", mimeType: "video/H264" }];
  sampler.sample(report(1000, entries(1)), 1000, "backup");
  expect(sampler.sample(report(1000, entries(2)), 2000, "backup")).toEqual([]);
  expect(sampler.sample(report(500, entries(0)), 3000, "backup")).toEqual([]);
  const result = sampler.sample(report(2000, entries(2)), 4000, "backup");
  expect(result[0]).toMatchObject({ role: "backup", codec: "video/H264", fps: 30, intervalMs: 1000 });
  expect(result[0]).not.toHaveProperty("ssrc");
  expect(result[0]).not.toHaveProperty("codecId");
});

it("does not turn absent counters into fake zero FPS or encoding timings", () => {
  const sampler = new ScreenShareSenderStats();
  sampler.sample(report(0, [{ bytesSent: 100 }]), 0, "primary");
  expect(sampler.sample(report(1000, [{ bytesSent: 200 }]), 1000, "primary")[0])
    .toMatchObject({ kbps: 0.8, fps: undefined, encodeMsPerFrame: undefined, encodeLoad: undefined });
});

it("keeps stable local layer indices across report ordering and suppresses a dormant layer's stale limitation", () => {
  const sampler = new ScreenShareSenderStats();
  sampler.sample(report(0, [layer(1, { id: "a" }), layer(1, { id: "b", ssrc: 2 })]), 0, "primary");
  const result = sampler.sample(report(1000, [layer(2, { id: "b", ssrc: 2 }), layer(1, { id: "a", qualityLimitationReason: "cpu" })]), 1000, "primary");
  expect(result[0].layerIndex).toBe(1);
  expect(result[1]).toMatchObject({ layerIndex: 0, fps: 0, kbps: 0, outboundProgress: false,
    qualityLimitationReason: "none", reportedQualityLimitationReason: "cpu" });
  expect(summarizePublisherLayers(result).qualityLimitationReason).toBe("none");
});

it("rebaselines after suspended sampling instead of averaging an invisible gap", () => {
  const sampler = new ScreenShareSenderStats();
  sampler.sample(report(0, [layer(0)]), 0, "primary");
  expect(sampler.sample(report(10_000, [layer(10)]), 10_000, "primary")).toEqual([]);
  expect(sampler.sample(report(11_000, [layer(11)]), 11_000, "primary")[0]).toMatchObject({ fps: 30, intervalMs: 1000 });
});
