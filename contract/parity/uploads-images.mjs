// Image builders and probes for the upload parity scenarios: tiny PNG and
// GIF encoders (so the scripts need no image library) and a reader that
// reports what a stored file is (format, size, frames, delays, loop count)
// without its bytes, which Go and Rust encode differently.
import { crc32, deflateSync } from "node:zlib";

const be32 = (n) => { const b = Buffer.alloc(4); b.writeUInt32BE(n >>> 0); return b; };
const chunk = (type, data) => Buffer.concat([be32(data.length), Buffer.from(type), data, be32(crc32(Buffer.concat([Buffer.from(type), data])))]);

// An RGBA PNG; px(x, y) returns [r, g, b, a].
export function png(w, h, px = () => [200, 40, 40, 255]) {
  const raw = Buffer.alloc(h * (1 + w * 4));
  for (let y = 0; y < h; y++) {
    raw[y * (1 + w * 4)] = 0;
    for (let x = 0; x < w; x++) raw.set(px(x, y), y * (1 + w * 4) + 1 + x * 4);
  }
  const ihdr = Buffer.concat([be32(w), be32(h), Buffer.from([8, 6, 0, 0, 0])]);
  return Buffer.concat([Buffer.from("89504e470d0a1a0a", "hex"), chunk("IHDR", ihdr), chunk("IDAT", deflateSync(raw)), chunk("IEND", Buffer.alloc(0))]);
}

// Only the signature and IHDR: enough for a size check, nothing to decode.
export function pngHeader(w, h) {
  return Buffer.concat([Buffer.from("89504e470d0a1a0a", "hex"), chunk("IHDR", Buffer.concat([be32(w), be32(h), Buffer.from([8, 6, 0, 0, 0])]))]);
}

// LZW with minimum code size 2 that never grows its table past 3-bit codes:
// a clear code before every pair of literals.
function lzw(indices) {
  const codes = [];
  for (let i = 0; i < indices.length; i += 2) {
    codes.push(4, indices[i]);
    if (i + 1 < indices.length) codes.push(indices[i + 1]);
  }
  codes.push(5);
  const out = [];
  let acc = 0, bits = 0;
  for (const c of codes) {
    acc |= c << bits; bits += 3;
    while (bits >= 8) { out.push(acc & 255); acc >>= 8; bits -= 8; }
  }
  if (bits > 0) out.push(acc & 255);
  const blocks = [];
  for (let i = 0; i < out.length; i += 255) { const s = out.slice(i, i + 255); blocks.push(s.length, ...s); }
  return Buffer.from([2, ...blocks, 0]);
}

// A GIF89a with a 4-colour global table (black, red, green, transparent
// white at index 3). frames: [{ x, y, w, h, delay, disposal, index(x, y) }].
export function gif(sw, sh, frames, loop = 0) {
  const parts = [Buffer.from("GIF89a"), Buffer.from([sw & 255, sw >> 8, sh & 255, sh >> 8, 0x81, 0, 0]),
    Buffer.from([0, 0, 0, 255, 0, 0, 0, 255, 0, 255, 255, 255])];
  if (loop !== null) parts.push(Buffer.from("21ff0b", "hex"), Buffer.from("NETSCAPE2.0"), Buffer.from([3, 1, loop & 255, loop >> 8, 0]));
  for (const f of frames) {
    parts.push(Buffer.from([0x21, 0xf9, 4, ((f.disposal ?? 1) << 2) | 1, f.delay & 255, f.delay >> 8, 3, 0]));
    parts.push(Buffer.from([0x2c, f.x & 255, f.x >> 8, f.y & 255, f.y >> 8, f.w & 255, f.w >> 8, f.h & 255, f.h >> 8, 0]));
    const idx = [];
    for (let y = 0; y < f.h; y++) for (let x = 0; x < f.w; x++) idx.push(f.index(x, y));
    parts.push(lzw(idx));
  }
  parts.push(Buffer.from([0x3b]));
  return Buffer.concat(parts);
}

// What a stored image is: format, size, and for GIFs the frame count,
// delays and loop count.
export function probe(buf) {
  if (!buf || buf.length === 0) return null;
  if (buf.subarray(0, 8).equals(Buffer.from("89504e470d0a1a0a", "hex"))) return { format: "png", w: buf.readUInt32BE(16), h: buf.readUInt32BE(20) };
  if (buf[0] === 0xff && buf[1] === 0xd8) {
    for (let i = 2; i < buf.length - 8;) {
      if (buf[i] !== 0xff) { i++; continue; }
      const m = buf[i + 1];
      if (m >= 0xc0 && m <= 0xc3) return { format: "jpeg", w: buf.readUInt16BE(i + 7), h: buf.readUInt16BE(i + 5) };
      i += 2 + buf.readUInt16BE(i + 2);
    }
    return { format: "jpeg" };
  }
  if (buf.subarray(0, 4).toString("latin1") === "GIF8") {
    const r = { format: "gif", w: buf.readUInt16LE(6), h: buf.readUInt16LE(8), frames: 0, delays: [], loop: -1, sizes: [] };
    let p = 13;
    if (buf[10] & 0x80) p += 3 * (1 << ((buf[10] & 7) + 1));
    const skip = () => { while (buf[p] !== 0) p += buf[p] + 1; p++; };
    while (p < buf.length) {
      const c = buf[p++];
      if (c === 0x3b) break;
      if (c === 0x21) {
        const label = buf[p++];
        if (label === 0xf9) { r.delays.push(buf.readUInt16LE(p + 2)); p += 6; continue; }
        if (label === 0xff && buf.subarray(p + 1, p + 12).toString("latin1") === "NETSCAPE2.0") { r.loop = buf.readUInt16LE(p + 14); }
        p += label === 0xff ? buf[p] + 1 : 0;
        skip();
        continue;
      }
      if (c === 0x2c) {
        r.frames++;
        r.sizes.push(`${buf.readUInt16LE(p + 4)}x${buf.readUInt16LE(p + 6)}`);
        const packed = buf[p + 8];
        p += 9;
        if (packed & 0x80) p += 3 * (1 << ((packed & 7) + 1));
        p++;
        skip();
        continue;
      }
      return { ...r, broken: c };
    }
    return r;
  }
  return { format: "other", head: buf.subarray(0, 8).toString("hex") };
}
