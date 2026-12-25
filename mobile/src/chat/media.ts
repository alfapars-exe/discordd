import { useState } from 'react';
import { getAuthGeneration } from '../../../client/src/api/client';
import { useChatContext, type ChatMessage } from '../../../client/src/hooks/useChatContext';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { useFriendStore } from '../../../client/src/stores/friendStore';
import { usePreferencesStore } from '../../../client/src/stores/preferencesStore';
import type { MediaAnalysis } from '../../../client/src/media/mediaClassifierContract';
import { collectExpressionMedia } from '../../../client/src/utils/expressionMedia';
import { emojiAnimatedUrl, emojiStaticUrl } from '../../../client/src/utils/expressionTokens';
import { getMessagePreviewUrls } from '../../../client/src/utils/messagePatterns';
import {
  automaticMediaMode,
  strictestMediaMode,
  type MediaPolicy,
  type MediaScope,
} from '../../../client/src/utils/mediaVisibility';
import { relationshipMediaScopes } from '../../../client/src/utils/relationshipMediaPolicy';
import { describe } from './Attachments';
import { useMediaAnalysis, type AnalysisStatus, type LocalMediaInput } from './classify';

type Privacy = { sensitiveMedia?: MediaPolicy; disturbingMedia?: MediaPolicy };

export const emojiPicture = ({ id, animated }: { id: string; animated: boolean }) =>
  animated
    ? { url: emojiAnimatedUrl(id), mimeType: 'image/gif' }
    : { url: emojiStaticUrl(id), mimeType: 'image/png' };

/** What the reader's settings say of these pictures; unclassified ones count as the worst. */
export function useAnalysedMode(scopes: MediaScope[], inputs: LocalMediaInput[], own = false) {
  const privacy = usePreferencesStore((s) => s.get<Privacy>('privacy'));
  const modeFor = (analysis?: MediaAnalysis) =>
    own
      ? 'show'
      : strictestMediaMode(scopes.map((scope) => automaticMediaMode(privacy, scope, analysis)));
  const { analysis, ...rest } = useMediaAnalysis(inputs, modeFor() !== 'show');
  return { mode: modeFor(analysis), ...rest };
}

/** Everything visual in a message. A link's card counts, so its message is never cleared. */
function picturesOf(message: ChatMessage, text: string): LocalMediaInput[] {
  return [
    ...(message.attachments ?? [])
      .map((file, index) => describe(message, file, index))
      .filter(({ type }) => /^(image|video)\//.test(type))
      .map(({ file, type, secret }) => ({
        url: file.file_url,
        mimeType: type,
        size: file.file_size,
        fileMeta: secret,
      })),
    ...collectExpressionMedia(text),
    ...getMessagePreviewUrls(text).map((url) => ({ url, mimeType: '' })),
  ];
}

function useAuthorScopes(authorId: string): MediaScope[] {
  const { mode } = useChatContext();
  const userId = useAuthStore((s) => s.user?.id);
  const { ownerId, authGeneration, friendsStatus, friends } = useFriendStore();
  return mode === 'dm'
    ? relationshipMediaScopes(authorId, userId, getAuthGeneration(), {
        ownerId,
        authGeneration,
        friendsStatus,
        friends,
      })
    : ['channels'];
}

export type MediaGate = {
  mode: 'show' | 'blur' | 'block';
  shown: boolean;
  reveal: () => void;
  status: AnalysisStatus;
  retry: () => void;
};

/** One decision for everything visual in a message; a tap counts for exactly this state of it. */
export function useMediaGate(message: ChatMessage, text: string): MediaGate {
  const userId = useAuthStore((s) => s.user?.id);
  const { mode, status, retry } = useAnalysedMode(
    useAuthorScopes(message.user_id),
    picturesOf(message, text),
    message.user_id === userId,
  );
  const policy = usePreferencesStore((s) => s.data.privacy);
  const state = [mode, status, userId, policy, message.id, message.content, message.edited_at];
  const [revealed, setRevealed] = useState<unknown[]>();
  const same = revealed?.every((part, index) => part === state[index]) ?? false;
  return {
    mode,
    status,
    retry,
    shown: mode === 'show' || (mode === 'blur' && same),
    reveal: () => setRevealed(state),
  };
}
