// A throwaway Electron with the bridge's own modules and an own profile.
// argv: folder of the compiled electron/, client build, profile, server.
const { app, BrowserWindow, protocol, net, session } = require("electron");
const fs = require("node:fs");
const path = require("node:path");
const { pathToFileURL } = require("node:url");
const [compiled, dist, profile, server] = process.argv.slice(-4);
app.setPath("userData", profile);
app.disableHardwareAcceleration();
protocol.registerSchemesAsPrivileged([{ scheme: "app", privileges: { standard: true, secure: true, supportFetchAPI: true, corsEnabled: true, stream: true } }]);

async function main() {
  await app.whenReady();
  protocol.handle("app", ({ url }) => net.fetch(pathToFileURL(path.join(dist, new URL(url).pathname)).toString()));
  const page = new BrowserWindow({ show: false });
  await page.loadURL("app://hichat/robots.txt");
  const messages = await page.webContents.executeJavaScript(`(async () => {
    // The client then uses the server's address, as in the real app.
    window.electronAPI = {};
    localStorage.setItem("mqvi_server_url", ${JSON.stringify(server)});
    localStorage.setItem("tema \\u{1F319}", "koyu");
    const open = (name, stores) => new Promise((resolve, reject) => {
      const request = indexedDB.open(name, 3);
      request.onupgradeneeded = () => stores(request.result);
      request.onsuccess = () => resolve(request.result);
      request.onerror = () => reject(request.error);
    });
    const db = await open("types", (db) => { db.createObjectStore("auto", { autoIncrement: true }); db.createObjectStore("path", { keyPath: ["a", "b"] }).createIndex("many", "tags", { multiEntry: true, unique: true }); });
    const key = await crypto.subtle.generateKey({ name: "HMAC", hash: "SHA-256" }, true, ["sign"]);
    const tx = db.transaction(["auto", "path"], "readwrite");
    tx.objectStore("auto").put({ u: undefined, z: -0, n: NaN, big: 5n, d: new Date(5), bad: new Date(NaN), m: new Map([["a", new Set([1])]]), f: new Float32Array([1.5]),
      part: new Uint8Array([1, 2, 3, 4]).subarray(1, 3), blob: new Blob(["b"], { type: "text/x" }), file: new File(["f"], "ş.txt", { lastModified: 9 }), key, list: [null, "\\uD800", 1e300] });
    tx.objectStore("auto").put("second");
    tx.objectStore("path").put({ a: 1, b: new Date(7), tags: ["x", "y"] });
    await new Promise((resolve, reject) => { tx.oncomplete = resolve; tx.onabort = () => reject(tx.error); });
    db.close();
    (await open("x.search.v1", (db) => db.createObjectStore("s"))).close();
    return JSON.stringify(await (await import("/assets/move-client.js")).fill());
  })().catch((error) => String(error?.stack ?? error))`);
  if (!messages.startsWith("{")) throw new Error(messages);
  fs.writeFileSync(path.join(profile, "app-settings.json"), JSON.stringify({ closeToTray: false, startMinimized: true }));
  fs.writeFileSync(path.join(profile, "registered-games.json"), JSON.stringify({ version: 1, games: [] }));
  fs.writeFileSync(path.join(profile, "overlay-layout-v2.json"), JSON.stringify({ version: 2, mark: "overlay" }));
  require(path.join(compiled, "credentials.js")).saveCredentials("alice", "gizli-şifre", server);
  const expirationDate = Date.now() / 1000 + 3600;
  for (const [name, where] of [["hichat_refresh", "/api/auth"], ["hichat_media", "/api/uploads"], ["other", "/"]]) {
    await session.defaultSession.cookies.set({ url: `${server}${where}`, name, value: `${name}-value`, path: where, expirationDate, httpOnly: true });
  }
  const { exportProfile } = require(path.join(compiled, "desktop-bridge.js"));
  await exportProfile();
  const exported = path.join(profile, "desktop-move.bin");
  const text = fs.readFileSync(exported).toString("latin1");
  // Then an export that must fail: a key that cannot be read.
  const again = new BrowserWindow({ show: false });
  await again.loadURL("app://hichat/robots.txt");
  await again.webContents.executeJavaScript(`new Promise((resolve, reject) => {
    const request = indexedDB.open("foreign", 1);
    request.onupgradeneeded = () => request.result.createObjectStore("s");
    request.onsuccess = async () => {
      const key = await crypto.subtle.generateKey({ name: "AES-GCM", length: 256 }, false, ["encrypt"]);
      const tx = request.result.transaction("s", "readwrite");
      tx.objectStore("s").put(key, 1);
      tx.oncomplete = () => { request.result.close(); resolve(); };
      tx.onabort = () => reject(tx.error);
    };
  })`);
  const other = path.join(profile, "refused.bin");
  const refused = await exportProfile(other).then(() => "done", (error) => error.message);
  console.log(`RESULT ${JSON.stringify({
    messages: JSON.parse(messages), refused, left: fs.readdirSync(profile).filter((name) => name.startsWith("refused")),
    leaks: ["gizli", "eski mesaj", "hichat_refresh", "mqvi_server_url"].filter((word) => text.includes(word)),
  })}`);
}
main().then(() => app.exit(0), (error) => { console.error(error); app.exit(1); });
