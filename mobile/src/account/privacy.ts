// Without it no preference is read from or saved to the server.
import '../../../client/src/bootstrapPreferences';
import { usePreferencesStore } from '../../../client/src/stores/preferencesStore';

export type Privacy = {
  clipVoiceConsent?: boolean;
  profileAudience?: 'all_servers' | 'small_servers' | 'friends_only';
  shareProfileUpdates?: boolean;
  ignoredUsers?: Record<string, boolean>;
};

export const usePrivacy = () => usePreferencesStore((s) => (s.data.privacy ?? none) as Privacy);
const none = {};

/** Changes some of it; the rest, as it is right now, stays. */
export function setPrivacy(change: (now: Privacy) => Privacy) {
  const { get, set } = usePreferencesStore.getState();
  const now = get<Privacy>('privacy') ?? {};
  set({ privacy: { ...now, ...change(now) } });
}
