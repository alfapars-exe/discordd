import { subscribeAuthGenerationChanges, subscribeAuthOwnerChanges } from "../api/authSessionEvents";

export type ScreenShareDiagnosticSample = {
  direction: "publisher" | "receiver";
  trackSid: string;
  [key: string]: unknown;
};

const WINDOW_MS = 60_000;
const MAX_SAMPLES = 240;
const entries: { receivedAt: number; sample: ScreenShareDiagnosticSample }[] = [];
const numberFields = new Set([
  "timestamp", "intervalMs", "kbps", "fps", "frameWidth", "frameHeight",
  "framesEncoded", "framesDecoded", "framesReceived", "framesDropped",
  "freezeCount", "freezeMs", "pauseCount", "pauseMs", "jitterBufferDelayMs",
  "packetLossPct", "nackDelta", "firDelta", "pliDelta", "decodeMsPerFrame",
  "encodeMsPerFrame", "encodeLoad", "presentedFrames", "presentedFps", "mediaRttMs",
  "layerIndex",
  "transportMutedMs",
  "streamPausedMs",
]);
const booleanFields = new Set(["visible", "inboundProgress", "decodedProgress", "presentedProgress", "outboundProgress", "transportMuted", "streamPaused", "statsUnavailable"]);
const enumFields: Record<string, readonly string[]> = {
  qualityLimitationReason: ["none", "cpu", "bandwidth", "other"],
  reportedQualityLimitationReason: ["none", "cpu", "bandwidth", "other"],
  role: ["primary", "backup"],
  grade: ["good", "fair", "poor"],
  candidateProtocol: ["udp", "tcp", "tls"],
  candidateType: ["host", "srflx", "prflx", "relay"],
};

/** Store only the metrics we use, never arbitrary RTC reports or peer identities. */
function metrics(value: Record<string, unknown>, includeLayers = true): Record<string, unknown> {
  const clean: Record<string, unknown> = {};
  for (const [key, field] of Object.entries(value)) {
    if (numberFields.has(key) && typeof field === "number" && Number.isFinite(field) && field >= 0) clean[key] = field;
    else if (booleanFields.has(key) && typeof field === "boolean") clean[key] = field;
    else if (Object.hasOwn(enumFields, key) && enumFields[key].includes(field as string)) clean[key] = field;
    else if (key === "codec" && typeof field === "string" && /^video\/(?:vp8|vp9|h264|h265|av1)$/i.test(field)) clean[key] = field;
    else if (key === "layers" && includeLayers && Array.isArray(field)) {
      clean.layers = field.slice(0, 6).filter(layer => layer && typeof layer === "object")
        .map(layer => metrics(layer as Record<string, unknown>, false));
    } else if (key === "limitationReasons" && Array.isArray(field)) {
      clean.limitationReasons = [...new Set(field.filter(reason => enumFields.qualityLimitationReason.includes(reason)))];
    }
  }
  return clean;
}

function evict(now: number) {
  while (entries.length && (now - entries[0].receivedAt > WINDOW_MS || now < entries[0].receivedAt)) entries.shift();
}

/** Local, memory-only history. Server transmission remains separately consent gated. */
export function recordScreenShareDiagnostic(sample: ScreenShareDiagnosticSample): void {
  if (!sample || !["publisher", "receiver"].includes(sample.direction)
    || typeof sample.trackSid !== "string" || !/^[\w-]{1,128}$/.test(sample.trackSid)) return;
  const now = performance.now();
  evict(now);
  entries.push({ receivedAt: now, sample: { ...metrics(sample), direction: sample.direction, trackSid: sample.trackSid } });
  if (entries.length > MAX_SAMPLES) entries.splice(0, entries.length - MAX_SAMPLES);
}

/** Defensive copies keep exports and consumers from mutating retained history. */
export function getScreenShareDiagnostics(): readonly ScreenShareDiagnosticSample[] {
  const now = performance.now();
  evict(now);
  return entries.map(({ receivedAt, sample }) => ({
    ...metrics(sample), direction: sample.direction, trackSid: sample.trackSid,
    ageMs: Math.max(0, now - receivedAt),
  }));
}

export function clearScreenShareDiagnostics(): void { entries.length = 0; }

subscribeAuthOwnerChanges(clearScreenShareDiagnostics);
subscribeAuthGenerationChanges(clearScreenShareDiagnostics);

declare global {
  var __hichatScreenShareDoctor: (() => readonly ScreenShareDiagnosticSample[]) | undefined;
}

// Like the audio doctor, this local support probe is opt-in in packaged builds.
// It returns the same sanitized, bounded copies; it never uploads or persists them.
try {
  if (import.meta.env.DEV || localStorage.getItem("hichat_screen_share_doctor") === "1") {
    globalThis.__hichatScreenShareDoctor = getScreenShareDiagnostics;
  }
} catch { /* Storage restrictions must not affect media startup. */ }
