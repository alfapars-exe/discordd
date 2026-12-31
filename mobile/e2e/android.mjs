/**
 * Drives the installed app on one emulator against a local test server:
 * signs in, opens a channel, sees a message arrive live, and sends one. Then it
 * talks to the web client in an encrypted server, is killed, and goes on.
 *
 *   node e2e/android.mjs <apk> <folder for screenshots>
 *
 * The APK must have been built with HICHAT_SERVER_URL=http://localhost:9090;
 * `adb reverse` leads that address to this computer. The web client must be
 * served on http://localhost:3030.
 */
import { execFileSync } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import { mkdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { crc32, deflateSync } from 'node:zlib';
import { openWeb } from './web.mjs';

const [apk, shots] = process.argv.slice(2);
const API = 'http://127.0.0.1:9090/api';
const APP = 'net.mqvi.app';
const adb = (...args) => execFileSync('adb', args, { maxBuffer: 64 * 1024 * 1024 });
const shell = (command) => adb('shell', command).toString();
const wait = (ms) => new Promise((done) => setTimeout(done, ms));

async function api(path, token, body, method = body ? 'POST' : 'GET') {
  const response = await fetch(API + path, {
    method,
    headers: {
      'Content-Type': 'application/json',
      'X-HiChat-Client': 'web',
      ...(token ? { Authorization: `Bearer ${token}` } : {}),
    },
    body: body && JSON.stringify(body),
  });
  if (!response.ok) throw new Error(`${path}: ${response.status} ${await response.text()}`);
  return (await response.json()).data;
}

const unescape = (text) =>
  text
    .replace(/&#(\d+);/g, (_, code) => String.fromCodePoint(Number(code)))
    .replace(/&quot;/g, '"')
    .replace(/&apos;/g, "'")
    .replace(/&lt;/g, '<')
    .replace(/&gt;/g, '>')
    .replace(/&amp;/g, '&');

/** What is on the screen, as accessibility services see it. */
function nodes() {
  try {
    // The dump fails while the screen is still moving.
    shell('uiautomator dump /sdcard/ui.xml');
  } catch {
    return [];
  }
  const xml = adb('exec-out', 'cat', '/sdcard/ui.xml').toString();
  return [...xml.matchAll(/<node ([^>]*)>/g)].map(([, source]) =>
    Object.fromEntries(
      [...source.matchAll(/([\w-]+)="([^"]*)"/g)].map((m) => [m[1], unescape(m[2])]),
    ),
  );
}

async function find(what, matches, seconds = 40) {
  const end = Date.now() + seconds * 1000;
  let seen = [];
  while (Date.now() < end) {
    seen = nodes();
    const node = seen.find(matches);
    if (node) return node;
    // Offered over any page once there are keys, until a password is set.
    const later = seen.find((n) => n['resource-id'] === 'recovery-later');
    if (later) tap(later);
    await wait(500);
  }
  const texts = seen.map((n) => n['resource-id'] || n.text).filter(Boolean);
  throw new Error(`${what} did not appear. On screen: ${JSON.stringify(texts)}`);
}
const byId = (id, seconds) => find(id, (n) => n['resource-id'] === id, seconds);
const byText = (text, seconds) => find(`"${text}"`, (n) => n.text === text, seconds);

function tap(node) {
  const [x1, y1, x2, y2] = node.bounds.match(/\d+/g).map(Number);
  shell(`input tap ${(x1 + x2) >> 1} ${(y1 + y2) >> 1}`);
}
/** Goes back through a conversation until a text is on the screen. */
async function scrollTo(text) {
  for (let i = 0; i < 8; i++) {
    const seen = await byText(text, 4).catch(() => undefined);
    if (seen) return;
    shell('input swipe 500 700 500 1400 400');
  }
  await byText(text, 4);
}
async function type(id, text) {
  tap(await byId(id));
  await wait(500);
  shell(`input text ${text}`);
}
/** How much of an element is green, which is what Chrome's test camera shows. */
function green(node) {
  const [x1, y1, x2, y2] = node.bounds.match(/\d+/g).map(Number);
  const raw = adb('exec-out', 'screencap');
  const width = raw.readUInt32LE(0);
  const start = raw.length - width * raw.readUInt32LE(4) * 4;
  let [found, all] = [0, 0];
  for (let y = y1; y < y2; y += 4) {
    for (let x = x1; x < x2; x += 4) {
      const at = start + (y * width + x) * 4;
      const [r, g, b] = raw.subarray(at, at + 3);
      all++;
      if (g > r + 40 && g > b + 40) found++;
    }
  }
  return found / all;
}
let shot = 0;
function screenshot(name) {
  writeFileSync(join(shots, `${++shot}-${name}.png`), adb('exec-out', 'screencap', '-p'));
}

/** A picture of one colour. */
function png(size, colour) {
  const chunk = (type, data) => {
    const body = Buffer.concat([Buffer.from(type), data]);
    const [length, sum] = [Buffer.alloc(4), Buffer.alloc(4)];
    length.writeUInt32BE(data.length);
    sum.writeUInt32BE(crc32(body));
    return Buffer.concat([length, body, sum]);
  };
  const head = Buffer.from([0, 0, 0, size, 0, 0, 0, size, 8, 2, 0, 0, 0]);
  const row = [0, ...Array.from({ length: size }, () => colour).flat()];
  const rows = Buffer.from(Array.from({ length: size }, () => row).flat());
  return Buffer.concat([
    Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    chunk('IHDR', head),
    chunk('IDAT', deflateSync(rows)),
    chunk('IEND', Buffer.alloc(0)),
  ]);
}

mkdirSync(shots, { recursive: true });
async function register(kind) {
  const username = `${kind}${randomBytes(4).toString('hex')}`;
  const password = `Aa1${randomBytes(9).toString('hex')}`;
  const { access_token: token } = await api('/auth/register', null, {
    username,
    password,
    display_name: `${kind} test`,
    email: `${username}@example.test`,
  });
  return { username, password, token };
}
const { username: name, password, token } = await register('phone');
const other = await register('web');
const server = await api('/servers', token, {
  name: 'Phone Test Server',
  host_type: 'self_hosted',
  // What `livekit-server --dev` takes.
  livekit_url: 'ws://127.0.0.1:7880',
  livekit_key: 'devkey',
  livekit_secret: 'secret',
});
const groups = await api(`/servers/${server.id}/channels`, token);
const channel = groups.flatMap((g) => g.channels ?? []).find((c) => c.type === 'text');
const room = groups.flatMap((g) => g.channels ?? []).find((c) => c.type === 'voice');
const messages = `/servers/${server.id}/channels/${channel.id}/messages`;
await api(messages, token, { content: 'Eski mesaj' });
const invite = await api(`/servers/${server.id}/invites`, token, { max_uses: 1, expires_in: 30 });
await api('/servers/join', other.token, { invite_code: invite.code });
const phoneDevices = async () => (await api('/devices', token)).map((d) => d.device_id).join();

adb('reverse', 'tcp:9090', 'tcp:9090');
adb('reverse', 'tcp:7880', 'tcp:7880');
adb('install', '-r', apk);
adb('logcat', '-G', '16M');
adb('logcat', '-c');
let web;
try {
  shell(`am start -W -n ${APP}/.MainActivity`);
  await byId('login-submit', 120);
  screenshot('login');

  await type('login-name', name);
  await type('login-password', 'wrong-password');
  tap(await byId('login-submit'));
  await byId('login-error');
  console.log('a wrong password is refused');

  tap(await byId('login-password'));
  shell('input keyevent KEYCODE_MOVE_END');
  shell(`input keyevent ${'KEYCODE_DEL '.repeat(20)}`);
  await type('login-password', password);
  tap(await byId('login-submit'));
  // Everyone is greeted once.
  tap(await byId('welcome-close'));
  const row = await byId(`channel-${channel.name}`);
  screenshot('channels');
  console.log('signed in; the server and its channels are listed');

  tap(row);
  await byText('Eski mesaj');
  // Nothing asks the server again here, so this one can only come over the WebSocket.
  await api(messages, token, { content: 'Canlı mesaj 👋' });
  await byText('Canlı mesaj 👋');
  console.log('an old message is read and a new one arrives live');

  await type('composer', 'telefondan');
  tap(await byId('send'));
  await byText('telefondan');
  screenshot('chat');
  const page = await api(messages, token);
  if (!page.messages.some((m) => m.content === 'telefondan')) {
    throw new Error('the message sent from the phone is not on the server');
  }
  console.log('a message sent from the phone is on the server');

  await api(`/servers/${server.id}`, token, { e2ee_enabled: true }, 'PATCH');
  const device = await phoneDevices();
  if (!device || device.includes(',')) throw new Error(`the phone's devices: "${device}"`);
  web = await openWeb({ ...other, server: server.name, channel: channel.name });
  await web.send('Webden şifreli 🔐');
  await byText('Webden şifreli 🔐');
  console.log('the phone reads what the web client encrypted');
  await type('composer', 'telefondan-gizli');
  tap(await byId('send'));
  await web.sees('telefondan-gizli');
  screenshot('encrypted');
  console.log('the web client reads what the phone encrypted');

  const fromWeb = join(shots, 'webden.png');
  writeFileSync(fromWeb, png(80, [0, 160, 90]));
  await web.sendPicture(fromWeb);
  // Hidden until the phone's own classifier has looked at it and found nothing.
  await byId('picture-webden.png');
  await wait(1000);
  await byId('picture-webden.png'); // Still there: a picture that cannot be drawn becomes a file.
  screenshot('picture-from-web');
  console.log('the phone clears and shows a picture the web client encrypted');

  // Three frames; the second and third draw only the middle anew. The models find the whole
  // frames clean, but not that middle alone.
  await web.sendPicture(join(import.meta.dirname, 'moving.gif'));
  tap(await byId('still-moving.gif')); // The emulator asks for less motion.
  await byId('picture-moving.gif');
  await wait(1000);
  await byId('picture-moving.gif');
  screenshot('animation-from-web');
  console.log('the phone clears every frame of a short animation');

  const fromPhone = join(shots, 'telefondan.png');
  writeFileSync(fromPhone, png(90, [220, 60, 60]));
  adb('push', fromPhone, '/sdcard/Pictures/telefondan.png');
  shell(
    'am broadcast -a android.intent.action.MEDIA_SCANNER_SCAN_FILE -d file:///sdcard/Pictures/telefondan.png',
  );
  tap(await byId('attach'));
  tap(await byId('attach-photos'));
  tap(await find('a photo to choose', (n) => /^(Photo|Media) taken/.test(n['content-desc'])));
  screenshot('choosing');
  tap(await find('the button that takes it', (n) => /^(Add|Done)\b/.test(n.text)));
  await find('the chosen file', (n) => / · \d+ B$/.test(n.text));
  tap(await byId('send'));
  await web.seesPicture();
  screenshot('picture-from-phone');
  console.log('the web client opens a picture the phone encrypted');

  shell(`am force-stop ${APP}`);
  await web.send('Telefon kapalıyken');
  shell(`am start -W -n ${APP}/.MainActivity`);
  const first = await find(
    'the login or the channels',
    (n) => ['login-submit', `channel-${channel.name}`].includes(n['resource-id']),
    120,
  );
  if (first['resource-id'] === 'login-submit') {
    console.log('(the session did not survive over plain http: signing in again)');
    await type('login-name', name);
    await type('login-password', password);
    tap(await byId('login-submit'));
  }
  tap(await byId(`channel-${channel.name}`));
  await byText('Telefon kapalıyken');
  // The pictures below have moved them out of sight.
  await scrollTo('telefondan-gizli');
  await scrollTo('Webden şifreli 🔐');
  for (let i = 0; i < 4; i++) shell('input swipe 500 1500 500 500 200');
  await web.send('Yeniden açılınca');
  await byText('Yeniden açılınca');
  await type('composer', 'hala-gizli');
  tap(await byId('send'));
  await web.sees('hala-gizli');
  screenshot('after-restart');
  if ((await phoneDevices()) !== device) throw new Error('the phone made itself new keys');
  console.log('after being killed the phone goes on with the same keys');

  const stored = (await api(messages, token)).messages;
  const secret = stored.filter((m) => m.encryption_version === 1);
  if (secret.length !== 8 || /ifreli|gizli|kapal|Yeniden/.test(JSON.stringify(stored))) {
    throw new Error(`the server holds ${secret.length} encrypted messages, or can read one`);
  }
  const files = secret.flatMap((m) => m.attachments ?? []);
  if (files.length !== 3) throw new Error(`the server holds ${files.length} files`);
  for (const { file_url: url } of files) {
    const response = await fetch(new URL(url, API), {
      headers: { Authorization: `Bearer ${token}` },
    });
    const bytes = Buffer.from(await response.arrayBuffer());
    if (!response.ok || !bytes.length || /IHDR|GIF89a/.test(bytes.toString('latin1'))) {
      throw new Error(`a stored file is missing or readable: ${response.status}`);
    }
  }
  console.log('the server holds only ciphertext');

  // The room below encrypts sound and pictures with a key that the media server never gets.
  for (const permission of ['RECORD_AUDIO', 'CAMERA', 'POST_NOTIFICATIONS']) {
    shell(`pm grant ${APP} android.permission.${permission}`);
  }
  await web.joinVoice(room.name);
  await web.camera(true);
  shell('input keyevent KEYCODE_BACK');
  tap(await byId(`channel-${room.name}`));
  await byId('voice-camera', 90);
  const end = Date.now() + 60_000;
  let seen = 0;
  while ((seen = green(await byId(`person-${other.username}`))) < 0.25) {
    if (Date.now() > end) throw new Error(`the web client's camera is not drawn: ${seen}`);
    await wait(1000);
  }
  screenshot('camera-from-web');
  console.log('the phone shows the camera that the web client encrypted');

  // More than once: a camera that starts while another one stops has ended the call before.
  for (let round = 1; round <= 4; round++) {
    await web.camera(false);
    tap(await byId('voice-camera'));
    await web.seesVideo();
    if (round === 4) break;
    tap(await byId('voice-camera'));
    await web.camera(true);
    await wait(2000);
  }
  screenshot('camera-from-phone');
  await web.screenshot(join(shots, 'camera-from-phone-web.png'));
  console.log("the web client shows the phone's encrypted camera");

  shell('input keyevent KEYCODE_HOME');
  await wait(5000);
  if (!/VoiceCallService/.test(shell(`dumpsys activity services ${APP}`))) {
    throw new Error('the call does not go on in the background');
  }
  shell(`am start -W -n ${APP}/.MainActivity`);
  tap(await byId('voice-leave'));
  // Leaving closes the page of the room.
  await byId(`channel-${room.name}`);
  await wait(1000);
  if (/VoiceCallService/.test(shell(`dumpsys activity services ${APP}`))) {
    throw new Error('the call service goes on after leaving');
  }
  console.log('the call goes on in the background and ends when left');
} catch (error) {
  screenshot('failure');
  await web?.screenshot(join(shots, 'failure-web.png'));
  writeFileSync(join(shots, 'phone.log'), adb('logcat', '-d'));
  console.error(
    adb('logcat', '-d', '-s', 'ReactNative', 'ReactNativeJS', 'AndroidRuntime')
      .toString()
      .slice(-8000),
  );
  throw error;
} finally {
  await web?.close();
}
