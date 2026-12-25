/**
 * What a message may hold besides text. The patterns are those of
 * client/src/utils/messageParsers.tsx, which cannot run here: it draws web components.
 */
import {
  collectAtomsOutsideSpoilers,
  parseMarkdownLite,
  type MdNode,
} from '../../../client/src/utils/markdownLite';
import type { MemberWithRoles } from '../../../client/src/types';
import type { LocalMediaInput } from '../../../client/src/hooks/useLocalMediaAnalysis';
import {
  emojiAnimatedUrl,
  emojiStaticUrl,
  parseCustomEmojiToken,
} from '../../../client/src/utils/expressionTokens';
import {
  parseStickerToken,
  stickerAnimatedUrl,
  stickerStaticUrl,
} from '../../../client/src/utils/stickerTokens';

export const INVITE = /^https?:\/\/[^\s/]+\/invite\/([a-f0-9]{16})$/i;
export const KLIPY = /^https?:\/\/static\.klipy\.com\/[^\s]+$/;
export const URL_ATOM = /^https?:\/\//i;
const ATOM = /(<a?:[a-z0-9_]{2,32}:[a-f0-9]{16}>|<@&?[a-z0-9]+>|@\w+|https?:\/\/[^\s<|]+)/gi;
const EMOJI = /<a?:[a-z0-9_]{2,32}:[a-f0-9]{16}>/g;
const ONLY_EMOJI = /^(?:<a?:[a-z0-9_]{2,32}:[a-f0-9]{16}>\s*)+$/;

export const parse = (text: string): MdNode[] => parseMarkdownLite(text, ATOM);

/** A few custom emoji and nothing else are drawn large. */
export const isJumbo = (text: string) =>
  ONLY_EMOJI.test(text.trim()) && (text.match(EMOJI)?.length ?? 0) <= 27;

/** A message that is one GIF. */
export const gifOf = (text: string) => (KLIPY.test(text.trim()) ? text.trim() : null);
export const stickerOf = (text: string) => parseStickerToken(text.trim());

const atomsOf = (nodes: MdNode[]): string[] =>
  nodes.flatMap((node) => {
    if ('children' in node) return atomsOf(node.children);
    return node.type === 'atom' ? [node.value] : [];
  });

export const emojiPicture = ({ id, animated }: { id: string; animated: boolean }) =>
  animated
    ? { url: emojiAnimatedUrl(id), mimeType: 'image/gif' }
    : { url: emojiStaticUrl(id), mimeType: 'image/png' };

/** Pictures drawn as part of the text wait for the reader's media settings. */
export function picturesIn(text: string): LocalMediaInput[] {
  const gif = gifOf(text);
  if (gif) return [{ url: gif, mimeType: 'image/gif' }];
  const sticker = stickerOf(text);
  if (sticker) {
    const { id, animated } = sticker;
    return animated
      ? [{ url: stickerAnimatedUrl(id), mimeType: 'image/gif' }]
      : [{ url: stickerStaticUrl(id), mimeType: 'image/png' }];
  }
  const emoji = atomsOf(parse(text)).flatMap((atom) => parseCustomEmojiToken(atom) ?? []);
  return [...new Map(emoji.map(emojiPicture).map((one) => [one.url, one])).values()];
}

/** Links that get a card; never one behind a spoiler. */
export function previewLinks(text: string): string[] {
  const links = collectAtomsOutsideSpoilers(parse(text)).filter((atom) => URL_ATOM.test(atom));
  return [...new Set(links)].filter((url) => !INVITE.test(url) && !KLIPY.test(url)).slice(0, 5);
}

const highest = (member?: MemberWithRoles) =>
  member?.roles.length
    ? member.roles.reduce((top, role) => (role.position > top.position ? role : top))
    : undefined;

export const roleColor = (member?: MemberWithRoles) => highest(member)?.color || undefined;

export function roleType(member?: MemberWithRoles): 'admin' | 'mod' | null {
  const name = highest(member)?.name.toLowerCase() ?? '';
  if (name.includes('admin') || name.includes('owner')) return 'admin';
  return name.includes('mod') ? 'mod' : null;
}
