import { useCallback, useRef, useState } from 'react';
import { StackActions, useFocusEffect, useNavigation } from '@react-navigation/native';
import { useTranslation } from 'react-i18next';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { useDMStore } from '../../../client/src/stores/dmStore';
import { useToastStore } from '../../../client/src/stores/toastStore';
import { useUIStore } from '../../../client/src/stores/uiStore';
import type { APIResponse } from '../../../client/src/types';
import { showApiError } from '../../../client/src/utils/apiError';
import { useLoad } from '../inbox/useLoad';

/** Like useLoad, and asks again when the person comes back to the page. */
export function useFreshLoad<T>(load: () => Promise<APIResponse<T>>) {
  const loaded = useLoad(load);
  const { reload } = loaded;
  const seen = useRef(false);
  useFocusEffect(
    useCallback(() => {
      if (seen.current) void reload();
      seen.current = true;
    }, [reload]),
  );
  return loaded;
}

type Texts = {
  /** Already translated. */
  done?: string;
  /** As `namespace:key`. */
  failed?: string;
};

/** Runs one change at a time and says how it went; true when it worked. */
export function useChange() {
  const [busy, setBusy] = useState(false);
  const running = useRef(false);
  const run = useCallback(
    async <T>(change: () => Promise<APIResponse<T>>, { done, failed }: Texts = {}) => {
      // A confirmation can outlive the right to do it.
      if (running.current || !useAuthStore.getState().user?.is_platform_admin) return undefined;
      running.current = true;
      setBusy(true);
      const answer: APIResponse<T> = await change().catch(() => ({ success: false }));
      running.current = false;
      setBusy(false);
      if (!answer.success) showApiError(answer, { fallbackKey: failed });
      else if (done) useToastStore.getState().addToast('success', done);
      return answer.success ? answer : undefined;
    },
    [],
  );
  return { busy, run };
}

/** Opens another admin page over this one. */
export function useOpenAdmin() {
  const navigation = useNavigation();
  return (section: string, id?: string) =>
    navigation.dispatch(StackActions.push('Admin', { section, id }));
}

export function useWriteTo() {
  const { t } = useTranslation('phone');
  return async (userId: string, name: string) => {
    const channel = await useDMStore.getState().createOrGetChannel(userId);
    if (channel) useUIStore.getState().openTab(channel, 'dm', name);
    else useToastStore.getState().addToast('error', t('admin.dmFailed'));
  };
}
