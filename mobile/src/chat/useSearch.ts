import { useEffect, useRef, useState } from 'react';
import { searchMessages } from '../../../client/src/api/search';
import type { CachedDecryptedMessage } from '../../../client/src/crypto/types';
import { useMessageStore } from '../../../client/src/stores/messageStore';
import { vault } from '../client/crypto/vault';

export const PAGE = 25;

export type Hit = {
  id: string;
  channel_id: string;
  user_id: string;
  content: string | null;
  created_at: string;
};
type Found = { messages: Hit[]; total_count: number };

/** What this phone has already read of a channel, newest first. */
function readHere(channelId: string): Hit[] {
  return vault<[string, CachedDecryptedMessage][]>('entries', { store: 'messages', prefix: '' })
    .map(([, message]) => message)
    .filter((message) => message.dmChannelId === null && message.channelId === channelId)
    .sort((a, b) => b.timestamp - a.timestamp)
    .map((message) => ({
      id: message.messageId,
      channel_id: message.channelId,
      user_id: message.senderUserId ?? '',
      content: message.content,
      created_at: new Date(message.timestamp).toISOString(),
    }));
}

/**
 * Searches a channel. The server cannot read encrypted messages and is not told
 * what is looked for there: those are searched on this phone.
 */
export function useSearch(serverId: string, channelId: string, encrypted: boolean) {
  const [query, setQuery] = useState('');
  const [page, setPage] = useState(0);
  const [found, setFound] = useState<Found>();
  const [searching, setSearching] = useState(false);
  const [failed, setFailed] = useState(false);
  const [attempt, setAttempt] = useState(0);
  const own = useRef<Hit[]>(undefined);

  useEffect(() => {
    const wanted = query.trim();
    setFailed(false);
    setSearching(!!wanted);
    if (!wanted) {
      setFound(undefined);
      return undefined;
    }
    let current = true;
    const search = async () => {
      const offset = page * PAGE;
      if (encrypted) {
        own.current ??= readHere(channelId);
        const word = wanted.toLowerCase();
        const hits = own.current.filter((hit) => hit.content?.toLowerCase().includes(word));
        return { messages: hits.slice(offset, offset + PAGE), total_count: hits.length };
      }
      const answer = await searchMessages(serverId, wanted, channelId, PAGE, offset);
      return answer.success ? answer.data : undefined;
    };
    const timer = setTimeout(async () => {
      const answer = await search().catch(() => undefined);
      if (!current) return;
      setSearching(false);
      setFound(answer);
      setFailed(!answer);
    }, 300);
    return () => {
      current = false;
      clearTimeout(timer);
    };
  }, [query, page, attempt, encrypted, serverId, channelId]);

  const drop = (id: string) => {
    own.current = own.current?.filter((hit) => hit.id !== id);
    setFound((now) =>
      now?.messages.some((hit) => hit.id === id)
        ? {
            messages: now.messages.filter((hit) => hit.id !== id),
            total_count: now.total_count - 1,
          }
        : now,
    );
  };
  // Results are a snapshot; what is deleted meanwhile leaves it.
  useEffect(
    () =>
      useMessageStore.subscribe((now, before) => {
        if (now.lastDeleted && now.lastDeleted !== before.lastDeleted) drop(now.lastDeleted.id);
      }),
    [],
  );

  return {
    query,
    setQuery: (value: string) => {
      setQuery(value);
      setPage(0);
    },
    page,
    setPage,
    found,
    searching,
    failed,
    retry: () => setAttempt(attempt + 1),
    drop,
  };
}
