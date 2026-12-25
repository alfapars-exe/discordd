/** What a message may hold besides text. Draws nothing, so the phone app uses it too. */
import type { MemberWithRoles } from "../types";
import { collectAtomsOutsideSpoilers, parseMarkdownLite } from "./markdownLite";

/** Server invite link pattern. Captures the 16-hex invite code. */
export const INVITE_REGEX = /^https?:\/\/[^\s/]+\/invite\/([a-f0-9]{16})$/i;

/** Klipy GIF embed pattern — message body that is solely a Klipy URL. */
export const KLIPY_REGEX = /^https?:\/\/static\.klipy\.com\/[^\s]+$/;

/**
 * Captures four token kinds: custom emoji tokens <:name:id> / <a:name:id>
 * (first, so a token is never mistaken for anything else), <@id>/<@&id>
 * structured mentions, @word legacy mentions, and bare URLs. Used as the
 * markdown-lite atom pattern: every match is an opaque leaf that delimiter
 * parsing never looks inside. URLs stop at `|` so `||https://x||` keeps
 * its closing spoiler marker (and the link stays hidden + unpreviewed).
 *
 * Character class [a-z0-9] (not just hex) covers both UUID-style IDs
 * AND legacy seed role IDs from earlier database migrations. Without
 * this, role mentions seeded from an older Mqvi snapshot would render
 * as raw `<@&abc-123>` text instead of as a styled mention chip.
 */
export const TOKEN_REGEX =
  /(<a?:[a-z0-9_]{2,32}:[a-f0-9]{16}>|<@&?[a-z0-9]+>|@\w+|https?:\/\/[^\s<|]+)/gi;

/** Whole message made only of custom emoji tokens (+ whitespace) → jumbo. */
const JUMBO_ONLY = /^(?:<a?:[a-z0-9_]{2,32}:[a-f0-9]{16}>\s*)+$/;
const JUMBO_MAX_TOKENS = 27;
export const URL_ATOM = /^https?:\/\//i;

/** Highest-position role's *type*: "admin" | "mod" | null (used for avatar badge). */
export function getRoleType(member: MemberWithRoles | undefined): "admin" | "mod" | null {
  if (!member || member.roles.length === 0) return null;
  const highest = member.roles.reduce((h, r) => (r.position > h.position ? r : h), member.roles[0]);
  const name = highest.name.toLowerCase();
  if (name.includes("admin") || name.includes("owner")) return "admin";
  if (name.includes("mod")) return "mod";
  return null;
}

/** Highest-position role's color (used to tint the username). */
export function getHighestRoleColor(member: MemberWithRoles | undefined): string | undefined {
  if (!member || member.roles.length === 0) return undefined;
  const highest = member.roles.reduce((h, r) => (r.position > h.position ? r : h), member.roles[0]);
  return highest.color || undefined;
}

export function isJumboEmojiMessage(trimmed: string): boolean {
  if (!JUMBO_ONLY.test(trimmed)) return false;
  let count = 0;
  for (const ch of trimmed) if (ch === "<") count++;
  return count <= JUMBO_MAX_TOKENS;
}

/**
 * Extract URLs eligible for link-preview cards.
 * Excludes invite + Klipy URLs (those have their own renderers) and every
 * URL inside code or a spoiler (a preview card would reveal a hidden link).
 * Caps at 5 to keep message height bounded.
 */
export function getMessagePreviewUrls(text: string | null | undefined): string[] {
  if (!text) return [];
  const atoms = collectAtomsOutsideSpoilers(parseMarkdownLite(text, TOKEN_REGEX));
  const urls = atoms.filter((a) => URL_ATOM.test(a));
  if (urls.length === 0) return [];
  const unique = [...new Set(urls)];
  return unique.filter((u) => !INVITE_REGEX.test(u) && !KLIPY_REGEX.test(u)).slice(0, 5);
}
