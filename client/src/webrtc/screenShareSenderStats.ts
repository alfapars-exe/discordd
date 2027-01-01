export type PublisherLimitation = "none" | "cpu" | "bandwidth" | "other";
export type PublisherLayerSample = {
  role: "primary" | "backup";
  layerIndex: number;
  codec?: string;
  intervalMs: number;
  kbps: number;
  fps?: number;
  frameWidth?: number;
  frameHeight?: number;
  framesEncoded?: number;
  encodeMsPerFrame?: number;
  encodeLoad?: number;
  qualityLimitationReason: PublisherLimitation;
  reportedQualityLimitationReason: PublisherLimitation;
  outboundProgress: boolean;
  nackDelta?: number;
  firDelta?: number;
  pliDelta?: number;
};

type Counter = "bytesSent" | "framesSent" | "framesEncoded" | "totalEncodeTime" | "nackCount" | "firCount" | "pliCount";
type Baseline = { timestamp: number; counters: Partial<Record<Counter, number>>; layerIndex: number };
const COUNTERS: Counter[] = ["bytesSent", "framesSent", "framesEncoded", "totalEncodeTime", "nackCount", "firCount", "pliCount"];
const finite = (value: unknown): number | undefined => typeof value === "number" && Number.isFinite(value) && value >= 0 ? value : undefined;
const limitation = (value: unknown): PublisherLimitation => value === "cpu" || value === "bandwidth" || value === "other" ? value : "none";

/** One accumulator per actual sender; SSRC changes never share a counter baseline. */
export class ScreenShareSenderStats {
  private baselines = new Map<string, Baseline>();
  private nextLayerIndex = 0;

  sample(report: RTCStatsReport, now: number, role: PublisherLayerSample["role"]): PublisherLayerSample[] {
    const next = new Map<string, Baseline>();
    const layers: PublisherLayerSample[] = [];
    report.forEach(raw => {
      const stat = raw as Record<string, unknown>;
      if (stat.type !== "outbound-rtp" || (stat.kind ?? stat.mediaType) !== "video" || stat.active === false) return;
      const codec = typeof stat.codecId === "string" ? report.get(stat.codecId)?.mimeType as string | undefined : undefined;
      if (codec && /\/(?:rtx|red|ulpfec|flexfec)/i.test(codec)) return;
      const key = `${String(stat.id)}:${String(stat.ssrc)}`;
      const timestamp = finite(stat.timestamp) ?? now;
      const counters: Baseline["counters"] = {};
      for (const field of COUNTERS) {
        const value = finite(stat[field]);
        if (value !== undefined) counters[field] = value;
      }
      const previous = this.baselines.get(key);
      const current = { timestamp, counters, layerIndex: previous?.layerIndex ?? this.nextLayerIndex++ };
      next.set(key, current);
      if (!previous) return;
      if (timestamp <= previous.timestamp) {
        // Repeated/stale reports must not move the baseline backwards.
        next.set(key, previous);
        return;
      }
      if (COUNTERS.some(field => counters[field] !== undefined && previous.counters[field] !== undefined
        && counters[field]! < previous.counters[field]!)) return;
      const delta = (field: Counter) => counters[field] !== undefined && previous.counters[field] !== undefined
        ? counters[field]! - previous.counters[field]! : undefined;
      const bytes = delta("bytesSent");
      if (bytes === undefined) return;
      const intervalMs = timestamp - previous.timestamp;
      // Do not average across suspended timers or a temporarily missing report.
      if (intervalMs > 3_000) return;
      const seconds = intervalMs / 1000;
      const frames = delta("framesSent") ?? delta("framesEncoded");
      const encoded = delta("framesEncoded");
      const encodeTime = delta("totalEncodeTime");
      const outboundProgress = bytes > 0 || (frames ?? 0) > 0 || (encoded ?? 0) > 0;
      const reportedReason = limitation(stat.qualityLimitationReason);
      layers.push({
        role, layerIndex: current.layerIndex, codec, intervalMs,
        kbps: bytes * 8 / intervalMs,
        fps: frames === undefined ? undefined : frames / seconds,
        frameWidth: finite(stat.frameWidth), frameHeight: finite(stat.frameHeight),
        framesEncoded: encoded,
        encodeMsPerFrame: encoded && encodeTime !== undefined ? encodeTime * 1000 / encoded : undefined,
        encodeLoad: encodeTime === undefined ? undefined : encodeTime / seconds,
        // A dormant layer can retain its last reported limitation indefinitely.
        // Preserve the raw reason for diagnosis, but do not promote it as current pressure.
        qualityLimitationReason: outboundProgress ? reportedReason : "none",
        reportedQualityLimitationReason: reportedReason,
        outboundProgress,
        nackDelta: delta("nackCount"), firDelta: delta("firCount"), pliDelta: delta("pliCount"),
      });
    });
    this.baselines = next;
    return layers;
  }
}

/** Preserve every reason; choose a deterministic actionable reason for the existing banner. */
export function publisherLimitationReasons(layers: readonly PublisherLayerSample[]): PublisherLimitation[] {
  return (["cpu", "bandwidth", "other", "none"] as const)
    .filter(reason => layers.some(layer => layer.qualityLimitationReason === reason));
}

/** Summed traffic is useful; summed simulcast FPS is not a displayed frame rate. */
export function summarizePublisherLayers(layers: readonly PublisherLayerSample[]) {
  const reasons = publisherLimitationReasons(layers);
  const fps = layers.flatMap(layer => layer.fps === undefined ? [] : [layer.fps]);
  return {
    intervalMs: Math.max(0, ...layers.map(layer => layer.intervalMs)),
    kbps: layers.reduce((sum, layer) => sum + layer.kbps, 0),
    fps: fps.length ? Math.max(...fps) : undefined,
    framesEncoded: layers.reduce((sum, layer) => sum + (layer.framesEncoded ?? 0), 0),
    nackDelta: layers.reduce((sum, layer) => sum + (layer.nackDelta ?? 0), 0),
    firDelta: layers.reduce((sum, layer) => sum + (layer.firDelta ?? 0), 0),
    pliDelta: layers.reduce((sum, layer) => sum + (layer.pliDelta ?? 0), 0),
    qualityLimitationReason: reasons[0] ?? "none",
    limitationReasons: reasons,
  };
}
