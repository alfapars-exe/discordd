/**
 * The encrypted file that carries a profile to the Tauri shell: one JSON
 * header line, then pieces of `u32 length | nonce | AES-256-GCM`.
 * See implementation/desktop-move.md.
 */
import { createCipheriv, createDecipheriv, randomBytes, randomUUID } from "node:crypto";
import * as fs from "node:fs";

export const MOVE_FILE = "desktop-move.bin";
const VERSION = 1;
const NONCE = 12;
const TAG = 16;

/** Seals and opens the file key; safeStorage in the app. */
export interface KeySeal { encryptString(plain: string): Buffer; decryptString(sealed: Buffer): string }

function additional(id: string, index: number, last: boolean): Buffer {
  return Buffer.from(`hichat-move-v${VERSION}|${id}|${index}|${last ? 1 : 0}`);
}

export class MoveWriter {
  private readonly id = randomUUID();
  private readonly key = randomBytes(32);
  private readonly fd: number;
  private index = 0;

  /** `localStateKey` is `os_crypt.encrypted_key` of the profile's Local State. */
  constructor(private readonly path: string, seal: KeySeal, localStateKey: string, from: string) {
    this.fd = fs.openSync(`${path}.tmp`, "w");
    const header = { v: VERSION, id: this.id, from, dpapi: localStateKey, key: seal.encryptString(this.key.toString("base64")).toString("base64") };
    fs.writeSync(this.fd, `${JSON.stringify(header)}\n`);
  }

  add(piece: string, last = false): void {
    const nonce = randomBytes(NONCE);
    const cipher = createCipheriv("aes-256-gcm", this.key, nonce);
    cipher.setAAD(additional(this.id, this.index++, last));
    const sealed = Buffer.concat([nonce, cipher.update(piece, "utf8"), cipher.final(), cipher.getAuthTag()]);
    const length = Buffer.alloc(4);
    length.writeUInt32LE(sealed.length);
    const whole = Buffer.concat([length, sealed]);
    for (let at = 0; at < whole.length;) at += fs.writeSync(this.fd, whole, at);
  }

  /** The file appears under its name only here, complete. */
  finish(): void {
    this.add(JSON.stringify({ k: "end" }), true);
    fs.fsyncSync(this.fd);
    fs.closeSync(this.fd);
    this.key.fill(0);
    fs.renameSync(`${this.path}.tmp`, this.path);
  }

  abort(): void {
    try { fs.closeSync(this.fd); } catch { /* Closed already. */ }
    this.key.fill(0);
    removeMove(this.path);
  }
}

/** Reads the whole file and returns the number of pieces; throws on damage. */
export function readMove(path: string, seal: KeySeal, piece: (text: string) => void = () => {}): number {
  const fd = fs.openSync(path, "r");
  try {
    const read = (length: number, position: number) => {
      const buffer = Buffer.alloc(length);
      let got = 0;
      while (got < length) {
        const now = fs.readSync(fd, buffer, got, length - got, position + got);
        if (!now) throw new Error("move_file_cut");
        got += now;
      }
      return buffer;
    };
    const { size } = fs.fstatSync(fd);
    const start = read(Math.min(size, 16 * 1024), 0);
    const end = start.indexOf(10);
    if (end < 0) throw new Error("move_file_invalid");
    const header = JSON.parse(start.toString("utf8", 0, end)) as { v: number; id: string; key: string };
    if (header.v !== VERSION) throw new Error("move_file_invalid");
    const key = Buffer.from(seal.decryptString(Buffer.from(header.key, "base64")), "base64");
    let at = end + 1;
    let index = 0;
    while (at < size) {
      const length = read(4, at).readUInt32LE();
      if (length < NONCE + TAG || at + 4 + length > size) throw new Error("move_file_cut");
      const sealed = read(length, at + 4);
      at += 4 + length;
      const decipher = createDecipheriv("aes-256-gcm", key, sealed.subarray(0, NONCE));
      decipher.setAAD(additional(header.id, index++, at === size));
      decipher.setAuthTag(sealed.subarray(length - TAG));
      piece(Buffer.concat([decipher.update(sealed.subarray(NONCE, length - TAG)), decipher.final()]).toString("utf8"));
    }
    if (!index) throw new Error("move_file_cut");
    return index;
  } finally {
    fs.closeSync(fd);
  }
}

export function removeMove(path: string): void {
  for (const file of [path, `${path}.tmp`]) fs.rmSync(file, { force: true });
}
