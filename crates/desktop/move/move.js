/*
 * Puts the data of the Electron version into this profile, before the client
 * runs for the first time. See implementation/desktop-move.md; the other side
 * is electron/desktop-move-preload.ts.
 */
"use strict";
(async () => {
  const START = "app://hichat/index.html";
  const MARK = "hichat_moved";
  const ARRAYS = { Int8Array, Uint8Array, Uint8ClampedArray, Int16Array, Uint16Array, Int32Array, Uint32Array, Float32Array, Float64Array, BigInt64Array, BigUint64Array, DataView };
  const post = async (what) => {
    const answer = await fetch(`/.move/${what}`, { method: "POST" });
    if (!answer.ok) throw new Error(`move_shell_${answer.status}`);
  };
  const failure = (code) => { throw new Error(code); };

  const bytesOf = (text) => {
    const binary = atob(text);
    const bytes = new Uint8Array(binary.length);
    for (let at = 0; at < binary.length; at++) bytes[at] = binary.charCodeAt(at);
    return bytes;
  };
  const sameBytes = (left, right) => left.length === right.length && left.every((byte, at) => byte === right[at]);
  const typeOf = (value) => Object.prototype.toString.call(value).slice(8, -1);

  /** The value for its encoded form; `encode` in the preload is the inverse. */
  async function decode(code) {
    if (!Array.isArray(code)) return code;
    const [tag, first, second, third, fourth] = code;
    const all = (list) => Promise.all(list.map(decode));
    switch (tag) {
      case "u": return undefined;
      case "n": return Number(first);
      case "i": return BigInt(first);
      case "b": return first === "ArrayBuffer" ? bytesOf(second).buffer : new (ARRAYS[first] ?? failure("move_unknown_type"))(bytesOf(second).buffer);
      case "a": return all(first);
      case "o": return Object.fromEntries(await Promise.all(first.map(async ([name, child]) => [name, await decode(child)])));
      case "d": return new Date(await decode(first));
      case "m": return new Map(await Promise.all(first.map(all)));
      case "s": return new Set(await all(first));
      case "B": return new Blob([bytesOf(second)], { type: first });
      case "F": return new File([bytesOf(fourth)], first, { type: second, lastModified: third });
      case "k": return crypto.subtle.importKey("raw", bytesOf(fourth), first, third, second);
      default: return failure("move_unknown_type");
    }
  }

  /** Whether what the database gave back is what was exported. */
  async function same(code, value) {
    if (!Array.isArray(code)) return Object.is(code, value);
    const [tag, first, second, third, fourth] = code;
    const type = typeOf(value);
    const every = async (codes, values) => {
      if (codes.length !== values.length) return false;
      for (const [at, child] of codes.entries()) if (!(await same(child, values[at]))) return false;
      return true;
    };
    switch (tag) {
      case "u": return value === undefined;
      case "n": return Object.is(Number(first), value);
      case "i": return typeof value === "bigint" && String(value) === first;
      case "b": return type === first
        && sameBytes(bytesOf(second), type === "ArrayBuffer" ? new Uint8Array(value) : new Uint8Array(value.buffer, value.byteOffset, value.byteLength));
      case "a": return type === "Array" && every(first, value);
      case "o": return type === "Object" && Object.keys(value).length === first.length
        && every(first.map(([, child]) => child), first.map(([name]) => (Object.hasOwn(value, name) ? value[name] : failure("move_not_the_same"))));
      case "d": return type === "Date" && same(first, value.getTime());
      case "m": return type === "Map" && every(first.flat(), [...value].flat());
      case "s": return type === "Set" && every(first, [...value]);
      case "B": return type === "Blob" && value.type === first && sameBytes(bytesOf(second), new Uint8Array(await value.arrayBuffer()));
      case "F": return type === "File" && value.name === first && value.type === second && value.lastModified === third
        && sameBytes(bytesOf(fourth), new Uint8Array(await value.arrayBuffer()));
      case "k": {
        if (type !== "CryptoKey" || value.extractable !== third || value.usages.length !== second.length || !second.every((usage) => value.usages.includes(usage))) return false;
        if (third) return sameBytes(bytesOf(fourth), new Uint8Array(await crypto.subtle.exportKey("raw", value)));
        // Its bytes cannot be read, but what it seals must open with them.
        if (first.name !== "AES-GCM" || !second.includes("encrypt")) return true;
        const copy = await crypto.subtle.importKey("raw", bytesOf(fourth), "AES-GCM", false, ["decrypt"]);
        const algorithm = { name: "AES-GCM", iv: new Uint8Array(12) };
        // Never leaves this function, so the fixed nonce protects nothing.
        await crypto.subtle.decrypt(algorithm, copy, await crypto.subtle.encrypt({ ...algorithm, iv: crypto.getRandomValues(algorithm.iv) }, value, new Uint8Array(1)));
        return true;
      }
      default: return false;
    }
  }

  const done = (request) => new Promise((resolve, reject) => {
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => reject(request.error);
    request.onblocked = () => reject(new Error("move_database_busy"));
  });
  const committed = (transaction) => new Promise((resolve, reject) => {
    transaction.oncomplete = resolve;
    transaction.onabort = () => reject(transaction.error ?? new Error("move_write_aborted"));
  });

  async function clear() {
    localStorage.clear();
    for (const { name } of await indexedDB.databases()) await done(indexedDB.deleteDatabase(name));
  }

  function create({ name, version, stores }) {
    const open = indexedDB.open(name, version);
    open.onupgradeneeded = () => {
      for (const { name: store, keyPath, autoIncrement, indexes } of stores) {
        const made = open.result.createObjectStore(store, { keyPath, autoIncrement });
        for (const { name: index, keyPath: path, unique, multiEntry } of indexes) made.createIndex(index, path, { unique, multiEntry });
      }
    };
    return done(open);
  }

  async function write(db, { store, inline, rows }) {
    const values = await Promise.all(rows.map(([key, value]) => Promise.all([decode(key), decode(value)])));
    const writing = db.transaction(store, "readwrite", { durability: "strict" });
    const target = writing.objectStore(store);
    const written = committed(writing);
    for (const [key, value] of values) if (inline) target.put(value); else target.put(value, key);
    await written;
    const source = db.transaction(store, "readonly").objectStore(store);
    const found = await Promise.all(values.map(([key]) => done(source.get(key))));
    for (const [at, [, code]] of rows.entries()) if (!(await same(code, found[at]))) failure("move_not_the_same");
  }

  async function piece(at) {
    const answer = await fetch(`/.move/piece/${at}`);
    if (!answer.ok) failure(`move_piece_${answer.status}`);
    return answer.json();
  }

  async function bring(id, count) {
    await clear();
    const open = new Map();
    const expected = new Map();
    let items = [];
    let ended = false;
    for (let at = 0; at < count; at++) {
      const now = await piece(at);
      if (now.k === "db") {
        open.set(now.name, await create(now));
      } else if (now.k === "rows") {
        await write(open.get(now.db), now);
        const place = JSON.stringify([now.db, now.store]);
        expected.set(place, (expected.get(place) ?? 0) + now.rows.length);
      } else if (now.k === "local") items = now.items;
      else if (now.k === "end") ended = at === count - 1;
      else if (now.k !== "native") failure("move_unknown_piece");
    }
    if (!ended) failure("move_file_cut");
    for (const [place, rows] of expected) {
      const [name, store] = JSON.parse(place);
      if (await done(open.get(name).transaction(store).objectStore(store).count()) !== rows) failure("move_not_the_same");
    }
    for (const db of open.values()) db.close();
    for (const [key, value] of items) localStorage.setItem(key, value);
    for (const [key, value] of items) if (localStorage.getItem(key) !== value) failure("move_not_the_same");
    localStorage.setItem(MARK, id);
    await post("imported");
  }

  /** The program ended soon after the import: localStorage is the one part
   * whose write cannot be waited for. The client has run since, so only what
   * is missing is added. */
  async function complete(id, count) {
    if (localStorage.getItem(MARK) !== id) {
      for (let at = 0; at < count; at++) {
        const now = await piece(at);
        if (now.k === "local") for (const [key, value] of now.items) if (localStorage.getItem(key) === null) localStorage.setItem(key, value);
      }
      localStorage.setItem(MARK, id);
    }
    await post("confirmed");
  }

  const show = (title, text, code, buttons) => {
    for (const [id, value] of Object.entries({ title, text, code })) document.getElementById(id).textContent = value;
    document.getElementById("buttons").replaceChildren(...buttons.map(([label, run]) => {
      const button = document.createElement("button");
      button.textContent = label;
      button.onclick = run;
      return button;
    }));
  };
  const close = ["HiChat'i kapat", () => post("close")];
  const without = ["Eski veriler olmadan başla", () => show(
    "Emin misin?",
    "Bu bilgisayardaki eski şifreli mesajların bu sürümde açılamaz. Eski veriler silinmez, ama daha sonra buraya taşınamaz.",
    "",
    [["Geri dön", () => location.reload()], ["Evet, onlar olmadan başla", async () => {
      await clear();
      await post("skip");
      location.replace(START);
    }]],
  )];

  try {
    const { mode, id, count, code } = await (await fetch("/.move/state")).json();
    if (mode === "import") await bring(id, count);
    else if (mode === "check") await complete(id, count);
    else if (mode === "missing") {
      show("Eski veriler hazır değil", "Bu bilgisayarda önceki HiChat sürümünün verileri var, ama taşınmak üzere hazırlanmamış. Mesaj anahtarlarını kaybetmemek için HiChat'i kapat, önceki sürümü yeniden kur ve güncellemeyi onun içinden yap.", code ?? "", [close, without]);
      return;
    }
    location.replace(START);
  } catch (error) {
    const code = /^move_\w+$/.test(error?.message) ? error.message : `move_failed ${error?.name ?? ""}`;
    show("Veriler taşınamadı", "Hiçbir şey kaybolmadı: eski verilerin olduğu gibi duruyor.", code,
      [["Yeniden dene", () => post("retry")], close, without]);
  }
})().catch(console.error);
