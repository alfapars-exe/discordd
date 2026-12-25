import { useAuthStore } from '../../../client/src/stores/authStore';
import { useDMStore } from '../../../client/src/stores/dmStore';
import { usePresenceStore } from '../../../client/src/stores/presenceStore';
import { useToastStore } from '../../../client/src/stores/toastStore';
import { useUIStore } from '../../../client/src/stores/uiStore';
import type { DMChannelWithUser } from '../../../client/src/types';
import i18n from '../../../client/src/i18n';
import { memberName } from '../people/names';

export const dmById = (id: string) => useDMStore.getState().channels.find((dm) => dm.id === id);
export const useDm = (id: string) => useDMStore((s) => s.channels.find((dm) => dm.id === id));

/** Whether this is the conversation with oneself, for notes. */
export const isNotes = (dm: DMChannelWithUser | undefined, me: string | undefined) =>
  !!dm && dm.other_user.id === me;

export const dmName = (dm: DMChannelWithUser) =>
  isNotes(dm, useAuthStore.getState().user?.id) ? i18n.t('dm:myNotes') : memberName(dm.other_user);

/** Someone's status is told only to those they talk to. */
export function useStatus(dm: DMChannelWithUser) {
  const live = usePresenceStore((s) => s.statusByUserId[dm.other_user.id]);
  return dm.status === 'accepted' ? live ?? dm.other_user.status : undefined;
}

export const openDmPage = (dm: DMChannelWithUser) =>
  useUIStore.getState().openTab(dm.id, 'dm', dmName(dm));

export const toastError = (text = i18n.t('common:somethingWentWrong')) =>
  useToastStore.getState().addToast('error', text);

/** The store says when one of these worked, but not when it did not. */
export async function changeDm(
  id: string,
  action: Promise<void>,
  worked: (dm: DMChannelWithUser | undefined) => boolean,
) {
  await action;
  if (!worked(dmById(id))) toastError();
}
