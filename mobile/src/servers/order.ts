/** How long something can be silent, with its text in `servers` and `channels`. */
export const mutes = [
  ['1h', 'mute1Hour'],
  ['8h', 'mute8Hours'],
  ['7d', 'mute1Week'],
  ['forever', 'muteForever'],
] as const;

/** The list with one entry a step further, or null at its end. */
export function neighbour(ids: string[], id: string, step: 1 | -1): string[] | null {
  const from = ids.indexOf(id);
  const other = ids[from + step];
  if (from < 0 || other === undefined) return null;
  const next = [...ids];
  next[from] = other;
  next[from + step] = id;
  return next;
}
