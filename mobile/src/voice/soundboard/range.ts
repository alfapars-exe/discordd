/** What is kept of a file, in milliseconds. */
export type Range = { start: number; end: number };

/** The shortest piece the handles leave, as on the web. */
const GAP = 200;
const between = (value: number, min: number, max: number) => Math.min(max, Math.max(min, value));

/** Moves one end; the other follows when the piece would get too short or too long. */
export function moveEnd(
  range: Range,
  edge: keyof Range,
  at: number,
  { total, max }: { total: number; max: number },
): Range {
  const gap = Math.min(GAP, total);
  if (edge === 'start') {
    const start = between(at, 0, total - gap);
    return { start, end: between(range.end, start + gap, Math.min(total, start + max)) };
  }
  const end = between(at, gap, total);
  return { start: between(range.start, Math.max(0, end - max), end - gap), end };
}
