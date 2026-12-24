// Encrypted LiveKit room, minimised window, overlay and system-audio exclusion.
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const invoke = (c, a) => window.__TAURI_INTERNALS__.invoke(c, a);

export async function overlay() {
  document.body.style.cssText = "margin:0;background:#0f0;height:100vh"; document.body.replaceChildren();
  await sleep(200);
  return invoke("overlay_trial");
}

export async function audio(own, other) {
  const ctx = new AudioContext(), osc = ctx.createOscillator(), gain = ctx.createGain();
  osc.frequency.value = own; gain.gain.value = 0.02; osc.connect(gain).connect(ctx.destination); osc.start();
  await sleep(500);
  const tones = [own, other, 3331];
  const levels = {}; for (const exclude of ["shell", "browser", "nothing"]) levels[exclude] = (await invoke("heard", { exclude, tones })).map((v) => +v.toFixed(6));
  await ctx.close();
  return { tones: ["own", "other process", "silence"], excluding: levels };
}

async function token({ key, secret }, identity) {
  const b = (v) => btoa(String.fromCharCode(...new Uint8Array(v))).replace(/\+/g, "-").replace(/\//g, "_").replace(/=/g, "");
  const j = (v) => b(new TextEncoder().encode(JSON.stringify(v))), now = Math.floor(Date.now() / 1000);
  const text = `${j({ alg: "HS256", typ: "JWT" })}.${j({ iss: key, sub: identity, nbf: now - 5, exp: now + 600, video: { room: "trial", roomJoin: true } })}`;
  const k = await crypto.subtle.importKey("raw", new TextEncoder().encode(secret), { name: "HMAC", hash: "SHA-256" }, false, ["sign"]);
  return `${text}.${b(await crypto.subtle.sign("HMAC", k, new TextEncoder().encode(text)))}`;
}

export async function room(url, key, secret) {
  const lk = await import("./livekit-client.esm.mjs");
  const join = async (identity, passphrase) => {
    const keys = new lk.ExternalE2EEKeyProvider(); await keys.setKey(passphrase);
    const r = new lk.Room({ encryption: { keyProvider: keys, worker: new Worker("./livekit-client.e2ee.worker.mjs", { type: "module" }) } });
    r.errors = []; r.on("encryptionError", (e) => r.errors.push(e.message));
    await r.setE2EEEnabled(true); await r.connect(url, await token({ key, secret }, identity)); return r;
  };
  const a = await join("a", "right"), b = await join("b", "right"), wrong = await join("c", "wrong");
  const ctx = new AudioContext(), osc = ctx.createOscillator(), dest = ctx.createMediaStreamDestination(); osc.connect(dest); osc.start();
  await a.localParticipant.publishTrack(dest.stream.getAudioTracks()[0], { source: "microphone", dtx: false });
  const canvas = Object.assign(document.createElement("canvas"), { width: 640, height: 360 }), g = canvas.getContext("2d");
  let n = 0; const paint = setInterval(() => { g.fillStyle = n++ % 2 ? "#0c0" : "#0a0"; g.fillRect(0, 0, 640, 360); }, 33);
  await a.localParticipant.publishTrack(canvas.captureStream(30).getVideoTracks()[0], { source: "camera", simulcast: false });
  await sleep(2500);
  const seen = async (r) => {
    const out = {};
    for (const pub of r.remoteParticipants.get("a").trackPublications.values()) {
      if (!pub.track) continue; pub.track.attach();
      const s = [...(await pub.track.receiver.getStats()).values()].find((v) => v.type === "inbound-rtp");
      out[pub.kind] = { encrypted: pub.isEncrypted, packets: s.packetsReceived, energy: s.totalAudioEnergy, concealed: s.concealedSamples, samples: s.totalSamplesReceived, frames: s.framesDecoded };
    }
    return out;
  };
  const span = async (r, seconds) => { const x = await seen(r); await sleep(seconds * 1000); const y = await seen(r); const d = {};
    for (const k in y) { d[k] = { encrypted: y[k].encrypted }; for (const f of ["packets", "energy", "concealed", "samples", "frames"]) if (y[k][f] !== undefined) d[k][f] = +((y[k][f] - (x[k]?.[f] ?? 0)) / seconds).toFixed(4); } return d; };
  await seen(b); await seen(wrong); await sleep(1000);
  const shown = await span(b, 4), wrongKey = await span(wrong, 3);
  await invoke("minimise", { on: true }); await sleep(1000);
  let ticks = 0; const t = setInterval(() => ticks++, 20); const hidden = await span(b, 12); clearInterval(t);
  const visibility = document.visibilityState; await invoke("minimise", { on: false }); clearInterval(paint);
  const result = { perSecond: { shown, minimised: hidden, wrongKey }, timerTicksPerSecondMinimised: ticks / 12, visibility, errors: { b: b.errors.length, wrong: wrong.errors.slice(0, 2), wrongCount: wrong.errors.length } };
  await Promise.all([a, b, wrong].map((r) => r.disconnect())); return result;
}
