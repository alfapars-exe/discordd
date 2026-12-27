/**
 * Screen sharing and system audio in the real shell, debug build. Run like
 * check.mjs, whose rules hold here too:
 *
 *   cargo build --manifest-path crates/desktop/Cargo.toml --bins --examples
 *   node crates/desktop/e2e/media.mjs
 *
 * The only thing captured is the window of examples/test_source.rs, which
 * lies below all others and takes no focus: in a test run the shell lists no
 * other source. Of the computer's sound only the strength of two very quiet
 * test tones is computed; nothing is stored.
 *
 * The two runs without the graphics processor are slow in a debug build; for
 * their real speed add --config 'profile.dev.package.hichat-desktop.opt-level=3'.
 *
 * E2E_SCREEN=1 also captures the main screen for a second, counts frames
 * and asks whether the previews of screens are pictures at all.
 */
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { setTimeout as sleep } from "node:timers/promises";
import { Page, check, crate, exited, failures, finish, hooks, ownBrowsers, runStopped, start, until } from "./harness.mjs";

const sources = [];
async function openSource() {
  const child = spawn(join(crate, "target", "debug", "examples", "test_source.exe"), [], {
    stdio: ["pipe", "pipe", "inherit"], windowsHide: true,
  });
  sources.push(child);
  const answers = createInterface({ input: child.stdout })[Symbol.asyncIterator]();
  const answer = async () => assert.equal((await answers.next()).value, "ok");
  await answer();
  await sleep(300);
  return {
    pid: child.pid,
    async tell(command) {
      child.stdin.write(`${command}\n`);
      await answer();
    },
  };
}

/** What the page needs for every check. Runs again after each navigation. */
const TOOLS = `
  window.events = [];
  window.choose = (sources) => sources.find((s) => s.id.startsWith("window:"))?.id ?? null;
  electronAPI.onShowScreenPicker((sources) => {
    window.shown = sources;
    const id = window.choose(sources);
    if (id !== undefined) electronAPI.sendScreenPickerResult(id);
  });
  electronAPI.onScreenPickerDiagnostic((event) => window.events.push(event));
  window.share = async (video = {}) => {
    const stream = await navigator.mediaDevices.getDisplayMedia({ video });
    window.track = stream.getVideoTracks()[0];
    window.ended = 0;
    track.addEventListener("ended", () => { window.ended += 1; });
    return track.getSettings();
  };
  window.failure = (promise) => promise.then(() => "done", (e) => e.name + ": " + e.message);
  /** Frames for some time: rate, size and the colour of the four quarters. */
  window.watch = async (ms, source = track) => {
    const copy = source.clone();
    const reader = new MediaStreamTrackProcessor({ track: copy }).readable.getReader();
    const end = performance.now() + ms;
    const at = [];
    let last = null;
    while (performance.now() < end) {
      const next = await Promise.race([reader.read(), new Promise((done) => setTimeout(done, end - performance.now(), null))]);
      if (!next || next.done) break;
      last?.close();
      last = next.value;
      at.push(last.timestamp);
    }
    copy.stop();
    if (!last) return { frames: 0 };
    const { codedWidth: width, codedHeight: height, format, colorSpace } = last;
    const bytes = new Uint8Array(last.allocationSize());
    const [luma, chroma] = await last.copyTo(bytes);
    last.close();
    const yuv = (x, y) => {
      const [column, row] = [Math.floor(width * x), Math.floor(height * y)];
      const uv = chroma.offset + (row >> 1) * chroma.stride + (column & ~1);
      return [bytes[luma.offset + row * luma.stride + column], bytes[uv], bytes[uv + 1]];
    };
    const span = (at.at(-1) - at[0]) / 1e6;
    return {
      // Over the whole time: two frames that happen to be close are no rate.
      frames: at.length, seconds: ms / 1000, rate: Math.min(at.length / (ms / 1000), span ? (at.length - 1) / span : 0), width, height, format,
      space: [colorSpace.matrix, colorSpace.fullRange],
      ordered: at.every((t, i) => !i || t > at[i - 1]),
      colours: [yuv(0.25, 0.25), yuv(0.75, 0.25), yuv(0.25, 0.75), yuv(0.75, 0.75)],
    };
  };
  /** Strength of a tone in dB below full scale. */
  window.strength = (samples, rate, tone) => {
    let [re, im] = [0, 0];
    for (let i = 0; i < samples.length; i++) {
      const window = 0.5 - 0.5 * Math.cos((2 * Math.PI * i) / samples.length);
      const angle = (2 * Math.PI * tone * i) / rate;
      re += samples[i] * window * Math.cos(angle);
      im += samples[i] * window * Math.sin(angle);
    }
    return 20 * Math.log10((4 * Math.hypot(re, im)) / samples.length + 1e-9);
  };
  /** Listens for a second and forgets everything but two numbers. */
  window.listen = async (kind = "guild") => {
    const lease = await electronAPI.reserveSystemCaptureLease({ kind, source: "e2e" });
    let header; const parts = []; const types = new Set();
    const off = electronAPI.onSystemCaptureLeaseEvent((event) => {
      if (event.leaseId !== lease) return;
      types.add(event.type);
      if (event.type === "header") header = event.value;
      if (event.type === "data") parts.push(event.value);
    });
    try {
      await electronAPI.startSystemCaptureLease(lease);
      const status = await electronAPI.getSystemCaptureStatus();
      await new Promise((done) => setTimeout(done, 1500));
      const released = await electronAPI.releaseSystemCaptureLease(lease);
      await new Promise((done) => setTimeout(done, 100));
      const all = new Float32Array(await new Blob(parts).arrayBuffer());
      const left = all.filter((_, i) => i % header.channels === 0).slice(-header.sampleRate);
      return { header, status, released, types: [...types], seconds: all.length / header.channels / header.sampleRate,
        plain: parts.every((part) => part instanceof Uint8Array),
        other: strength(left, header.sampleRate, 5000), own: strength(left, header.sampleRate, 7350) };
    } finally { off(); }
  };
`;

// Red, green, blue and white in BT.709, limited range.
const COLOURS = [[63, 102, 240], [173, 42, 26], [32, 240, 118], [235, 128, 128]];
function looksRight({ colours, format, space, ordered }) {
  assert.deepEqual([format, space, ordered], ["NV12", ["bt709", false], true]);
  const off = Math.max(...colours.flat().map((value, i) => Math.abs(value - COLOURS.flat()[i])));
  assert.ok(off <= 3, `the colours are ${JSON.stringify(colours)}`);
}
const rate = ({ rate, frames, seconds, width, height }) => `${rate.toFixed(1)} fps at ${width}x${height} (${frames} frames in ${seconds} s)`;

try {
  let source = await openSource();
  const environment = () => ({ HICHAT_DESKTOP_SOURCES_PID: String(source.pid) });
  let { child, page } = await start(undefined, environment());
  const tools = () => page.run(TOOLS);
  /** The page after a crash: one that answers, in this shell or the next. */
  const newPage = () => until("the new page", async () => {
    const next = await Page.connect().catch(() => null);
    const alive = next && await Promise.race([next.run("return !window.share"), sleep(1_000)]).catch(() => false);
    if (!alive) next?.socket.close();
    return alive ? next : null;
  }, 40_000);
  await tools();

  await check("the picker shows the source with a preview, and the choice is captured", async () => {
    const settings = await page.run("return share({ frameRate: { ideal: 60, max: 60 } })");
    assert.deepEqual([settings.width, settings.height, settings.displaySurface, settings.cursor], [800, 600, "window", "always"]);
    const [entry, ...more] = await page.run("return shown");
    assert.equal(more.length, 0);
    assert.equal(entry.name, "HiChat test source");
    assert.match(entry.thumbnail, /^data:image\/png;base64,/);
    assert.equal(entry.appIcon, null);
    const size = await page.run(`const i = new Image(); i.src = shown[0].thumbnail; await i.decode(); return [i.width, i.height]`);
    assert.deepEqual(size, [180, 135]);
    const seen = await page.run("return watch(3000)");
    looksRight(seen);
    assert.ok(seen.rate > 50 && seen.rate <= 62, rate(seen));
    console.log(`      asked for 60: ${rate(seen)}`);
  });

  await check("a video element shows the right colours", async () => {
    // WebView2 itself draws pure colours a few levels off (blue as 243), so
    // the measure is how it draws a frame with the exact values.
    const [shown, exact] = await page.run(`const [colours] = args;
      const draw = (picture, width, height) => {
        const c = new OffscreenCanvas(width, height).getContext("2d"); c.drawImage(picture, 0, 0);
        return [[.25, .25], [.75, .25], [.25, .75], [.75, .75]].map(([x, y]) => [...c.getImageData(width * x, height * y, 1, 1).data.slice(0, 3)]);
      };
      const v = document.createElement("video");
      v.muted = true; v.srcObject = new MediaStream([track]); await v.play();
      await new Promise((done) => v.requestVideoFrameCallback(done));
      const shown = draw(v, v.videoWidth, v.videoHeight);
      v.srcObject = null;
      const exact = colours.map(([y, cb, cr]) => {
        const bytes = new Uint8Array(64 * 64 * 1.5).fill(y, 0, 64 * 64);
        for (let i = 64 * 64; i < bytes.length; i += 2) { bytes[i] = cb; bytes[i + 1] = cr; }
        const frame = new VideoFrame(bytes, { format: "NV12", codedWidth: 64, codedHeight: 64, timestamp: 0,
          colorSpace: { primaries: "bt709", transfer: "bt709", matrix: "bt709", fullRange: false } });
        const [pixel] = draw(frame, 64, 64); frame.close(); return pixel;
      });
      return [shown, exact]`, COLOURS);
    const off = Math.max(...shown.flat().map((value, i) => Math.abs(value - exact.flat()[i])));
    assert.ok(off <= 3, JSON.stringify({ shown, exact }));
  });

  await check("diagnostics tell the phases and never a name", async () => {
    const events = await page.run("return events");
    assert.deepEqual(events.map((e) => e.phase),
      ["request_handler_start", "sources_query_start", "sources_query_done", "picker_shown", "result_received"]);
    assert.ok(events.every((e) => Math.abs(e.timestamp - Date.now()) < 60_000));
    assert.doesNotMatch(JSON.stringify(events) + child.log, /HiChat test source/);
  });

  await check("constraints change size and rate, and keep the shape", async () => {
    const after = await page.run(`await track.applyConstraints({ width: { ideal: 640 }, height: { ideal: 360 }, frameRate: { ideal: 15, max: 15 } });
      return [track.getSettings(), track.getConstraints(), await watch(2000)]`);
    assert.deepEqual([after[0].width, after[0].height, after[0].frameRate], [480, 360, 15]);
    assert.equal(after[1].width.ideal, 640);
    looksRight(after[2]);
    assert.ok(Math.abs(after[2].rate - 15) < 1.5, rate(after[2]));
    assert.match(await page.run("return failure(track.applyConstraints({ width: { exact: 1 } }))"), /^OverconstrainedError/);
    assert.equal(await page.run("return track.getConstraints().width.ideal"), 640);
    await page.run("await track.applyConstraints({ frameRate: 30 })");
  });

  await check("the picture follows the window's size", async () => {
    for (const [width, height] of [[1200, 500], [320, 700], [800, 600]]) {
      await source.tell(`size ${width} ${height}`);
      await until("the new size", () => page.run("const s = track.getSettings(); return s.width === args[0] && s.height === args[1]", width, height));
      looksRight(await page.run("return watch(300)"));
    }
  });

  await check("a still and a minimised window keep their last picture", async () => {
    await source.tell("still");
    await sleep(300);
    const still = await page.run("return watch(2000)");
    looksRight(still);
    assert.ok(still.frames >= 5 && still.frames <= 12, `${still.frames} frames`);
    const scaled = await page.run("await track.applyConstraints({ height: 300 }); return [track.getSettings().height, await watch(600)]");
    assert.equal(scaled[0], 300);
    looksRight(scaled[1]);
    await source.tell("move");
    await source.tell("minimise");
    await sleep(500);
    const hidden = await page.run("return [await watch(1500), track.readyState]");
    looksRight(hidden[0]);
    assert.equal(hidden[1], "live");
    await source.tell("restore");
    await sleep(300);
    const back = await page.run("return watch(1000)");
    looksRight(back);
    assert.ok(back.rate > 20, rate(back));
  });

  await check("a page that hangs loses frames and sound, and nothing piles up", async () => {
    const seen = await page.run(`const copy = track.clone();
      const at = []; let reading = true;
      const reader = new MediaStreamTrackProcessor({ track: copy, maxBufferSize: 100 }).readable.getReader();
      const done = (async () => { while (reading) { const { value } = await reader.read(); if (!value) return; at.push([value.timestamp / 1000, performance.now()]); value.close(); } })();
      const sound = [];
      const off = electronAPI.onSystemCaptureLeaseEvent((e) => { if (e.type === "data") sound.push(performance.now()); });
      const lease = await electronAPI.reserveSystemCaptureLease({ kind: "guild", source: "hang" });
      await electronAPI.startSystemCaptureLease(lease);
      const wait = (ms) => new Promise((done) => setTimeout(done, ms));
      await wait(500);
      const start = performance.now(); while (performance.now() < start + 3000); const end = performance.now();
      await wait(1500);
      reading = false; copy.stop(); off(); await electronAPI.releaseSystemCaptureLease(lease); await done;
      const late = (list) => list.filter((t) => t >= end && t < end + 50).length;
      const arrived = at.map(([, now]) => now);
      return { burst: late(arrived), after: arrived.filter((t) => t >= end + 500).length,
        ordered: at.every(([t], i) => !i || t > at[i - 1][0]), soundBurst: late(sound), soundAfter: sound.filter((t) => t >= end + 500).length }`);
    console.log(`      after 3 s: ${JSON.stringify(seen)}`);
    assert.equal(seen.ordered, true);
    // The ring's slots (4 for pictures, 8 for sound) and what is new since.
    assert.ok(seen.burst <= 4 + 4 && seen.soundBurst <= 8 + 4);
    assert.ok(seen.after > 15 && seen.soundAfter > 20);
  });

  await check("the last stop ends the capture, without an event", async () => {
    const result = await page.run(`const copy = track.clone(); track.stop();
      const { frames } = await watch(500, copy); copy.stop();
      await new Promise((done) => setTimeout(done, 300)); return [frames > 5, track.readyState, copy.readyState, ended]`);
    assert.deepEqual(result, [true, "ended", "ended", 0]);
  });

  await check("a closed window ends the track once", async () => {
    await page.run("await share()");
    const thread = await page.run("window.second = track.clone(); second.addEventListener('ended', () => { window.ended += 10; }); return track.readyState");
    assert.equal(thread, "live");
    await source.tell("close");
    await until("the event", () => page.run("return ended >= 11"));
    await sleep(300);
    assert.deepEqual(await page.run("return [ended, track.readyState, second.readyState]"), [11, "ended", "ended"]);
    assert.equal(await page.run("return failure(share())"), "NotAllowedError: Permission denied");
    assert.equal(await page.run("return events.at(-1).phase"), "no_sources");
  });

  await page.quit();
  assert.equal(await exited(child), 0);
  source = await openSource();
  ({ child, page } = await start(undefined, environment()));
  await tools();

  await check("no capture without a choice in an open picker", async () => {
    assert.equal(await page.run("choose = () => null; return failure(share())"), "NotAllowedError: Permission denied");
    assert.equal(await page.run("choose = () => 'window:1:0'; return failure(share())"), "NotAllowedError: Permission denied");
    // An answer before the question, and a second question during the first.
    const answers = await page.run(`choose = () => undefined;
      electronAPI.sendScreenPickerResult(shown[0].id);
      // Either may come first; only one gets the picker.
      const both = [failure(share()), failure(share())];
      await Promise.race(both);
      const asked = performance.now();
      while (events.at(-1)?.phase !== "picker_shown" && performance.now() < asked + 10_000) await new Promise((done) => setTimeout(done, 20));
      window.opened = performance.now() - asked;
      electronAPI.sendScreenPickerResult(null);
      return Promise.all(both)`);
    console.log(`      the picker opened after ${(await page.run("return opened")).toFixed(0)} ms`);
    assert.deepEqual(answers, Array(2).fill("NotAllowedError: Permission denied"));
    assert.match(await page.run("return failure(__TAURI_INTERNALS__.invoke('open_display_capture', { wanted: { width: -1 } }))"), /width|undefined/);
    // WebView2's own picker, reached around the adapter.
    const around = await page.run(`return Promise.race([failure(MediaDevices.prototype.getDisplayMedia.call(navigator.mediaDevices, { video: true })),
      new Promise((done) => setTimeout(done, 5000, "no answer"))])`);
    assert.match(around, /^(NotAllowedError|AbortError|NotReadableError)/);
  });

  await check("a refresh replaces the list; the source list is there without a picker", async () => {
    const lists = await page.run(`choose = () => undefined;
      const first = failure(share());
      const fresh = await new Promise((done) => {
        electronAPI.onScreenPickerRefreshResult(done);
        const timer = setInterval(() => { if (events.at(-1)?.phase === "picker_shown") { clearInterval(timer); electronAPI.refreshScreenPickerSources(); } }, 50);
      });
      electronAPI.sendScreenPickerResult(null); await first;
      return [fresh, await electronAPI.getDesktopSources()]`);
    for (const [entry, ...more] of lists) {
      assert.equal(more.length, 0);
      assert.match(entry.id, /^window:\d+:0$/);
      assert.match(entry.thumbnail, /^data:image\/png/);
    }
  });

  await check("a new page ends the old one's capture, question and lease", async () => {
    await page.run("choose = (s) => s[0].id; await share(); choose = () => undefined; void failure(share())");
    await page.run("await electronAPI.startSystemCaptureLease(await electronAPI.reserveSystemCaptureLease({ kind: 'p2p', source: 'x' }))");
    await page.open("app://hichat/index.html?2");
    await tools();
    assert.deepEqual(await page.run("return electronAPI.getSystemCaptureStatus()"), { state: "stopped" });
    assert.equal(await page.run("await share(); return (await watch(300)).frames > 3"), true);
    await page.run("track.stop()");
  });

  await check("the cursor setting is taken", async () => {
    assert.equal(await page.run("return (await share({ cursor: 'never' })).cursor"), "never");
    assert.equal(await page.run("await track.applyConstraints({ cursor: 'always' }); return track.getSettings().cursor"), "always");
    assert.doesNotMatch(child.log, /cursor setting was refused/);
    await page.run("track.stop()");
  });

  // ─── Sound ───

  const OWN = `window.audio ??= new AudioContext(); await audio.resume();
    window.tone = audio.createOscillator(); const gain = audio.createGain(); gain.gain.value = 0.0015;
    tone.frequency.value = 7350; tone.connect(gain).connect(audio.destination); tone.start();`;
  const heard = ({ other, own }) => `another program's tone ${other.toFixed(0)} dB, our own ${own.toFixed(0)} dB`;

  await check("system audio has the other programs and not our own sound", async () => {
    const quiet = await page.run("return listen()");
    await source.tell("tone");
    await page.run(OWN);
    await sleep(500);
    const both = await page.run("return listen('group')");
    console.log(`      nothing playing: ${heard(quiet)}`);
    console.log(`      both playing: ${heard(both)}`);
    assert.deepEqual(both.header, { sampleRate: 48000, channels: 2, bitsPerSample: 32, formatTag: 3 });
    assert.deepEqual(both.status, { state: "running", owner: "screen_share" });
    assert.deepEqual([both.types, both.released, both.plain], [["header", "data", "stopped"], true, true]);
    assert.ok(both.seconds > 1.3 && both.seconds < 1.8, `${both.seconds} s of sound in 1.5 s`);
    assert.ok(both.other > quiet.other + 15, heard(both));
    assert.ok(both.own < both.other - 15, heard(both));
  });

  await check("one owner at a time, and wrong ids are refused", async () => {
    const answers = await page.run(`const api = electronAPI;
      const lease = await api.reserveSystemCaptureLease({ kind: "p2p", source: "a" });
      const out = [await failure(api.reserveSystemCaptureLease({ kind: "guild", source: "b" })), await failure(api.startSystemCapture()),
        await failure(api.startSystemCaptureLease("other")), await failure(api.startSystemCaptureLease("")),
        await failure(api.reserveSystemCaptureLease({ kind: "x", source: "b" })), await api.releaseSystemCaptureLease("other"),
        await failure(api.startSystemCaptureDiagnostic()), await failure(api.stopSystemCaptureDiagnostic("x"))];
      const starting = failure(api.startSystemCaptureLease(lease)); out.push(await api.releaseSystemCaptureLease(lease), await starting);
      // Sent together, and still in order.
      for (let i = 0; i < 20; i++) {
        const id = await api.reserveSystemCaptureLease({ kind: "p2p", source: "a" });
        const [, , again] = await Promise.all([failure(api.startSystemCaptureLease(id)), api.releaseSystemCaptureLease(id), api.reserveSystemCaptureLease({ kind: "p2p", source: "b" })]);
        await api.releaseSystemCaptureLease(again);
      }
      const token = await api.startSystemCaptureDiagnostic(); out.push((await api.getSystemCaptureStatus()).owner, await api.stopSystemCaptureDiagnostic(token));
      return out`);
    const busy = "Error: System audio capture is already in use.";
    assert.deepEqual(answers, [busy, busy, "Error: System audio capture lease is no longer current.", "Error: Invalid capture lease.",
      "Error: Invalid capture source.", false, busy, "Error: diagnostic capture token is invalid", true, answers[9], "diagnostic", true]);
    assert.match(answers[9], /cancelled|no longer current|done/);
  });

  await check("the older start and stop pair works", async () => {
    const heard = await page.run(`const api = electronAPI; const seen = new Set();
      api.onCaptureAudioHeader(() => seen.add("header")); api.onCaptureAudioData((d) => seen.add(d.constructor.name));
      await api.startSystemCapture(); await new Promise((done) => setTimeout(done, 500));
      const stopped = await api.stopSystemCapture(); api.removeCaptureListeners();
      return [[...seen], stopped ?? null, await api.getSystemCaptureStatus()]`);
    assert.deepEqual(heard, [["header", "Uint8Array"], null, { state: "stopped" }]);
  });

  await check("after a renderer crash both work again, still without our own sound", async () => {
    await page.run("await share(); await electronAPI.startSystemCaptureLease(await electronAPI.reserveSystemCaptureLease({ kind: 'p2p', source: 'x' }))");
    page.send("Page.crash").catch(() => {});
    await until("the crash", () => /\[crash\]/.test(child.log), 10_000);
    // The shell loads the page again itself. The dead one never answers.
    page = await newPage();
    await tools();
    await page.run(OWN);
    await sleep(500);
    const again = await page.run("return listen()");
    console.log(`      ${heard(again)}`);
    assert.ok(again.other > -75 && again.own < again.other - 15, heard(again));
    assert.equal(await page.run("await share(); return (await watch(300)).frames > 3"), true);
    await source.tell("silence");
  });

  await check("a full picture is as fast as it was asked for", async () => {
    await source.tell("size 1920 1080");
    const seen = await page.run("choose = (s) => s[0].id; await share({ frameRate: 60 }); return watch(3000)");
    console.log(`      asked for 60: ${rate(seen)}`);
    looksRight(seen);
    assert.deepEqual([seen.width, seen.height], [1920, 1080]);
    assert.ok(seen.rate > 40, rate(seen));
    await page.run("track.stop()");
  });

  await check("quitting during a capture is clean", async () => {
    await page.run("await electronAPI.startSystemCapture()");
    await page.quit();
    assert.equal(await exited(child), 0);
    assert.doesNotMatch(child.log, /\[shutdown\]|panicked/);
    await until("the browser processes to end", () => ownBrowsers().length === 0, 10_000);
  });

  await check("the test would hear an echo: leaving out the other program instead", async () => {
    ({ child, page } = await start(undefined, { ...environment(), HICHAT_DESKTOP_SILENCED_PID: String(source.pid) }));
    await tools();
    await source.tell("tone");
    await page.run(OWN);
    await sleep(500);
    const turned = await page.run("return listen()");
    await source.tell("silence");
    console.log(`      ${heard(turned)}`);
    assert.ok(turned.own > turned.other + 15, heard(turned));
    await page.quit();
    assert.equal(await exited(child), 0);
  });

  await check("the end of the browser process ends capture and lease; the next one is left out anew", async () => {
    ({ child, page } = await start(undefined, environment()));
    await tools();
    await page.run("await share(); await electronAPI.startSystemCaptureLease(await electronAPI.reserveSystemCaptureLease({ kind: 'p2p', source: 'x' }))");
    const excluded = () => /\d+/.exec(hooks().findLast((line) => line.startsWith("audio without")))[0];
    const before = excluded();
    const mark = hooks().length;
    assert.ok(ownBrowsers().includes(Number(before)), "the process left out is not this run's browser");
    // Only this run's own, found by its folder.
    process.kill(Number(before));
    await until("the news", () => /\[crash\]/.test(child.log), 10_000);
    await until("the end of the sound", () => hooks().slice(mark).includes("audio ended"));
    await until("the end of the capture", () => hooks().slice(mark).includes("capture ended"));
    // The shell starts its own successor.
    assert.equal(await exited(child), 0, child.log);
    page = await newPage();
    await tools();
    await source.tell("tone");
    await page.run(OWN);
    await sleep(500);
    const again = await page.run("return listen()");
    await source.tell("silence");
    assert.notEqual(excluded(), before);
    assert.ok(ownBrowsers().includes(Number(excluded())));
    assert.ok(again.other > -75 && again.own < again.other - 15, heard(again));
    await page.quit();
    await until("the browser processes to end", () => ownBrowsers().length === 0, 20_000);
  });

  for (const [path, wanted] of [["cpu", "our own conversion"], ["warp", "Windows' software renderer"]]) {
    await check(`without the graphics processor: ${wanted}`, async () => {
      ({ child, page } = await start(undefined, { ...environment(), HICHAT_DESKTOP_CAPTURE: path }));
      await tools();
      const seen = await page.run("await share({ width: 1280, height: 720, frameRate: 30 }); return watch(4000)");
      console.log(`      asked for 30: ${rate(seen)}`);
      looksRight(seen);
      assert.deepEqual([seen.width, seen.height], [1280, 720]);
      // No word on speed: a debug build is some 15 times slower here.
      assert.ok(seen.frames >= 3, rate(seen));
      await page.quit();
      assert.equal(await exited(child), 0);
    });
  }

  if (process.env.E2E_SCREEN) {
    await check("a screen, for a second", async () => {
      ({ child, page } = await start(undefined, { ...environment(), HICHAT_DESKTOP_SOURCES_SCREENS: "1" }));
      await tools();
      const seen = await page.run(`choose = (s) => s.find((s) => s.id.startsWith("screen:")).id;
        const settings = await share({ width: 1920, height: 1080, frameRate: 60 });
        const { colours, ...numbers } = await watch(1500); track.stop();
        const screens = shown.filter((s) => s.id.startsWith("screen:"));
        // Decoded and measured in the page; no pixel leaves it.
        const previews = await Promise.all(screens.map(async (s) => {
          const i = new Image(); i.src = s.thumbnail; await i.decode();
          const c = new OffscreenCanvas(i.width, i.height).getContext("2d"); c.drawImage(i, 0, 0);
          const { data } = c.getImageData(0, 0, i.width, i.height);
          return i.width <= 320 && i.height <= 180 && data.some((v, at) => at % 4 !== 3 && v !== data[at % 4]);
        }));
        return { ...numbers, surface: settings.displaySurface, previews }`);
      console.log(`      asked for 60: ${rate(seen)}`);
      assert.deepEqual([seen.surface, seen.format, seen.ordered], ["monitor", "NV12", true]);
      assert.ok(seen.previews.length && seen.previews.every(Boolean), "a screen preview is missing or empty");
      await page.quit();
      assert.equal(await exited(child), 0);
    });
  }
} catch (error) {
  runStopped(error);
} finally {
  for (const source of sources) source.kill();
  await finish();
}
console.log(failures ? `${failures} failed` : "all passed");
process.exit(failures ? 1 : 0);
