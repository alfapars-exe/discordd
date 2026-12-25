/**
 * Drives the installed app on one emulator against a local test server:
 * signs in, opens a channel, sees a message arrive live, and sends one.
 *
 *   node e2e/android.mjs <apk> <folder for screenshots>
 *
 * The APK must have been built with HICHAT_SERVER_URL=http://localhost:9090;
 * `adb reverse` leads that address to this computer.
 */
import { execFileSync } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import { mkdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';

const [apk, shots] = process.argv.slice(2);
const API = 'http://127.0.0.1:9090/api';
const APP = 'net.mqvi.app';
const adb = (...args) => execFileSync('adb', args, { maxBuffer: 64 * 1024 * 1024 });
const shell = (command) => adb('shell', command).toString();
const wait = (ms) => new Promise((done) => setTimeout(done, ms));

async function api(path, token, body) {
  const response = await fetch(API + path, {
    method: body ? 'POST' : 'GET',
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
async function type(id, text) {
  tap(await byId(id));
  await wait(500);
  shell(`input text ${text}`);
}
let shot = 0;
function screenshot(name) {
  writeFileSync(join(shots, `${++shot}-${name}.png`), adb('exec-out', 'screencap', '-p'));
}

mkdirSync(shots, { recursive: true });
const name = `phone${randomBytes(4).toString('hex')}`;
const password = `Aa1${randomBytes(9).toString('hex')}`;
const { access_token: token } = await api('/auth/register', null, {
  username: name,
  password,
  display_name: 'Phone Test',
  email: `${name}@example.test`,
});
const server = await api('/servers', token, {
  name: 'Phone Test Server',
  host_type: 'self_hosted',
  livekit_url: 'https://example.invalid',
  livekit_key: 'e2e-test-only-key',
  livekit_secret: 'e2e-test-only-secret',
});
const groups = await api(`/servers/${server.id}/channels`, token);
const channel = groups.flatMap((g) => g.channels ?? []).find((c) => c.type === 'text');
const messages = `/servers/${server.id}/channels/${channel.id}/messages`;
await api(messages, token, { content: 'Eski mesaj' });

adb('reverse', 'tcp:9090', 'tcp:9090');
adb('install', '-r', apk);
adb('logcat', '-c');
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
} catch (error) {
  screenshot('failure');
  console.error(
    adb('logcat', '-d', '-s', 'ReactNative', 'ReactNativeJS', 'AndroidRuntime')
      .toString()
      .slice(-8000),
  );
  throw error;
}
