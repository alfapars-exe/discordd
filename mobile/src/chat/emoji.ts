import data from '@emoji-mart/data';
import type { EmojiCatalogServer } from '../../../client/src/hooks/useEmojiCatalog';
import type { ServerEmoji } from '../../../client/src/types/expression';

type Known = { id: string; name: string; keywords: string[]; skins: { native: string }[] };
type Data = {
  categories: { id: string; emojis: string[] }[];
  emojis: Record<string, Known>;
};
const { categories, emojis } = data as unknown as Data;

export type Cell =
  | { key: string; name: string; native: string; skins: string[] }
  | { key: string; name: string; custom: ServerEmoji };
export type Line = { key: string; title: string } | { key: string; cells: Cell[] };

const cell = ({ id, name, skins }: Known): Cell => ({
  key: id,
  name,
  native: skins[0]!.native,
  skins: skins.map((skin) => skin.native),
});
const own = (custom: ServerEmoji): Cell => ({
  key: custom.id,
  name: `:${custom.name}:`,
  custom,
});

/** Titles and rows of `columns` emoji, for a list that only draws what is seen. */
export function linesOf(
  servers: EmojiCatalogServer[],
  query: string,
  columns: number,
  categoryName: (id: string) => string,
): Line[] {
  const wanted = query.trim().toLowerCase().replace(/^:|:$/g, '');
  const groups = [
    ...servers.map((server) => ({
      key: server.id,
      title: server.name,
      cells: server.emojis.filter((one) => one.name.includes(wanted)).map(own),
    })),
    ...categories.map(({ id, emojis: ids }) => ({
      key: id,
      title: categoryName(id),
      cells: ids
        .map((one) => emojis[one]!)
        .filter(
          (one) =>
            !wanted ||
            one.id.includes(wanted) ||
            one.name.toLowerCase().includes(wanted) ||
            one.keywords.some((word) => word.startsWith(wanted)),
        )
        .map(cell),
    })),
  ];
  return groups.flatMap(({ key, title, cells }) => {
    if (!cells.length) return [];
    const lines: Line[] = [{ key, title }];
    for (let at = 0; at < cells.length; at += columns)
      lines.push({ key: `${key}-${at}`, cells: cells.slice(at, at + columns) });
    return lines;
  });
}
