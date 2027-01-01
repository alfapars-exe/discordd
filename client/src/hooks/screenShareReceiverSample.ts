export type ReceiverStatsBaseline = {
  timestamp: number;
  bytesReceived: number;
  framesDecoded: number;
  framesReceived?: number;
  totalDecodeTime?: number;
  framesDropped: number;
  freezeCount: number;
  totalFreezesDuration: number;
  pauseCount: number;
  totalPausesDuration: number;
  jitterBufferDelay: number;
  jitterBufferEmittedCount: number;
  packetsLost: number;
  packetsReceived: number;
  nackCount: number;
  firCount: number;
  pliCount: number;
};

export type ReceiverStatsSnapshot = ReceiverStatsBaseline & {
  reportIdentity: string;
  frameWidth: number;
  frameHeight: number;
  mediaRttMs?: number;
  candidateProtocol?: string;
  candidateType?: string;
};

/** Copy only cumulative counters; current layer dimensions stay on the sample. */
export function captureReceiverBaseline(
  snap: Readonly<ReceiverStatsSnapshot>,
  now: number,
): ReceiverStatsBaseline {
  return {
    timestamp: now,
    bytesReceived: snap.bytesReceived,
    framesDecoded: snap.framesDecoded,
    framesReceived: snap.framesReceived,
    totalDecodeTime: snap.totalDecodeTime,
    framesDropped: snap.framesDropped,
    freezeCount: snap.freezeCount,
    totalFreezesDuration: snap.totalFreezesDuration,
    pauseCount: snap.pauseCount,
    totalPausesDuration: snap.totalPausesDuration,
    jitterBufferDelay: snap.jitterBufferDelay,
    jitterBufferEmittedCount: snap.jitterBufferEmittedCount,
    packetsLost: snap.packetsLost,
    packetsReceived: snap.packetsReceived,
    nackCount: snap.nackCount,
    firCount: snap.firCount,
    pliCount: snap.pliCount,
  };
}

/** Pure deltas preserve counter-reset clamping, rounding and empty denominators. */
export function calculateReceiverDeltas(
  snap: Readonly<ReceiverStatsSnapshot>,
  prev: Readonly<ReceiverStatsBaseline>,
) {
  const dBytes = Math.max(0, snap.bytesReceived - prev.bytesReceived);
  const dDecoded = Math.max(0, snap.framesDecoded - prev.framesDecoded);
  const dReceived = snap.framesReceived === undefined || prev.framesReceived === undefined ? undefined : Math.max(0, snap.framesReceived - prev.framesReceived);
  const decodeMsPerFrame = snap.totalDecodeTime === undefined || prev.totalDecodeTime === undefined || dDecoded === 0
    ? undefined : Math.max(0, snap.totalDecodeTime - prev.totalDecodeTime) * 1000 / dDecoded;
  const dDropped = Math.max(0, snap.framesDropped - prev.framesDropped);
  const dFreezeCount = Math.max(0, snap.freezeCount - prev.freezeCount);
  const dFreezeMs = Math.max(
    0,
    (snap.totalFreezesDuration - prev.totalFreezesDuration) * 1000,
  );
  const dPauseCount = Math.max(0, snap.pauseCount - prev.pauseCount);
  const dPauseMs = Math.max(
    0,
    (snap.totalPausesDuration - prev.totalPausesDuration) * 1000,
  );
  // jitterBufferDelay is cumulative seconds across all emitted frames.
  // The delta over delta-emitted frames gives the per-frame mean delay
  // during this window — that's the number that drives "feels laggy".
  const dJitterSec = Math.max(0, snap.jitterBufferDelay - prev.jitterBufferDelay);
  const dEmitted = Math.max(
    0,
    snap.jitterBufferEmittedCount - prev.jitterBufferEmittedCount,
  );
  const jitterBufferDelayMs = dEmitted > 0 ? Math.round((dJitterSec / dEmitted) * 1000) : 0;
  const dLost = Math.max(0, snap.packetsLost - prev.packetsLost);
  const dRecv = Math.max(0, snap.packetsReceived - prev.packetsReceived);
  const lossDenom = dLost + dRecv;
  const packetLossPct = lossDenom > 0 ? Math.round((dLost / lossDenom) * 1000) / 10 : 0;
  const dNack = Math.max(0, snap.nackCount - prev.nackCount);
  const dFir = Math.max(0, snap.firCount - prev.firCount);
  const dPli = Math.max(0, snap.pliCount - prev.pliCount);

  return { dBytes, dDecoded, dReceived, decodeMsPerFrame, dDropped, dFreezeCount, dFreezeMs, dPauseCount, dPauseMs, jitterBufferDelayMs, packetLossPct, dNack, dFir, dPli };
}

/** A changed SSRC/report or reset counters start a new measurement window. */
export function receiverCountersReset(snap: ReceiverStatsSnapshot, prev: ReceiverStatsBaseline) {
  return snap.bytesReceived < prev.bytesReceived || snap.framesDecoded < prev.framesDecoded || snap.packetsReceived < prev.packetsReceived;
}

type Stats = Record<string, unknown>;
const number = (value: unknown) => typeof value === "number" && Number.isFinite(value) && value >= 0 ? value : undefined;

/** Stats identifiers stay internal; only allowlisted transport categories leave this helper. */
export function summariseReceiverReport(report: RTCStatsReport): ReceiverStatsSnapshot | null {
  const snap: ReceiverStatsSnapshot = { timestamp: 0, reportIdentity: "", bytesReceived: 0, framesDecoded: 0, framesDropped: 0,
    freezeCount: 0, totalFreezesDuration: 0, pauseCount: 0, totalPausesDuration: 0, jitterBufferDelay: 0,
    jitterBufferEmittedCount: 0, packetsLost: 0, packetsReceived: 0, nackCount: 0, firCount: 0, pliCount: 0, frameWidth: 0, frameHeight: 0 };
  const identities: string[] = [];
  let transportId: string | undefined;
  report.forEach((entry: Stats, key: string) => {
    if (entry.type !== "inbound-rtp" || (entry.kind ?? entry.mediaType) !== "video") return;
    identities.push(`${String(entry.id ?? key)}:${String(entry.ssrc ?? "")}`);
    for (const field of ["bytesReceived", "framesDecoded", "framesDropped", "freezeCount", "totalFreezesDuration", "pauseCount", "totalPausesDuration", "jitterBufferDelay", "jitterBufferEmittedCount", "packetsLost", "packetsReceived", "nackCount", "firCount", "pliCount"] as const) snap[field] += number(entry[field]) ?? 0;
    if (number(entry.framesReceived) !== undefined) snap.framesReceived = (snap.framesReceived ?? 0) + (number(entry.framesReceived) ?? 0);
    if (number(entry.totalDecodeTime) !== undefined) snap.totalDecodeTime = (snap.totalDecodeTime ?? 0) + (number(entry.totalDecodeTime) ?? 0);
    if (number(entry.frameWidth) && number(entry.frameHeight)) { snap.frameWidth = number(entry.frameWidth)!; snap.frameHeight = number(entry.frameHeight)!; }
    if (typeof entry.transportId === "string") transportId = entry.transportId;
  });
  if (!identities.length) return null;
  snap.reportIdentity = identities.sort().join("|");
  const transport = transportId ? report.get(transportId) as Stats | undefined : undefined;
  const pair = typeof transport?.selectedCandidatePairId === "string" ? report.get(transport.selectedCandidatePairId) as Stats | undefined : undefined;
  if (pair?.type === "candidate-pair") {
    const rtt = number(pair.currentRoundTripTime);
    if (rtt !== undefined) snap.mediaRttMs = Math.round(rtt * 1000);
    const candidate = typeof pair.localCandidateId === "string" ? report.get(pair.localCandidateId) as Stats | undefined : undefined;
    if (["udp", "tcp"].includes(String(candidate?.protocol))) snap.candidateProtocol = String(candidate?.protocol);
    if (["host", "srflx", "prflx", "relay"].includes(String(candidate?.candidateType))) snap.candidateType = String(candidate?.candidateType);
  }
  return snap;
}
