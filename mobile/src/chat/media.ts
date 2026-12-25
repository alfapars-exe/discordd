import { useState } from 'react';
import { getAuthGeneration } from '../../../client/src/api/client';
import { useChatContext, type ChatMessage } from '../../../client/src/hooks/useChatContext';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { useFriendStore } from '../../../client/src/stores/friendStore';
import { usePreferencesStore } from '../../../client/src/stores/preferencesStore';
import {
  strictestMediaMode,
  unknownMediaMode,
  type MediaPolicy,
  type MediaScope,
} from '../../../client/src/utils/mediaVisibility';
import { relationshipMediaScopes } from '../../../client/src/utils/relationshipMediaPolicy';

type Privacy = { sensitiveMedia?: MediaPolicy; disturbingMedia?: MediaPolicy };

/** Nothing looks at pictures on the phone, so all count as unclassified. */
export function useUnclassifiedMode(scopes: MediaScope[]) {
  const privacy = usePreferencesStore((s) => s.get<Privacy>('privacy'));
  return strictestMediaMode(scopes.map((scope) => unknownMediaMode(privacy, scope)));
}

export function useMediaMode(authorId: string) {
  const { mode } = useChatContext();
  const userId = useAuthStore((s) => s.user?.id);
  const { ownerId, authGeneration, friendsStatus, friends } = useFriendStore();
  const unclassified = useUnclassifiedMode(
    mode === 'dm'
      ? relationshipMediaScopes(authorId, userId, getAuthGeneration(), {
          ownerId,
          authGeneration,
          friendsStatus,
          friends,
        })
      : ['channels'],
  );
  return authorId === userId ? 'show' : unclassified;
}

export type MediaGate = { mode: 'show' | 'blur' | 'block'; shown: boolean; reveal: () => void };

/** One decision for everything visual in a message; a tap counts for exactly this state of it. */
export function useMediaGate(message: ChatMessage): MediaGate {
  const mode = useMediaMode(message.user_id);
  const userId = useAuthStore((s) => s.user?.id);
  const policy = usePreferencesStore((s) => s.data.privacy);
  const state = [mode, userId, policy, message.id, message.content, message.edited_at];
  const [revealed, setRevealed] = useState<unknown[]>();
  const same = revealed?.every((part, index) => part === state[index]) ?? false;
  return {
    mode,
    shown: mode === 'show' || (mode === 'blur' && same),
    reveal: () => setRevealed(state),
  };
}
