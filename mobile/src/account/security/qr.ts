/* eslint-disable no-bitwise -- a QR code is made of bits */

/** For versions 1 to 9 at the lowest error correction: check bytes and data bytes of a block, and the blocks. */
const versions = [
  [7, 19, 1],
  [10, 34, 1],
  [15, 55, 1],
  [20, 80, 1],
  [26, 108, 1],
  [18, 68, 2],
  [20, 78, 2],
  [24, 97, 2],
  [30, 116, 2],
] as const;

// Powers of two in the field of the code, and back.
const power: number[] = [];
const log: number[] = [];
for (let i = 0, value = 1; i < 255; i++) {
  power[i] = value;
  log[value] = i;
  value = (value << 1) ^ (value > 127 ? 0x11d : 0);
}
const times = (a: number, b: number) => (a && b ? power[(log[a]! + log[b]!) % 255]! : 0);

/** The Reed-Solomon check bytes of a block. */
function checkBytes(data: number[], count: number) {
  let divisor = [1];
  for (let i = 0; i < count; i++) {
    divisor = [...divisor, 0].map((value, at) => value ^ times(divisor[at - 1] ?? 0, power[i]!));
  }
  const rest = [...data, ...Array<number>(count).fill(0)];
  data.forEach((_, at) => {
    const factor = rest[at]!;
    divisor.forEach((value, i) => {
      rest[at + i]! ^= times(value, factor);
    });
  });
  return rest.slice(data.length);
}

/** The value followed by its own check bits. */
function withCheck(value: number, divisor: number, bits: number) {
  let rest = value << bits;
  for (let at = 31 - Math.clz32(rest); at >= bits; at = 31 - Math.clz32(rest)) {
    rest ^= divisor << (at - bits);
  }
  return (value << bits) | rest;
}

/** Rows of a QR code, true where it is dark; nothing for a text over 230 bytes. */
export function qrCode(text: string): boolean[][] | undefined {
  const bytes = [...new TextEncoder().encode(text)];
  const index = versions.findIndex(([, size, count]) => bytes.length + 2 <= size * count);
  if (index < 0) return undefined;
  const [checks, blockSize, blocks] = versions[index]!;
  const version = index + 1;

  // "Bytes follow" (4), how many, the bytes, and zeros to end on a whole byte.
  const nibbles = [4, ...[bytes.length, ...bytes].flatMap((byte) => [byte >> 4, byte & 15]), 0];
  const data = Array.from({ length: blockSize * blocks }, (_, i) =>
    i < bytes.length + 2
      ? (nibbles[i * 2]! << 4) | nibbles[i * 2 + 1]!
      : (i - bytes.length) % 2
      ? 0x11
      : 0xec,
  );
  const parts = Array.from({ length: blocks }, (_, i) =>
    data.slice(i * blockSize, (i + 1) * blockSize),
  );
  const weave = (rows: number[][]) => rows[0]!.flatMap((_, at) => rows.map((row) => row[at]!));
  const words = [...weave(parts), ...weave(parts.map((part) => checkBytes(part, checks)))];

  const size = 17 + version * 4;
  const rows = Array.from({ length: size }, () => Array<boolean | undefined>(size).fill(undefined));
  const set = (x: number, y: number, dark: boolean) => {
    if (x >= 0 && y >= 0 && x < size && y < size) rows[y]![x] = dark;
  };
  const isFree = (x: number, y: number) => rows[y]![x] === undefined;
  /** Square rings around a point, the light ones given. */
  const rings = (x: number, y: number, radius: number, light: number[]) => {
    for (let dy = -radius; dy <= radius; dy++)
      for (let dx = -radius; dx <= radius; dx++)
        set(x + dx, y + dy, !light.includes(Math.max(Math.abs(dx), Math.abs(dy))));
  };

  for (let i = 0; i < size; i++) {
    set(6, i, i % 2 === 0);
    set(i, 6, i % 2 === 0);
  }
  rings(3, 3, 4, [2, 4]);
  rings(size - 4, 3, 4, [2, 4]);
  rings(3, size - 4, 4, [2, 4]);
  const last = size - 7;
  const middles = version < 2 ? [] : version < 7 ? [6, last] : [6, (6 + last) / 2, last];
  for (const y of middles)
    for (const x of middles) {
      const inCorner = (x === 6 && y === 6) || (x === 6 && y === last) || (x === last && y === 6);
      if (!inCorner) rings(x, y, 2, [1]);
    }

  // The lowest error correction (1) with the pattern used below (0).
  const format = withCheck(1 << 3, 0x537, 10) ^ 0x5412;
  for (let i = 0; i < 15; i++) {
    const dark = ((format >> i) & 1) === 1;
    if (i < 8) set(8, i < 6 ? i : i + 1, dark);
    else set(i === 8 ? 7 : 14 - i, 8, dark);
    if (i < 8) set(size - 1 - i, 8, dark);
    else set(8, size - 15 + i, dark);
  }
  set(8, size - 8, true);
  if (version > 6) {
    const bits = withCheck(version, 0x1f25, 12);
    for (let i = 0; i < 18; i++) {
      const dark = ((bits >> i) & 1) === 1;
      const along = size - 11 + (i % 3);
      const across = Math.floor(i / 3);
      set(along, across, dark);
      set(across, along, dark);
    }
  }

  // Two columns at a time from the right, up and down in turn; the sixth is taken.
  let at = 0;
  let up = true;
  for (let right = size - 1; right > 0; right -= right === 8 ? 3 : 2) {
    for (let step = 0; step < size; step++) {
      const y = up ? size - 1 - step : step;
      for (const x of [right, right - 1]) {
        if (!isFree(x, y)) continue;
        const bit = ((words[at >> 3] ?? 0) >> (7 - (at & 7))) & 1;
        // A key looks random already, so one of the eight patterns is enough.
        set(x, y, (bit === 1) !== ((x + y) % 2 === 0));
        at++;
      }
    }
    up = !up;
  }
  return rows as boolean[][];
}
