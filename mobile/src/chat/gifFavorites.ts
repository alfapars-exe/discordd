/**
 * Favourite GIFs in the account's preferences. The rules are those of
 * client/src/hooks/useGifFavorites.ts, which cannot run here: it loads web components.
 */
import type { GifResult } from '../../../client/src/api/gif';
import { usePreferencesStore } from '../../../client/src/stores/preferencesStore';
import { KLIPY } from './expressions';

const KEY = 'gif_favorites';
export const MOST = 50;

/** The list comes from the server; only Klipy's own addresses are ever asked for a picture. */
const usable = (gif: Partial<GifResult> | null): gif is GifResult =>
  !!gif &&
  typeof gif.id === 'string' &&
  gif.id.length > 0 &&
  gif.id.length <= 128 &&
  KLIPY.test(String(gif.url)) &&
  KLIPY.test(String(gif.preview_url));

export function useGifFavorites() {
  const raw = usePreferencesStore((s) => s.data[KEY]);
  const favorites = (Array.isArray(raw) ? raw : [])
    .filter(usable)
    .filter((gif, index, all) => all.findIndex((one) => one.id === gif.id) === index)
    .slice(0, MOST);
  const has = (id: string) => favorites.some((gif) => gif.id === id);
  return {
    favorites,
    has,
    /** False when there is no more room. */
    toggle: ({ id, title, url, preview_url, width, height }: GifResult): boolean => {
      const next = has(id)
        ? favorites.filter((gif) => gif.id !== id)
        : [
            { id, title: String(title ?? '').slice(0, 200), url, preview_url, width, height },
            ...favorites,
          ];
      if (next.length > MOST) return false;
      usePreferencesStore.getState().set({ [KEY]: next });
      return true;
    },
  };
}
