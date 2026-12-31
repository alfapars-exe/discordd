import { useAuthStore } from '../../../client/src/stores/authStore';
import { toReactionKey } from '../../../client/src/utils/expressionTokens';

type Used = [key: string, times: number];
const MAX = 40;

const place = () => `chat.frequentEmoji.${useAuthStore.getState().user?.id}`;

/** The latest one first. */
function read(): Used[] {
  try {
    const kept: unknown = JSON.parse(localStorage.getItem(place()) ?? '[]');
    return Array.isArray(kept) ? kept : [];
  } catch {
    return [];
  }
}

/** Counts a use, on this phone and for this account only. */
export function countEmoji(value: string) {
  const key = toReactionKey(value);
  const used = read();
  const times = used.find(([one]) => one === key)?.[1] ?? 0;
  const next = [[key, times + 1], ...used.filter(([one]) => one !== key)].slice(0, MAX);
  localStorage.setItem(place(), JSON.stringify(next));
}

/** Reaction keys, the most used first. */
export const frequentEmoji = () =>
  read()
    .sort((a, b) => b[1] - a[1])
    .map(([key]) => key);
