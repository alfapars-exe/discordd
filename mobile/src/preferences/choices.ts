import { usePreferencesStore } from '../../../client/src/stores/preferencesStore';

/** One group of the account's synced choices, and how to change single ones of them. */
export function useChoices<T extends object>(
  group: 'privacy' | 'notifications' | 'email_preferences',
) {
  const chosen = usePreferencesStore((s) => s.data[group]) as Partial<T> | undefined;
  const change = (patch: Partial<T>) => usePreferencesStore.getState().set({ [group]: patch });
  return [chosen ?? ({} as Partial<T>), change] as const;
}
