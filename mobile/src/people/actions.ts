import { useRef, useState } from 'react';
import type { APIResponse } from '../../../client/src/types';
import i18n from '../../../client/src/i18n';
import { useDMStore } from '../../../client/src/stores/dmStore';
import { useToastStore } from '../../../client/src/stores/toastStore';
import { useUIStore } from '../../../client/src/stores/uiStore';
import { classifyApiError } from '../../../client/src/utils/apiError';

export async function openDm(userId: string, name: string) {
  const channelId = await useDMStore.getState().createOrGetChannel(userId);
  if (channelId) useUIStore.getState().openTab(channelId, 'dm', name);
  else useToastStore.getState().addToast('error', i18n.t('common:dmOpenFailed'));
}

/** Says so when a store's action answers that it did not work. */
export async function tell(done: Promise<boolean>) {
  if (!(await done))
    useToastStore.getState().addToast('error', i18n.t('common:somethingWentWrong'));
}

/** Why a request failed, for showing inside a sheet: toasts are behind it. */
export function errorText(answer: APIResponse<unknown>): string {
  const { messageKey, values } = classifyApiError(answer);
  return i18n.t(messageKey as 'errors:unknown', values) as string;
}

/** Why a friend request was not sent. */
export function friendProblem(answer: APIResponse<unknown>): string {
  if (answer.status === 404) return i18n.t('phone:people.friendUnknown');
  if (answer.status === 409) return i18n.t('phone:people.friendAlready');
  if (answer.status === 403) return i18n.t('phone:people.friendRefused');
  return errorText(answer);
}

/** Runs one action at a time, so that a second tap does nothing. */
export function useBusy() {
  const running = useRef(false);
  const [busy, setBusy] = useState(false);
  const run = async (action: () => Promise<unknown>) => {
    if (running.current) return;
    running.current = true;
    setBusy(true);
    try {
      await action();
    } finally {
      running.current = false;
      setBusy(false);
    }
  };
  return { busy, run };
}
