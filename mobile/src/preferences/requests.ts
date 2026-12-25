import { useEffect, useRef, useState } from 'react';
import { useNavigation, usePreventRemove } from '@react-navigation/native';
import { useTranslation } from 'react-i18next';
import { getAuthGeneration } from '../../../client/src/api/client';
import { useConfirm } from '../../../client/src/hooks/useConfirm';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { useToastStore } from '../../../client/src/stores/toastStore';

/** The requests of one page: one at a time, and only for the account that opened the page. */
export function useRequests() {
  const [owner] = useState(() => ({
    id: useAuthStore.getState().user?.id,
    generation: getAuthGeneration(),
  }));
  const open = useRef(false);
  const running = useRef(false);
  const [busy, setBusy] = useState(false);
  const [problem, showProblem] = useState('');
  const [notice, showNotice] = useState('');
  useEffect(() => {
    open.current = true;
    return () => {
      open.current = false;
    };
  }, []);

  const isCurrent = () =>
    open.current &&
    !!owner.id &&
    getAuthGeneration() === owner.generation &&
    useAuthStore.getState().user?.id === owner.id;

  // Also as a toast: the button may be far below the place where the page says it.
  const setProblem = (text: string) => {
    showProblem(text);
    useToastStore.getState().addToast('error', text);
  };
  const setNotice = (text: string) => {
    showNotice(text);
    useToastStore.getState().addToast('success', text);
  };

  /** `work` throws when it failed; `failure` is then shown. */
  const run = async (failure: string, work: () => Promise<void>) => {
    if (running.current || !isCurrent()) return;
    running.current = true;
    setBusy(true);
    showProblem('');
    showNotice('');
    try {
      await work();
    } catch {
      if (isCurrent()) setProblem(failure);
    } finally {
      running.current = false;
      if (isCurrent()) setBusy(false);
    }
  };
  return { busy, problem, setProblem, notice, setNotice, isCurrent, run };
}

/**
 * Asks before the page is left with something on it that would be lost.
 * `goBack` leads from a part of the page to the part before it.
 */
export function useUnsaved(unsaved: boolean, goBack?: () => void) {
  const { t } = useTranslation('settings');
  const navigation = useNavigation();
  const confirm = useConfirm();
  usePreventRemove(unsaved || !!goBack, async ({ data }) => {
    const leave =
      !unsaved ||
      (await confirm({
        title: t('workspace.unsavedTitle'),
        message: t('workspace.unsavedMessage'),
        confirmLabel: t('workspace.discard'),
        danger: true,
      }));
    if (!leave) return;
    if (goBack && ['GO_BACK', 'POP'].includes(data.action.type)) goBack();
    else navigation.dispatch(data.action);
  });
}
