/**
 * Packaged Windows screen-share QA using the real app, Go fixture and LiveKit.
 * Start an isolated e2e PostgreSQL/API fixture on 9092 and LiveKit on 17980/17982.
 * node scripts/measure-windows-screen-share.cjs --exe <packaged HiChat.exe>
 *   --run-dir <e2e/.tmp/run-...> --cert-dir <e2e/.tmp/hichat-e2e-pg...>
 *   --label candidate-h264 --codec h264 --quality 1080p --fps 60 --seconds 900
 * Optional: --impairments yes --lifecycle yes --static yes. Never uses the installed profile.
 * HTTP throttling is not used: per-viewer loopback UDP proxies shape SRTP/ICE.
 */
'use strict';
const { _electron } = require('../e2e/node_modules/playwright');
const fs = require('node:fs');
const path = require('node:path');
const http = require('node:http');
const https = require('node:https');
const crypto = require('node:crypto');
const os = require('node:os');
const { performance } = require('node:perf_hooks');
const { Worker } = require('node:worker_threads');
const { execFileSync } = require('node:child_process');
const { createMediaLink } = require('./screen-share-network.cjs');
const args = Object.fromEntries(process.argv.slice(2).reduce((all, item, index, list) => {
  if (item.startsWith('--')) all.push([item.slice(2), list[index + 1]]); return all;
}, []));
const root = path.resolve(__dirname, '..');
const runDir = path.resolve(args['run-dir'] || '');
const certDir = path.resolve(args['cert-dir'] || '');
const seconds = Number(args.seconds || 30), fps = Number(args.fps || 60);
const quality = args.quality || '1080p', codec = args.codec || 'h264';
function validateArgs() {
  if (!/^[a-z0-9-]+$/.test(args.label || '') || !['720p', '1080p', '1440p'].includes(quality) || !['h264', 'vp9'].includes(codec) || ![30, 60, 120].includes(fps) || !Number.isInteger(seconds) || seconds < 5 || seconds > 3600) throw Error('Invalid QA parameters');
  if (!runDir.startsWith(path.join(root, 'e2e', '.tmp') + path.sep) || !/^run-\d+-\d+-[a-f0-9]{16}$/.test(path.basename(runDir)) || !fs.existsSync(path.join(runDir, 'hichat-e2e-postgres.json'))) throw Error('Use the owned disposable API run directory');
  if (!fs.existsSync(args.exe || '') || !certDir.startsWith(path.join(root, 'e2e', '.tmp') + path.sep) || !fs.existsSync(path.join(certDir, 'server.crt'))) throw Error('Packaged executable or fixture certificate missing');
}
const origin = 'https://127.0.0.1:9543';
const wait = ms => new Promise(resolve => setTimeout(resolve, ms));
const apps = [], servers = [], links = [], sockets = new Set(), pressureWorkers = new Set();
let motionPage;
const report = { label: args.label, quality, fps, codec, requestedSeconds: seconds, phases: [], lifecycle: {}, failures: [],
  topology: 'Packaged Electron; real window capture; one publisher/two viewers; loopback Go9092 and LiveKit17980; per-viewer UDP impairment',
  limitations: ['Synthetic moving window, not a real game; all three clients share this machine', 'Loopback UDP proxy is not a production WAN/TURN measurement', 'System screen audio disabled for the video performance cohort; microphone uses a fixture-only WebAudio oscillator', 'Window capture/compositor and hardware limits are reported, not assumed'] };
const save = () => fs.writeFileSync(path.join(runDir, `screen-${args.label}.json`), JSON.stringify(report, null, 2));
function checkStopRequest() {
  if (fs.existsSync(path.join(runDir, 'screen-stop-request.json'))) {
    report.stoppedByRequest = true;
    throw Error('Screen QA stopped by request');
  }
}
async function api(route, token, method = 'GET', body) {
  const response = await fetch(`http://127.0.0.1:9092/api${route}`, { method, redirect: 'error', signal: AbortSignal.timeout(20000),
    headers: { 'Content-Type': 'application/json', 'X-HiChat-Client': 'web', ...(token ? { Authorization: `Bearer ${token}` } : {}) },
    ...(body === undefined ? {} : { body: JSON.stringify(body) }) });
  const envelope = await response.json();
  if (!response.ok || !envelope.success) throw Error(`Fixture ${method} ${route}: ${response.status}`);
  return envelope.data;
}
async function fixture() {
  const file = path.join(runDir, 'screen-synthetic-fixture.json');
  let data;
  if (fs.existsSync(file)) data = JSON.parse(fs.readFileSync(file, 'utf8'));
  else {
    data = { accounts: ['Publisher', 'Viewer A', 'Viewer B'].map(displayName => ({ displayName, username: `screen_${Date.now()}_${crypto.randomBytes(3).toString('hex')}`, password: `Aa1!${crypto.randomBytes(16).toString('hex')}` })) };
    fs.writeFileSync(file, '', { flag: 'wx', mode: 0o600 });
    const system = path.join(process.env.SystemRoot, 'System32');
    const sid = execFileSync(path.join(system, 'whoami.exe'), ['/user', '/fo', 'csv', '/nh'], { encoding: 'utf8' }).match(/S-1-[\d-]+/)[0];
    execFileSync(path.join(system, 'icacls.exe'), [file, '/inheritance:r', '/grant:r', `*${sid}:(F)`], { stdio: 'ignore' });
    fs.writeFileSync(file, JSON.stringify(data));
  }
  const auth = [];
  for (const account of data.accounts) {
    let result;
    try { result = await api('/auth/login', '', 'POST', { username: account.username, password: account.password }); }
    catch (error) { if (!error.message.includes(': 401')) throw error; result = await api('/auth/register', '', 'POST', { username: account.username, password: account.password, display_name: account.displayName, email: `${account.username}@example.test` }); }
    account.id = result.user.id; auth.push(result);
    await api('/users/me/profile', result.access_token, 'PATCH', { language: 'en', has_seen_welcome: true, has_seen_download_prompt: true });
    await api('/users/me/preferences', result.access_token, 'PATCH', { expected_user_id: result.user.id, data: { voice_settings: { screenShareQuality: quality, screenShareFps: fps, screenShareMode: 'motion', screenShareLowLatency: codec === 'h264', screenShareAudio: false, noiseReduction: false } } });
  }
  if (!data.server) {
    const server = await api('/servers', auth[0].access_token, 'POST', { name: 'Screen Performance QA', host_type: 'self_hosted', livekit_url: 'ws://127.0.0.1:17980', livekit_key: 'devkey', livekit_secret: 'secret' });
    data.server = { id: server.id };
    const groups = await api(`/servers/${server.id}/channels`, auth[0].access_token);
    const channel = await api(`/servers/${server.id}/channels`, auth[0].access_token, 'POST', { name: 'screen-qa', type: 'voice', category_id: groups[0]?.category?.id || '' });
    data.channel = { id: channel.id };
    for (let i = 1; i < auth.length; i++) {
      const invite = await api(`/servers/${server.id}/invites`, auth[0].access_token, 'POST', { max_uses: 1, expires_in: 30, channel_id: channel.id });
      await api('/servers/join', auth[i].access_token, 'POST', { invite_code: invite.code });
    }
  }
  fs.writeFileSync(file, JSON.stringify(data)); return data;
}
async function listen(server, port) {
  server.on('connection', socket => { sockets.add(socket); socket.on('close', () => sockets.delete(socket)); });
  await new Promise((resolve, reject) => { server.once('error', reject); server.listen(port, '127.0.0.1', resolve); }); servers.push(server);
}
async function proxies() {
  const key = fs.readFileSync(path.join(certDir, 'server.key')), cert = fs.readFileSync(path.join(certDir, 'server.crt'));
  const proxy = https.createServer({ key, cert }, (request, response) => {
    const upstream = http.request({ host: '127.0.0.1', port: 9092, path: request.url, method: request.method, headers: { ...request.headers, host: '127.0.0.1:9092', 'x-forwarded-proto': 'https' } }, reply => { response.writeHead(reply.statusCode, reply.headers); reply.pipe(response); });
    upstream.on('error', () => { if (!response.headersSent) response.writeHead(502); response.end(); }); request.on('aborted', () => upstream.destroy()); request.pipe(upstream);
  });
  proxy.on('upgrade', (request, socket, head) => {
    const upstream = http.request({ host: '127.0.0.1', port: 9092, path: request.url, headers: { ...request.headers, host: '127.0.0.1:9092', 'x-forwarded-proto': 'https' } });
    upstream.on('upgrade', (reply, remote, remoteHead) => {
      sockets.add(remote); remote.on('close', () => sockets.delete(remote));
      socket.write(`HTTP/1.1 ${reply.statusCode} Switching Protocols\r\n` + Object.entries(reply.headers).map(([key, value]) => `${key}: ${value}\r\n`).join('') + '\r\n');
      if (head.length) remote.write(head); if (remoteHead.length) socket.write(remoteHead);
      remote.pipe(socket); socket.pipe(remote); socket.on('error', () => remote.destroy()); remote.on('error', () => socket.destroy());
    });
    upstream.on('response', () => socket.end('HTTP/1.1 502 Rejected\r\n\r\n')); upstream.on('error', () => socket.destroy()); upstream.end();
  });
  await listen(proxy, 9543);
  const deny = http.createServer((_request, response) => { response.writeHead(403); response.end(); });
  deny.on('connect', (_request, socket) => socket.end('HTTP/1.1 403 Forbidden\r\n\r\n')); await listen(deny, 9544);
  return crypto.createHash('sha256').update(new crypto.X509Certificate(cert).publicKey.export({ type: 'spki', format: 'der' })).digest('base64');
}
function instrument({ origin, port, proxyAddress }) {
  localStorage.setItem('mqvi_server_url', origin); localStorage.setItem('i18nextLng', 'en'); localStorage.setItem('language', 'en');
  localStorage.setItem('hichat_screen_share_doctor', '1');
  const state = { pcs: [], presented: new Map(), capture: [], nextVideoId: 0 };
  const OriginalPC = RTCPeerConnection;
  const stripLocalCandidates = description => ({ type: description.type, sdp: description.sdp?.split('\r\n').filter(line => !line.startsWith('a=candidate:')).join('\r\n') });
  const candidate = value => {
    if (!value) return value;
    const text = typeof value === 'string' ? value : value.candidate;
    if (!text) return value;
    const fields = text.split(' ');
    if (fields[2]?.toLowerCase() !== 'udp') return null;
    if (Number(fields[5]) !== 17982 || fields[4] !== '127.0.0.1') return null;
    fields[4] = proxyAddress; fields[5] = String(port);
    return typeof value === 'string' ? fields.join(' ') : { ...value.toJSON?.(), ...value, candidate: fields.join(' ') };
  };
  window.RTCPeerConnection = class extends OriginalPC {
    constructor(config, ...rest) {
      super({ ...config, iceServers: [] }, ...rest); state.pcs.push(this);
      // Only client-initiated checks through the test proxy may reach the SFU.
      this.addEventListener('icecandidate', event => { if (event.candidate) event.stopImmediatePropagation(); });
    }
    async createOffer(options) { return stripLocalCandidates(await super.createOffer(options)); }
    async createAnswer(options) { return stripLocalCandidates(await super.createAnswer(options)); }
    get localDescription() { const value = super.localDescription; return value ? stripLocalCandidates(value) : value; }
    setConfiguration(config) { return super.setConfiguration({ ...config, iceServers: [] }); }
    setRemoteDescription(description) {
      const sdp = description.sdp?.split('\r\n').flatMap(line => {
        if (!line.startsWith('a=candidate:')) return [line];
        const transformed = candidate(line.slice(2)); return transformed ? [`a=${transformed}`] : [];
      }).join('\r\n');
      return super.setRemoteDescription({ type: description.type, sdp });
    }
    addIceCandidate(value) { const transformed = candidate(value); return transformed === null ? Promise.resolve() : super.addIceCandidate(transformed); }
  };
  navigator.mediaDevices.getUserMedia = async options => {
    if (options.video || !options.audio) throw Error('Screen QA only provides a synthetic microphone');
    const context = new AudioContext({ sampleRate: 48000 }), oscillator = context.createOscillator(), gain = context.createGain(), destination = context.createMediaStreamDestination();
    oscillator.frequency.value = 220; gain.gain.value = 0.01; oscillator.connect(gain).connect(destination); oscillator.start(); await context.resume();
    return destination.stream;
  };
  const originalCapture = navigator.mediaDevices.getDisplayMedia.bind(navigator.mediaDevices);
  navigator.mediaDevices.getDisplayMedia = async options => {
    const stream = await originalCapture(options);
    state.capture.push(...stream.getVideoTracks().map(track => ({ track, settings: track.getSettings() })));
    return stream;
  };
  window.__screenQA = {
    mark() { for (const row of state.presented.values()) { row.gaps = []; row.phaseStartFrames = row.frames; } },
    async sample() {
      const now = performance.now();
      const room = window.__hichatRoom;
      const remoteTracks = new Set(state.pcs.flatMap(pc => pc.getReceivers().filter(receiver => receiver.track.kind === 'video').map(receiver => receiver.track)));
      const videos = [...document.querySelectorAll('video')].filter(element => element.srcObject?.getVideoTracks().some(track => remoteTracks.has(track)));
      for (const element of videos) if (!state.presented.has(element) || state.presented.get(element).raw !== element.srcObject?.getVideoTracks()[0]) {
        const row = { id: ++state.nextVideoId, raw: element.srcObject?.getVideoTracks()[0], frames: 0, phaseStartFrames: 0, last: 0, started: now, gaps: [] }; state.presented.set(element, row);
        const frame = time => {
          if (state.presented.get(element) !== row) return;
          if (!element.isConnected) { state.presented.delete(element); return; }
          if (row.last && time - row.last > 100) row.gaps.push(time - row.last);
          if (row.gaps.length > 300) row.gaps.shift();
          row.last = time; row.frames++; element.requestVideoFrameCallback(frame);
        };
        element.requestVideoFrameCallback(frame);
      }
      const inbound = [], outbound = [], transport = [];
      for (const pc of state.pcs) {
        if (pc.connectionState === 'closed') continue;
        const stats = await pc.getStats();
        stats.forEach(row => {
          if (['inbound-rtp', 'outbound-rtp'].includes(row.type) && row.kind === 'video') {
            const keys = ['id','ssrc','framesReceived','framesDecoded','framesDropped','framesEncoded','framesSent','bytesSent','bytesReceived','frameWidth','frameHeight','freezeCount','totalFreezesDuration','packetsLost','packetsReceived','qualityLimitationReason','totalEncodeTime','totalDecodeTime','encoderImplementation','decoderImplementation','powerEfficientEncoder','powerEfficientDecoder'];
            const item = Object.fromEntries(keys.filter(key => row[key] !== undefined).map(key => [key, row[key]]));
            item.codec = stats.get(row.codecId)?.mimeType;
            (row.type === 'inbound-rtp' ? inbound : outbound).push(item);
          }
          if (row.type === 'transport' && row.selectedCandidatePairId) {
            const pair = stats.get(row.selectedCandidatePairId), local = stats.get(pair?.localCandidateId), remote = stats.get(pair?.remoteCandidateId);
            transport.push({ protocol: remote?.protocol, localType: local?.candidateType, remoteType: remote?.candidateType,
              throughFixture: remote?.port === port && remote?.address === proxyAddress, rttMs: pair?.currentRoundTripTime * 1000 });
          }
        });
      }
      const publications = room ? [...room.remoteParticipants.values()].flatMap(participant => [...participant.trackPublications.values()].filter(pub => ['screen_share', 'screen_share_audio'].includes(pub.source)).map(pub => ({ sid: pub.trackSid, source: pub.source, name: pub.trackName, subscribed: pub.isSubscribed, enabled: pub.isEnabled }))) : [];
      return { at: now, documentVisible: document.visibilityState, roomState: room?.state, peers: state.pcs.map(pc=>({state:pc.connectionState,ice:pc.iceConnectionState,signaling:pc.signalingState})), inbound, outbound, transport, publications,
        captures: state.capture.map(({track}) => ({ readyState: track.readyState, ...track.getSettings(), deviceId: undefined, groupId: undefined })),
        viewport: { width: innerWidth, height: innerHeight, devicePixelRatio },
        video: videos.map(element => {
          const row = state.presented.get(element), rect = element.getBoundingClientRect();
          const visible = document.visibilityState === 'visible' && rect.width > 0 && rect.height > 0 && rect.bottom > 0 && rect.right > 0 && rect.top < innerHeight && rect.left < innerWidth;
          const ongoingGapMs = visible && !element.paused ? Math.max(0, now - (row.last || row.started)) : 0;
          return { id: row.id, width: element.videoWidth, height: element.videoHeight, domWidth: rect.width, domHeight: rect.height,
            visible, paused: element.paused, readyState: element.readyState, presented: row.frames,
            phasePresented: row.frames - row.phaseStartFrames, ongoingGapMs,
            maxGapMs: Math.max(ongoingGapMs, ...row.gaps, 0),
            gapsOver500ms: row.gaps.filter(gap => gap > 500).length + (ongoingGapMs > 500 ? 1 : 0) };
        }) };
    },
  };
}
async function launch(account, index, data, spki) {
  const profile = fs.mkdtempSync(path.join(runDir, `screen-${args.label}-${index}-`));
  const localInterface = Object.entries(os.networkInterfaces()).filter(([name]) => !/virtual|vEthernet|WSL/i.test(name)).flatMap(([,entries]) => entries).find(item=>item.family==='IPv4'&&!item.internal);
  if (!localInterface) throw Error('A local IPv4 interface is required for Chromium ICE fixture routing');
  const link = await createMediaLink(17982, localInterface.address); links.push(link);
  const app = await _electron.launch({ executablePath: path.resolve(args.exe), timeout: 90000,
    args: [`--user-data-dir=${profile}`, '--mute-audio', '--autoplay-policy=no-user-gesture-required', '--disable-background-networking', '--disable-component-update', '--proxy-server=http://127.0.0.1:9544', '--proxy-bypass-list=127.0.0.1;localhost', `--ignore-certificate-errors-spki-list=${spki}`],
    env: { ...process.env, ELECTRON_FORCE_PROD: '1' } });
  apps.push(app);
  if (path.resolve(await app.evaluate(({ app }) => app.getPath('userData'))).toLowerCase() !== profile.toLowerCase()) throw Error('Profile isolation failed');
  await app.context().addInitScript(instrument, { origin, port: link.port, proxyAddress: link.address });
  const page = await app.firstWindow();
  await page.waitForURL('app://**', { timeout: 30000 }); await page.reload();
  await app.evaluate(({ BrowserWindow }, index) => {
    for (const win of BrowserWindow.getAllWindows()) { win.setSkipTaskbar(true); win.webContents.setBackgroundThrottling(false);
      win.setBounds(index === 0 ? { x: 30, y: 30, width: 1100, height: 760 } : { x: index === 1 ? 0 : 550, y: 0, width: 2000, height: 1250 }); win.showInactive(); }
  }, index);
  await page.getByLabel(/^Username/i).fill(account.username, { timeout: 60000 }); await page.getByLabel(/^Password/i).fill(account.password); await page.getByRole('button', { name: /^Log In$/ }).click();
  await page.locator('.server-rail').waitFor({ timeout: 60000 });
  for (const selector of ['.welcome-btn', '.download-prompt-btn-dismiss']) if (await page.locator(selector).isVisible().catch(() => false)) await page.locator(selector).click();
  await page.locator(`[data-keyboard-reorder-id="${data.server.id}"]`).first().click();
  await page.locator(`[data-keyboard-reorder-id="${data.channel.id}"]`).first().click();
  await page.waitForFunction(() => window.__hichatRoom?.state === 'connected', { timeout: 30000 });
  console.log(`${args.label}: client ${index} connected`);
  return page;
}
async function movingWindow(app) {
  const file = path.join(runDir, 'screen-motion.html');
  const html = `<!doctype html><meta charset="utf-8"><title>HiChat Screen QA Motion</title><style>html,body{margin:0;overflow:hidden;background:#122330}canvas{width:100vw;height:100vh}</style><canvas></canvas><script>
const canvas=document.querySelector('canvas'),ctx=canvas.getContext('2d');let frames=0,last=0,maxGap=0;
function draw(t){if(window.qaMotionPaused||t-last<15){requestAnimationFrame(draw);return}if(canvas.width!==innerWidth)canvas.width=innerWidth;if(canvas.height!==innerHeight)canvas.height=innerHeight;if(last)maxGap=Math.max(maxGap,t-last);last=t;frames++;const w=canvas.width,h=canvas.height;
ctx.fillStyle='#122330';ctx.fillRect(0,0,w,h);for(let i=0;i<28;i++){ctx.fillStyle=['#1a8090','#da7444','#5966ba','#8aa649'][i%4];ctx.fillRect((t*.16+i*110)%(w+100)-100,(i*83)%(h+80)-80,75,75)}
ctx.fillStyle='#ffffff';ctx.font='42px monospace';ctx.fillText('HiChat motion / frame '+frames,35,80);ctx.font='24px monospace';ctx.fillText('Moving shapes, scrolling text, fine lines: 0123456789',35,125);for(let i=0;i<40;i++){ctx.fillStyle=i%2?'#ffffff':'#151515';ctx.fillRect(35+i*5,160,2,100)}
window.qaMotion={frames,maxGap,last,width:w,height:h};requestAnimationFrame(draw)}window.qaMotionMark=()=>{maxGap=0};requestAnimationFrame(draw);</script>`;
  // Respect the packaged app CSP: test animation is an external same-file script.
  fs.writeFileSync(path.join(runDir,'screen-motion.js'), html.split('<script>')[1].split('</script>')[0]);
  fs.writeFileSync(file,html.replace(/<script>[\s\S]*<\/script>/,'<script src="./screen-motion.js"></script>'));
  const size = quality === '720p' ? [1280,720] : quality === '1440p' ? [2560,1440] : [1920,1080];
  await app.evaluate(async ({ BrowserWindow }, { file, size }) => {
    const win = new BrowserWindow({ title: 'HiChat Screen QA Motion', width: size[0], height: size[1], minWidth: size[0], minHeight: size[1], frame: false, useContentSize: true, x: 0, y: 0, show: false, skipTaskbar: true, webPreferences: { nodeIntegration: false, contextIsolation: true, backgroundThrottling: false } });
    await win.loadFile(file); win.showInactive();
  }, { file, size });
  const page=apps[0].windows().find(win=>win.url().endsWith('/screen-motion.html'));
  if(!page) throw Error('Motion source window missing');
  await page.waitForFunction(()=>window.qaMotion?.frames>=30,{timeout:10000});
  report.motionSource=await page.evaluate(()=>window.qaMotion);
  motionPage = page;
}
async function startShare(publisher) {
  await publisher.getByRole('button', { name: 'Share Screen', exact: true }).click();
  await publisher.locator('.sp-tab').filter({ hasText: 'Windows' }).click({ timeout: 20000 });
  await publisher.locator('.sp-source').filter({ hasText: 'HiChat Screen QA Motion' }).click();
  await publisher.waitForFunction(() => !!window.__hichatRoom?.localParticipant.getTrackPublication('screen_share')?.track, { timeout: 30000 });
}
async function watchShare(page) {
  const watch = page.getByRole('button', { name: /Watch screen share/i }).first();
  if (await watch.isVisible().catch(() => false)) await watch.click();
  else {
    const tile = page.locator('.voice-participant').filter({ hasText: 'Publisher' }).first();
    if (await tile.isVisible().catch(() => false)) await tile.click({ button: 'right' });
    await page.getByText('Watch screen share', { exact: true }).first().click({ timeout: 20000 });
  }
  await page.waitForFunction(() => [...document.querySelectorAll('video')].some(video => video.videoWidth > 0), { timeout: 30000 });
}
function sampleProgress(before, after) {
  const decoded = after.inbound.reduce((sum, row) => {
    const old = before.inbound.find(item => item.id === row.id && item.ssrc === row.ssrc);
    return sum + (old && Number.isFinite(row.framesDecoded) && Number.isFinite(old.framesDecoded) ? Math.max(0, row.framesDecoded - old.framesDecoded) : 0);
  }, 0);
  const presented = after.video.reduce((sum, row) => {
    const old = before.video.find(item => item.id === row.id);
    return sum + (old ? Math.max(0, row.presented - old.presented) : 0);
  }, 0);
  return { decoded, presented, receiving: decoded > 0 && presented > 0 };
}
function counterDelta(before, after) {
  return Object.fromEntries(Object.keys(after).map(key => [key, Math.max(0, after[key] - (before[key] || 0))]));
}
function assertFixtureTransports(clients, requireConnected = false) {
  clients.forEach((client, index) => {
    if (client.transport.some(transport => transport.throughFixture !== true || transport.protocol !== 'udp')) throw Error(`Client ${index} media bypassed the UDP fixture`);
    if (requireConnected && !client.transport.length) throw Error(`Client ${index} has no measured fixture media transport`);
  });
}
function summary(samples, index) {
  const rates = [], presentedRates = [], first = samples[0]?.clients[index], last = samples.at(-1)?.clients[index];
  let freezeDelta = 0, freezeMs = 0;
  for (let i=1;i<samples.length;i++) {
    const before = samples[i-1].clients[index], after = samples[i].clients[index], dt=(after.at-before.at)/1000;
    const max = Math.max(0,...after.inbound.map(row => {
      const old=before.inbound.find(item=>item.id===row.id&&item.ssrc===row.ssrc);
      if (!old) return 0;
      freezeDelta += Math.max(0, (row.freezeCount || 0) - (old.freezeCount || 0));
      freezeMs += Math.max(0, (row.totalFreezesDuration || 0) - (old.totalFreezesDuration || 0)) * 1000;
      return dt>0 && Number.isFinite(row.framesDecoded) && Number.isFinite(old.framesDecoded) ? Math.max(0,(row.framesDecoded-old.framesDecoded)/dt) : 0;
    }));
    rates.push(max);
    presentedRates.push(dt > 0 ? sampleProgress(before, after).presented / dt : 0);
  }
  rates.sort((a,b)=>a-b); presentedRates.sort((a,b)=>a-b);
  return { samples: samples.length, decodedFpsMedian: rates[Math.floor(rates.length*.5)] || 0, decodedFpsP10: rates[Math.floor(rates.length*.1)] || 0,
    presentedFpsMedian: presentedRates[Math.floor(presentedRates.length*.5)] || 0,
    dimensions: last?.inbound.map(row=>[row.frameWidth,row.frameHeight]), maxPresentedGapMs: Math.max(0,...samples.flatMap(row=>row.clients[index].video.map(video=>video.maxGapMs))),
    freezeDelta, freezeMs, transport: last?.transport, codec: last?.inbound.map(row=>row.codec),
    viewport: last?.viewport, videoElements: last?.video.map(row=>({domWidth:row.domWidth,domHeight:row.domHeight,visible:row.visible})),
    observedDurationMs: first && last ? last.at - first.at : 0 };
}
async function captureSample(pages) {
  const [clients, source] = await Promise.all([
    Promise.all(pages.map(page=>page.evaluate(()=>window.__screenQA.sample()))),
    motionPage.evaluate(()=>({ at: performance.now(), ...window.qaMotion, documentVisible:document.visibilityState,
      ongoingGapMs: Math.max(0, performance.now() - window.qaMotion.last) })),
  ]);
  assertFixtureTransports(clients);
  return { clients, source };
}
async function phase(pages, name, duration, policy, options = {}) {
  checkStopRequest();
  if (name === 'healthy') { links[2].setPolicy(policy); await wait(5000); }
  await Promise.all(pages.map(page=>page.evaluate(()=>window.__screenQA.mark())));
  await motionPage.evaluate(()=>window.qaMotionMark());
  const boundary = await captureSample(pages);
  assertFixtureTransports(boundary.clients, name === 'healthy');
  const countersBefore = links.map(link=>link.counters());
  links[2].setPolicy(policy);
  const item = { name, duration, policy: policy || {}, samples: [{ elapsedMs: 0, boundary: true, ...boundary }], summary: [] }; report.phases.push(item);
  const start=performance.now();
  let actionDone = !options.action, actionError;
  const actionTask = options.action ? Promise.resolve().then(options.action).catch(error=>{actionError=error;}).finally(()=>{actionDone=true;}) : Promise.resolve();
  while (performance.now()-start < duration*1000 || !actionDone || item.samples.length < 3) {
    const remaining = duration*1000-(performance.now()-start), interval=options.intervalMs || 1000;
    await wait(remaining > 0 ? Math.min(interval, remaining) : interval);
    checkStopRequest();
    const snapshot=await captureSample(pages);
    item.samples.push({elapsedMs:performance.now()-start,...snapshot});
    if (actionError) break;
    if (item.samples.length===2 || item.samples.length%30===0) { console.log(`${args.label}: ${name} ${Math.round((performance.now()-start)/1000)}/${duration}s`); save(); }
  }
  await actionTask;
  if (actionError) throw actionError;
  item.summary=[summary(item.samples,1),summary(item.samples,2)];
  const firstSource = item.samples[0].source, lastSource = item.samples.at(-1).source;
  item.sourceSummary = { fps: (lastSource.frames - firstSource.frames) * 1000 / (lastSource.at - firstSource.at),
    maxGapMs: Math.max(...item.samples.map(sample=>Math.max(sample.source.maxGap, sample.source.ongoingGapMs))),
    width: lastSource.width, height: lastSource.height };
  item.packetCounters=links.map(link=>link.counters());
  item.packetCounterDeltas=item.packetCounters.map((after,index)=>counterDelta(countersBefore[index],after));
  item.observedDurationMs=performance.now()-start;
  item.deliveredDownstreamKbps=item.packetCounterDeltas.map(delta=>delta.deliveredDownstreamBytes*8/item.observedDurationMs);
  item.productDiagnostics=await Promise.all(pages.map(page=>page.evaluate(()=>window.__hichatScreenShareDoctor?.() ?? null)));
  save();
  return item;
}
function startCpuPressure(durationMs) {
  const count = Math.max(1, Math.min(24, Math.floor(os.availableParallelism() * 0.75)));
  const details = { workers: count, durationMs, online: 0, completed: 0, errors: 0 };
  // External bounded CPU load shares the host with all three clients; it does
  // not replace video data or override the application's encoder decisions.
  for (let i = 0; i < count; i++) {
    const worker = new Worker(`const {performance}=require('node:perf_hooks'); const until=performance.now()+${durationMs}; let n=1; while(performance.now()<until){for(let i=0;i<10000;i++)n=Math.sqrt(n+1.0001)};`, { eval: true });
    pressureWorkers.add(worker);
    worker.on('online', () => details.online++);
    worker.on('error', () => details.errors++);
    worker.on('exit', () => { details.completed++; pressureWorkers.delete(worker); });
  }
  return details;
}
async function stopCpuPressure() {
  await Promise.all([...pressureWorkers].map(worker=>worker.terminate())); pressureWorkers.clear();
}
async function viewerWindowAction(index, action) {
  return apps[index].evaluate(({ BrowserWindow }, action) => {
    const win = BrowserWindow.getAllWindows().find(value=>value.webContents.getURL().startsWith('app://'));
    if (!win) throw Error('Viewer main window unavailable');
    if (action === 'minimize') win.minimize(); else { win.restore(); win.showInactive(); }
    return { minimized: win.isMinimized(), visible: win.isVisible(), backgroundThrottling: win.webContents.getBackgroundThrottling() };
  }, action);
}
async function main() {
  validateArgs();
  try {
    checkStopRequest();
    report.asarSha256=crypto.createHash('sha256').update(fs.readFileSync(path.join(path.dirname(path.resolve(args.exe)),'resources/app.asar'))).digest('hex');
    const spki=await proxies(), data=await fixture(), pages=[];
    for(let index=0;index<3;index++) pages.push(await launch(data.accounts[index],index,data,spki));
    report.runtime=await apps[0].evaluate(({app,screen})=>({app:app.getVersion(),electron:process.versions.electron,chrome:process.versions.chrome,displays:screen.getAllDisplays().map(d=>({size:d.size,scaleFactor:d.scaleFactor,refreshRate:d.displayFrequency}))}));
    await movingWindow(apps[0]); await startShare(pages[0]);
    for(const page of pages.slice(1)) await watchShare(page);
    await phase(pages,'healthy',seconds);
    if(args.impairments==='yes') {
      await phase(pages,'bandwidth-2mbps-loss1-rtt100',30,{kbps:2000,loss:.01,rttMs:100});
      await phase(pages,'loss3-rtt100',30,{loss:.03,rttMs:100});
      await phase(pages,'recovery',30);
      await phase(pages,'outage-2s',2,{outage:true},{intervalMs:200});
      await phase(pages,'after-2s-outage',30,undefined,{intervalMs:200});
      report.cpuPressure = startCpuPressure(30_000);
      try { await phase(pages,'cpu-pressure',30); } finally { await stopCpuPressure(); }
      await phase(pages,'after-cpu-pressure',15);
    }
    if(args.static==='yes') {
      await phase(pages,'static-screen',10,undefined,{action:()=>motionPage.evaluate(()=>{window.qaMotionPaused=true;})});
      await phase(pages,'after-static-screen',10,undefined,{action:()=>motionPage.evaluate(()=>{window.qaMotionPaused=false;})});
    }
    if(args.lifecycle==='yes') {
      const reconfigure = await phase(pages,'reconfigure',10,undefined,{action:async()=>{
        await pages[0].getByRole('button',{name:'Screen share settings',exact:true}).click();
        await pages[0].getByRole('button',{name:quality==='720p'?'1080p':'720p',exact:true}).click();
      }});
      const before = reconfigure.samples[0].clients[1], after = reconfigure.samples.at(-1).clients[1];
      const beforeVideo = before.publications.find(pub=>pub.source==='screen_share'), afterVideo = after.publications.find(pub=>pub.source==='screen_share');
      report.lifecycle.reconfigure={before:before.publications,after:after.publications,
        ...sampleProgress(reconfigure.samples.at(-2).clients[1],after),
        publicationChanged:!!beforeVideo&&!!afterVideo&&beforeVideo.sid!==afterVideo.sid,
        sessionPreserved:beforeVideo?.name?.startsWith('hichat-screen-v1:')?beforeVideo.name===afterVideo?.name:null};
      await pages[0].keyboard.press('Escape');
      await phase(pages,'viewer-minimized',5,undefined,{action:async()=>{ report.lifecycle.minimizedWindow=await viewerWindowAction(2,'minimize'); }});
      const resumed = await phase(pages,'viewer-resumed',10,undefined,{action:async()=>{ report.lifecycle.restoredWindow=await viewerWindowAction(2,'restore'); }});
      report.lifecycle.resume={...sampleProgress(resumed.samples.at(-2).clients[2],resumed.samples.at(-1).clients[2]),
        documentVisible:resumed.samples.at(-1).clients[2].documentVisible,
        note:'Actual native minimize/restore; production backgroundThrottling may keep document.visibilityState visible.'};
      await pages[0].getByRole('button',{name:'Stop Sharing',exact:true}).click(); await wait(2000);
      const next = await phase(pages,'new-broadcast',5,undefined,{action:()=>startShare(pages[0])});
      const nextViewer = next.samples.at(-1).clients[1], nextVideo=nextViewer.publications.find(pub=>pub.source==='screen_share');
      report.lifecycle.newBroadcast={publications:nextViewer.publications,
        ...sampleProgress(next.samples.at(-2).clients[1],nextViewer),
        freshWatchRequired:!!nextVideo&&!nextVideo.subscribed,
        newSession:afterVideo?.name?.startsWith('hichat-screen-v1:')?afterVideo.name!==nextVideo?.name:null};
    }
    report.productDiagnostics=await Promise.all(pages.map(page=>page.evaluate(()=>window.__hichatScreenShareDoctor?.() ?? null)));
    report.completed=true; report.performanceAccepted=null;
    report.acceptanceNote='Completed means the measurement finished. Assess measured source rate, viewport/layer, freezes and recovery before performance acceptance.';
    save(); console.log(JSON.stringify({label:args.label,summary:report.phases.map(row=>({name:row.name,source:row.sourceSummary,viewers:row.summary})),lifecycle:report.lifecycle}));
  } catch(error) {
    report.failures.push({message:error.message}); report.packetCounters=links.map(link=>link.counters());
    for (let index=0;!report.stoppedByRequest && index<apps.length;index++) {
      const page=apps[index].windows().find(win=>win.url().startsWith('app://'));
      if (page) report.failures.push({client:index, ui:(await page.locator('body').innerText().catch(()=>'' )).slice(0,3500).replace(/screen_\d+_[a-f0-9]+/g,'[test account]'), media:await page.evaluate(()=>window.__screenQA?.sample()).catch(()=>null),
        productDiagnostics:await page.evaluate(()=>window.__hichatScreenShareDoctor?.() ?? null).catch(()=>null)});
    }
    save(); console.error(error.stack); process.exitCode=report.stoppedByRequest?130:1;
  } finally {
    await stopCpuPressure();
    for(const app of apps.reverse()) await app.evaluate(({app})=>app.exit(0)).catch(()=>{});
    for(const link of links) link.close(); for(const socket of sockets) socket.destroy();
    for(const server of servers.reverse()) {server.closeAllConnections();server.close();}
  }
}
module.exports = { sampleProgress, counterDelta, assertFixtureTransports, summary };
if (require.main === module) void main();
