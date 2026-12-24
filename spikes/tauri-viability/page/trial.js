const invoke = (c, a) => window.__TAURI_INTERNALS__.invoke(c, a);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const q = new URLSearchParams(location.search);
const send = (value, last = false) => invoke("report", { value, last });
const attempt = async (f) => { try { return await f(); } catch (e) { return `ERROR ${e?.name}: ${e?.message ?? e}`; } };

const ctx = c.getContext("2d"); let n = 0;
(function draw() { ctx.fillStyle = `hsl(${n % 360} 80% 50%)`; ctx.fillRect(n * 7 % 1200, 0, 60, 300); n++; requestAnimationFrame(draw); })();

async function origin() {
  const echo = q.get("echo");
  return {
    origin: location.origin, secure: isSecureContext, subtle: !!crypto.subtle,
    idb: await attempt(() => new Promise((ok, no) => { const r = indexedDB.open("t"); r.onsuccess = () => ok("open"); r.onerror = () => no(r.error); })),
    storage: await attempt(() => { const before = localStorage.getItem("k"); localStorage.setItem("k", "kept"); return before; }),
    sameOriginFetch: await attempt(async () => (await fetch("app://hichat/trial.js")).status),
    missing: await attempt(async () => (await fetch("/nope")).status),
    httpOrigin: await attempt(async () => (await fetch(`http://${echo}/`)).text()),
    wsOrigin: await attempt(() => new Promise((ok, no) => { const w = new WebSocket(`ws://${echo}/ws`); w.onmessage = (e) => ok(e.data); w.onerror = () => no(new Error("ws")); })),
    worker: await attempt(() => new Promise((ok, no) => { const w = new Worker(URL.createObjectURL(new Blob(["postMessage(self.origin)"], { type: "text/javascript" }))); w.onmessage = (e) => ok(e.data); w.onerror = no; })),
    generator: typeof MediaStreamTrackGenerator, insertable: typeof RTCRtpSender.prototype.createEncodedStreams, scriptTransform: typeof RTCRtpScriptTransform,
    mic: await attempt(async () => { const s = await navigator.mediaDevices.getUserMedia({ audio: true }); const l = s.getTracks().length; s.getTracks().forEach((t) => t.stop()); return l; }),
    ua: navigator.userAgent,
  };
}

async function capture(width, height, fps, seconds, chromium) {
  // "chromium" sends getDisplayMedia's own track through the same loop, as the baseline.
  const gen = chromium
    ? (await navigator.mediaDevices.getDisplayMedia({ video: { width, height, frameRate: fps } })).getVideoTracks()[0]
    : new MediaStreamTrackGenerator({ kind: "video" });
  const writer = chromium ? null : gen.writable.getWriter();
  let buf, got = 0, copy = 0, dropped = 0;
  const onBuffer = (e) => { if (e.additionalData?.kind === "capture") buf = e.getBuffer(); };
  const onFrame = (e) => {
    if (e.data?.kind !== "frame" || !buf) return;
    if (writer.desiredSize <= 0) { dropped++; return; }
    const size = width * height * 3 / 2, t = performance.now();
    const frame = new VideoFrame(new Uint8Array(buf, e.data.slot * size, size), { format: "NV12", codedWidth: width, codedHeight: height, timestamp: e.data.at, colorSpace: { matrix: "bt709", primaries: "bt709", transfer: "bt709", fullRange: false } });
    copy += performance.now() - t; got++;
    writer.write(frame);
  };
  chrome.webview.addEventListener("sharedbufferreceived", onBuffer);
  chrome.webview.addEventListener("message", onFrame);
  // A real WebRTC sender and receiver, so the encoder's cost and output count.
  const a = new RTCPeerConnection(), b = new RTCPeerConnection();
  a.onicecandidate = (e) => b.addIceCandidate(e.candidate); b.onicecandidate = (e) => a.addIceCandidate(e.candidate);
  b.ontrack = (e) => { v.srcObject = new MediaStream([e.track]); };
  gen.contentHint = "motion";
  const sender = a.addTrack(gen);
  if (q.has("codec")) a.getTransceivers()[0].setCodecPreferences(RTCRtpSender.getCapabilities("video").codecs.filter((k) => k.mimeType === `video/${q.get("codec")}`));
  await a.setLocalDescription(); await b.setRemoteDescription(a.localDescription);
  await b.setLocalDescription(); await a.setRemoteDescription(b.localDescription);
  const p = sender.getParameters(); p.encodings[0].maxBitrate = 12e6; p.encodings[0].maxFramerate = fps; p.degradationPreference = "maintain-resolution"; await sender.setParameters(p);
  if (!chromium) await invoke("start_capture", { width, height, fps });
  await sleep(4000);
  const snap = async () => { let o, i; (await a.getStats()).forEach((s) => { if (s.type === "outbound-rtp") o = s; }); (await b.getStats()).forEach((s) => { if (s.type === "inbound-rtp") i = s; }); return { got, dropped, copy, enc: o.framesEncoded, dec: i.framesDecoded, impl: o.encoderImplementation, hw: o.powerEfficientEncoder, encMs: o.totalEncodeTime * 1000, w: o.frameWidth, h: o.frameHeight, bytes: o.bytesSent, limit: o.qualityLimitationReason }; };
  const x = await snap(); await sleep(seconds * 1000); const y = await snap();
  const px = document.createElement("canvas"); px.width = 8; px.height = 8; const g = px.getContext("2d"); g.drawImage(v, 0, 0, 8, 8);
  const native = await invoke("stop_capture"); gen.stop();
  a.close(); b.close();
  chrome.webview.removeEventListener("sharedbufferreceived", onBuffer); chrome.webview.removeEventListener("message", onFrame);
  return { want: [width, height, fps], fpsFromNative: (y.got - x.got) / seconds, fpsEncoded: (y.enc - x.enc) / seconds, fpsDecoded: (y.dec - x.dec) / seconds, pageMsPerFrame: (y.copy - x.copy) / Math.max(1, y.got - x.got), dropped: y.dropped - x.dropped, size: [y.w, y.h], encoder: y.impl, hardware: y.hw, encodeMs: (y.encMs - x.encMs) / Math.max(1, y.enc - x.enc), chromium: !!chromium, mbps: (y.bytes - x.bytes) * 8 / seconds / 1e6, limit: y.limit, pixels: [...g.getImageData(0, 0, 8, 8).data].filter((_, i) => i % 4 !== 3).slice(0, 24), native };
}

try {
  if (q.has("echo")) await send({ origin: await origin() });
  for (const m of q.getAll("cap")) { const [w, h, f, s, c] = m.split("x"); await send({ capture: await attempt(() => capture(+w, +h, +f, +s, c === "c")) }); }
  const more = await import("./more.js");
  if (q.has("overlay")) await send({ overlay: await attempt(more.overlay) });
  if (q.has("audio")) await send({ audio: await attempt(() => more.audio(...q.get("audio").split("x").map(Number))) });
  if (q.has("room")) await send({ room: await attempt(() => more.room(q.get("room"), q.get("key"), q.get("secret"))) });
} catch (e) { await send({ failed: String(e), stack: e.stack }); }
await send({ done: true }, !q.has("stay"));
