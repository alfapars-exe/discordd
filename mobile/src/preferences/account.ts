import { useState } from 'react';
import { updateProfile } from '../../../client/src/api/profile';
import { changeLanguage } from '../../../client/src/i18n';
import { useAuthStore } from '../../../client/src/stores/authStore';
import type { User } from '../../../client/src/types';
import { showApiError } from '../../../client/src/utils/apiError';

/** Choices kept on the account itself instead of among the synced preferences. */
export function useAccountChoice() {
  const [saving, setSaving] = useState(false);
  const save = async (change: Partial<Pick<User, 'language' | 'dm_privacy'>>) => {
    const id = useAuthStore.getState().user?.id;
    const isCurrent = () => useAuthStore.getState().user?.id === id;
    setSaving(true);
    const answer = await updateProfile(change, { expectedUserId: id, isCurrent });
    setSaving(false);
    if (!isCurrent()) return;
    if (!answer.success) {
      showApiError(answer, { fallbackKey: 'settings:profileSaveError' });
      return;
    }
    if (change.language) await changeLanguage(change.language);
    useAuthStore.getState().updateUser(change);
  };
  return { saving, save };
}
