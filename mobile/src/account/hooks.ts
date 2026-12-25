import { useCallback, useEffect, useRef, useState } from 'react';
import { useNavigation, usePreventRemove } from '@react-navigation/native';
import { useTranslation } from 'react-i18next';
import { getAuthGeneration } from '../../../client/src/api/client';
import { useConfirm } from '../../../client/src/hooks/useConfirm';
import { useAuthStore } from '../../../client/src/stores/authStore';
import type { APIResponse } from '../../../client/src/types';

/** The signed-in person, and whether this page and sign-in are still theirs. */
export function useOwner() {
  const id = useAuthStore((s) => s.user?.id ?? '');
  const [generation] = useState(getAuthGeneration);
  const alive = useRef(true);
  useEffect(() => {
    alive.current = true;
    return () => {
      alive.current = false;
    };
  }, []);
  const current = useCallback(
    () =>
      alive.current &&
      getAuthGeneration() === generation &&
      useAuthStore.getState().user?.id === id,
    [generation, id],
  );
  return { id, current };
}

/** One thing at a time: a second tap does nothing while the first is under way. */
export function useTask() {
  const pending = useRef(false);
  const [busy, setBusy] = useState(false);
  const run = useCallback(async (task: () => Promise<unknown>) => {
    if (pending.current) return;
    pending.current = true;
    setBusy(true);
    try {
      await task();
    } finally {
      pending.current = false;
      setBusy(false);
    }
  }, []);
  return [busy, run] as const;
}

/** Asks before the page is left with changes that were not saved. */
export function useDraft(changed: boolean) {
  const { t } = useTranslation('settings');
  const confirm = useConfirm();
  const navigation = useNavigation();
  usePreventRemove(changed, ({ data }) => {
    void confirm({
      title: t('workspace.unsavedTitle'),
      message: t('workspace.unsavedMessage'),
      confirmLabel: t('workspace.discard'),
      cancelLabel: t('workspace.keepEditing'),
      danger: true,
    }).then((leave) => leave && navigation.dispatch(data.action));
  });
}

type Load<T> = (owner: string, isCurrent: () => boolean) => Promise<APIResponse<T>>;

/** What the server says now; older data stays when asking again fails. `load` must not change. */
export function useLoad<T>(load: Load<T>) {
  const { id, current } = useOwner();
  const asked = useRef(0);
  const [data, setData] = useState<T>();
  const [loading, setLoading] = useState(true);
  const [failed, setFailed] = useState(false);
  const refresh = useCallback(async () => {
    const mine = ++asked.current;
    setLoading(true);
    const result = await load(id, current);
    if (!current() || mine !== asked.current) return;
    setLoading(false);
    setFailed(!result.success || !result.data);
    if (result.success && result.data) setData(result.data);
  }, [load, id, current]);
  useEffect(() => {
    void refresh();
  }, [refresh]);
  return { data, setData, loading, failed, refresh };
}

/** Ends the sign-in on this phone after the server has ended it. */
export const leave = (owner: string) =>
  useAuthStore.getState().logout({ localOnly: true, expectedUserId: owner });
