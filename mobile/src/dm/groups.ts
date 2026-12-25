import { StackActions, useNavigation } from '@react-navigation/native';
import i18n from '../../../client/src/i18n';
import { useGroupDMStore } from '../../../client/src/stores/groupDMStore';
import { toastError } from './dms';

export const useGroup = (id: string) =>
  useGroupDMStore((s) => s.groups.find((group) => group.id === id));

/** The store gives the name of a text, or what the server said. */
export const groupError = (error: string) =>
  i18n.exists(`common:${error}`)
    ? i18n.t(`common:${error}` as 'common:error')
    : i18n.t('common:somethingWentWrong');

/** The store has no single older page: this reads all there is. */
export async function readAllMessages(groupId: string): Promise<boolean> {
  useGroupDMStore.setState({ error: null });
  await useGroupDMStore.getState().searchMessages(groupId, '');
  return !useGroupDMStore.getState().error;
}

/** Goes to one message of a group, from its pins or from a search. */
export function useShowGroupMessage(channelId: string) {
  const navigation = useNavigation();
  return async (messageId: string) => {
    const { groups, fetchMessagesAround, setScrollTarget } = useGroupDMStore.getState();
    const group = groups.find(({ id }) => id === channelId);
    if (!group || !(await fetchMessagesAround(channelId, messageId))) return toastError();
    if (!navigation.isFocused()) return;
    setScrollTarget(channelId, messageId);
    navigation.dispatch(StackActions.popTo('GroupDm', { channelId, name: group.name }));
  };
}
