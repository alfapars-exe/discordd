/**
 * Reads everything the client stored in this profile and hands it to the main
 * process in pieces. Preload of the bridge's hidden window, which shows a
 * static file of app://hichat, so no client code runs next to it.
 * The format is described in implementation/desktop-move.md; its reader is
 * crates/desktop/move/move.js.
 */
import { ipcRenderer } from "electron";

/** JSON values stand for themselves; everything else is [tag, ...data]. */
export type Encoded = null | string | number | boolean | [string, ...unknown[]];

const TYPED_ARRAYS = new Set([
  "Int8Array", "Uint8Array", "Uint8ClampedArray", "Int16Array", "Uint16Array", "Int32Array", "Uint32Array",
  "Float32Array", "Float64Array", "BigInt64Array", "BigUint64Array", "DataView",
]);
const MAX_DEPTH = 200;
const PIECE = 2 * 1024 * 1024;
const BATCH = 100;
const PENDING_KEY = "group_pending_key:v1:";
const PENDING = "group_pending:v1:";

function base64(bytes: Uint8Array): string {
  let binary = "";
  for (let at = 0; at < bytes.length; at += 0x8000) binary += String.fromCharCode(...bytes.subarray(at, at + 0x8000));
  return btoa(binary);
}

/** `rawKeys` has the bytes of the keys that were replaced on the way out. */
export async function encode(value: unknown, rawKeys?: Map<unknown, Uint8Array>, depth = 0): Promise<Encoded> {
  if (depth > MAX_DEPTH) throw new Error("move_value_too_deep");
  if (value === null || typeof value === "string" || typeof value === "boolean") return value;
  if (value === undefined) return ["u"];
  if (typeof value === "number") return Number.isFinite(value) && !Object.is(value, -0) ? value : ["n", Object.is(value, -0) ? "-0" : String(value)];
  if (typeof value === "bigint") return ["i", String(value)];
  if (typeof value !== "object") throw new Error("move_unknown_type");
  // Not instanceof: values can come from another realm.
  const type = Object.prototype.toString.call(value).slice(8, -1);
  const inner = (child: unknown) => encode(child, rawKeys, depth + 1);
  if (type === "ArrayBuffer") return ["b", type, base64(new Uint8Array(value as ArrayBuffer))];
  if (TYPED_ARRAYS.has(type)) {
    const view = value as ArrayBufferView;
    return ["b", type, base64(new Uint8Array(view.buffer as ArrayBuffer, view.byteOffset, view.byteLength))];
  }
  switch (type) {
    case "Array": {
      const items: Encoded[] = [];
      const list = value as unknown[];
      for (let at = 0; at < list.length; at++) {
        if (!(at in list)) throw new Error("move_unknown_type");
        items.push(await inner(list[at]));
      }
      return ["a", items];
    }
    case "Object": {
      const fields: [string, Encoded][] = [];
      for (const [name, child] of Object.entries(value)) fields.push([name, await inner(child)]);
      return ["o", fields];
    }
    case "Date": return ["d", await inner((value as Date).getTime())];
    case "Map": {
      const entries: [Encoded, Encoded][] = [];
      for (const [key, child] of value as Map<unknown, unknown>) entries.push([await inner(key), await inner(child)]);
      return ["m", entries];
    }
    case "Set": {
      const items: Encoded[] = [];
      for (const child of value as Set<unknown>) items.push(await inner(child));
      return ["s", items];
    }
    case "Blob": {
      const blob = value as Blob;
      return ["B", blob.type, base64(new Uint8Array(await blob.arrayBuffer()))];
    }
    case "File": {
      const file = value as File;
      return ["F", file.name, file.type, file.lastModified, base64(new Uint8Array(await file.arrayBuffer()))];
    }
    case "CryptoKey": {
      const key = value as CryptoKey;
      if (key.type !== "secret") throw new Error("move_unknown_type");
      const raw = rawKeys?.get(key) ?? (key.extractable ? new Uint8Array(await crypto.subtle.exportKey("raw", key)) : null);
      if (!raw) throw new Error("move_key_not_readable");
      return ["k", { ...key.algorithm }, [...key.usages], key.extractable, base64(raw)];
    }
    default: throw new Error("move_unknown_type");
  }
}

type Sealed = { iv: number[]; ciphertext: ArrayBuffer };
type Envelope = { manifest: Sealed; files: Sealed[]; encryptedFiles: Sealed[] };

/** The key of pending group sends cannot be read. What it protects gets a new
 * one, with the additional data client/src/crypto/pendingGroupSendStorage.ts
 * uses. A record that does not open stays as it is: the client already lists
 * it as failed, and will again. */
export async function resealPending(name: string, record: unknown, old: CryptoKey, fresh: CryptoKey): Promise<unknown> {
  try {
    const scope = JSON.parse(name.slice(PENDING.length, name.indexOf("]:") + 1)) as string[];
    const target = JSON.parse(name.slice(name.indexOf("]:") + 2)) as string[];
    const seal = async (part: Sealed, tag: string): Promise<Sealed> => {
      const additionalData = new TextEncoder().encode(JSON.stringify(["hichat-group-pending-v1", ...scope, ...target, tag]));
      const plain = await crypto.subtle.decrypt({ name: "AES-GCM", iv: Uint8Array.from(part.iv), additionalData }, old, part.ciphertext);
      const iv = crypto.getRandomValues(new Uint8Array(12));
      const ciphertext = await crypto.subtle.encrypt({ name: "AES-GCM", iv, additionalData }, fresh, plain);
      return { iv: Array.from(iv), ciphertext };
    };
    const envelope = record as Envelope;
    const all = (kind: "files" | "encryptedFiles") => Promise.all(envelope[kind].map((part, at) => seal(part, `${kind}:${at}`)));
    return { ...envelope, manifest: await seal(envelope.manifest, "manifest"), files: await all("files"), encryptedFiles: await all("encryptedFiles") };
  } catch {
    return record;
  }
}

const done = <T>(request: IDBRequest<T>) => new Promise<T>((resolve, reject) => {
  request.onsuccess = () => resolve(request.result);
  request.onerror = () => reject(request.error ?? new Error("move_database_failed"));
});

/** Indexes and caches the client makes again by itself. */
export function isDerived(database: string): boolean {
  return database.endsWith(".search.v1") || database === "mqvi_wallpaper";
}

async function pendingKeys(store: IDBObjectStore, rawKeys: Map<unknown, Uint8Array>) {
  const range = IDBKeyRange.bound(PENDING_KEY, `${PENDING_KEY}\uffff`);
  const [names, keys] = await Promise.all([done(store.getAllKeys(range)), done(store.getAll(range))]);
  const replaced = new Map<string, { old: CryptoKey; fresh: CryptoKey }>();
  for (const [at, name] of names.entries()) {
    const old = keys[at] as CryptoKey;
    if (Object.prototype.toString.call(old) !== "[object CryptoKey]" || old.extractable) continue;
    const raw = crypto.getRandomValues(new Uint8Array(32));
    const fresh = await crypto.subtle.importKey("raw", raw, "AES-GCM", false, ["encrypt", "decrypt"]);
    rawKeys.set(fresh, raw);
    replaced.set(String(name).slice(PENDING_KEY.length), { old, fresh });
  }
  return replaced;
}

async function sendDatabase(name: string, send: (piece: unknown) => Promise<void>): Promise<void> {
  const open = indexedDB.open(name);
  open.onupgradeneeded = () => open.transaction?.abort();
  const db = await done(open);
  try {
    const names = Array.from(db.objectStoreNames);
    const read = (store: string) => db.transaction(store, "readonly").objectStore(store);
    await send({
      k: "db", name, version: db.version,
      stores: names.map(store => {
        const source = read(store);
        return {
          name: store, keyPath: source.keyPath, autoIncrement: source.autoIncrement,
          indexes: Array.from(source.indexNames).map(index => {
            const { keyPath: path, unique, multiEntry } = source.index(index);
            return { name: index, keyPath: path, unique, multiEntry };
          }),
        };
      }),
    });
    for (const store of names) {
      const rawKeys = new Map<unknown, Uint8Array>();
      const pending = await pendingKeys(read(store), rawKeys);
      const inline = read(store).keyPath !== null;
      let from: IDBKeyRange | undefined;
      let rows: [Encoded, Encoded][] = [];
      let size = 0;
      const flush = async () => {
        if (rows.length) await send({ k: "rows", db: name, store, inline, rows });
        rows = [];
        size = 0;
      };
      for (;;) {
        const source = read(store);
        const [keys, values] = await Promise.all([done(source.getAllKeys(from, BATCH)), done(source.getAll(from, BATCH))]);
        if (keys.length !== values.length) throw new Error("move_database_changed");
        for (const [at, key] of keys.entries()) {
          let value: unknown = values[at];
          if (typeof key === "string" && key.startsWith(PENDING_KEY)) {
            value = pending.get(key.slice(PENDING_KEY.length))?.fresh ?? value;
          } else if (typeof key === "string" && key.startsWith(PENDING)) {
            const own = pending.get(key.slice(PENDING.length, key.indexOf("]:") + 1));
            if (own) value = await resealPending(key, value, own.old, own.fresh);
          }
          const row: [Encoded, Encoded] = [await encode(key), await encode(value, rawKeys)];
          size += JSON.stringify(row).length;
          rows.push(row);
          if (size > PIECE) await flush();
        }
        if (keys.length < BATCH) break;
        from = IDBKeyRange.lowerBound(keys[keys.length - 1], true);
      }
      await flush();
    }
  } finally {
    db.close();
  }
}

export async function collect(send: (piece: unknown) => Promise<void>): Promise<void> {
  for (const { name } of await indexedDB.databases()) {
    if (name && !isDerived(name)) await sendDatabase(name, send);
  }
  const items: [string, string][] = [];
  for (let at = 0; at < localStorage.length; at++) {
    const key = localStorage.key(at);
    if (key !== null) items.push([key, localStorage.getItem(key) ?? ""]);
  }
  await send({ k: "local", items });
}

// Tests load this file for its functions, outside a window.
if (typeof window !== "undefined" && ipcRenderer) {
  collect(piece => ipcRenderer.invoke("desktop-move-piece", JSON.stringify(piece)))
    .then(() => ipcRenderer.invoke("desktop-move-done", null))
    // Only the fixed code: a message could quote stored data.
    .catch((error: unknown) => ipcRenderer.invoke("desktop-move-done", error instanceof Error && error.message.startsWith("move_") ? error.message : "move_failed"));
}
