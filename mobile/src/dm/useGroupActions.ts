import { useTranslation } from 'react-i18next';
import { useGroupDMStore } from '../../../client/src/stores/groupDMStore';
import type { GroupDM } from '../../../client/src/types/groupDM';
import { tell } from '../people/actions';
import type { MenuItem } from '../ui/Menu';

/** What can be done with a group from the list as well as from its page of details. */
export function useGroupActions(group: GroupDM | undefined): MenuItem[] {
  const { t } = useTranslation('dm');
  if (!group) return [];
  const { markRead, setMuted } = useGroupDMStore.getState();
  return [
    {
      title: t('markAsRead'),
      icon: 'check',
      disabled: group.unread_count === 0,
      onPress: () => void markRead(group.id),
      testID: 'group-read',
    },
    {
      title: t(group.is_muted ? 'unmuteDM' : 'muteDM'),
      icon: group.is_muted ? 'bell' : 'speakerMuted',
      onPress: () => void tell(setMuted(group.id, !group.is_muted)),
      testID: 'group-mute',
    },
  ];
}
