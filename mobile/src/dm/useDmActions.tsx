import { useState, type ReactNode } from 'react';
import { useNavigation } from '@react-navigation/native';
import { useTranslation } from 'react-i18next';
import { useConfirm } from '../../../client/src/hooks/useConfirm';
import { useBlockStore } from '../../../client/src/stores/blockStore';
import { useDeveloperSettingsStore } from '../../../client/src/stores/developerSettingsStore';
import { useDMStore } from '../../../client/src/stores/dmStore';
import { useFriendStore } from '../../../client/src/stores/friendStore';
import { useToastStore } from '../../../client/src/stores/toastStore';
import { useUIStore } from '../../../client/src/stores/uiStore';
import type { DMChannelWithUser } from '../../../client/src/types';
import { copyToClipboard } from '../../../client/src/utils/constants';
import { tell } from '../people/actions';
import { memberName } from '../people/names';
import { ReportSheet } from '../people/ReportSheet';
import { Menu, type MenuItem } from '../ui/Menu';
import { changeDm, dmById, toastError } from './dms';

type Actions = { items: (MenuItem | false | undefined)[]; sheets: ReactNode };

const DURATIONS = [
  ['1h', 'mute1Hour'],
  ['8h', 'mute8Hours'],
  ['7d', 'mute1Week'],
  ['forever', 'muteForever'],
] as const;

/** What can be done with a direct conversation, for its menu and for its page of details. */
export function useDmActions(dm: DMChannelWithUser | undefined): Actions {
  const { t } = useTranslation('dm');
  const navigation = useNavigation();
  const confirm = useConfirm();
  const [open, setOpen] = useState<'mute' | 'report'>();
  const { friends, incoming, outgoing } = useFriendStore();
  const blocked = useBlockStore((s) => !!dm && s.blockedUserIds.includes(dm.other_user.id));
  const unread = useDMStore((s) => (dm && s.dmUnreadCounts[dm.id]) ?? 0);
  const developer = useDeveloperSettingsStore((s) => s.developerMode);
  if (!dm) return { items: [], sheets: null };

  const { id, other_user: person } = dm;
  const name = memberName(person);
  const store = useDMStore.getState();
  const friend = useFriendStore.getState();
  const theirs = incoming.find((request) => request.user_id === person.id);
  const mine = outgoing.find((request) => request.user_id === person.id);

  const add = async () => {
    const { success } = await friend.sendRequest(person.username);
    if (success) useToastStore.getState().addToast('success', t('friendRequestSent'));
    else toastError();
  };
  const block = async () => {
    const sure = await confirm({
      title: t('blockConfirmTitle', { username: name }),
      message: t('blockConfirmMessage'),
      confirmLabel: t('blockConfirmButton'),
      danger: true,
    });
    if (sure) await tell(useBlockStore.getState().blockUser(person.id));
  };
  const hide = async () => {
    await changeDm(id, store.hideDM(id), (now) => !now);
    if (!dmById(id)) useUIStore.getState().closeDMTab(id);
  };
  const copy = () =>
    copyToClipboard(person.id).then(
      () => useToastStore.getState().addToast('success', t('userIdCopied')),
      () => toastError(t('common:shortcutCopyFailed')),
    );

  const friendship: MenuItem = friends.some((other) => other.user_id === person.id)
    ? {
        title: t('removeFriend'),
        icon: 'friends',
        onPress: () => void tell(friend.removeFriend(person.id)),
        testID: 'dm-unfriend',
      }
    : theirs
    ? {
        title: t('acceptRequest'),
        icon: 'friends',
        onPress: () => void tell(friend.acceptRequest(theirs.id)),
        testID: 'dm-accept-friend',
      }
    : mine
    ? {
        title: t('cancelRequest'),
        icon: 'friends',
        onPress: () => void tell(friend.declineRequest(mine.id)),
        testID: 'dm-cancel-friend',
      }
    : { title: t('addFriend'), icon: 'friends', onPress: () => void add(), testID: 'dm-befriend' };

  return {
    items: [
      {
        title: t('viewProfile'),
        icon: 'person',
        onPress: () => navigation.navigate('Profile', { userId: person.id }),
        testID: 'dm-profile',
      },
      {
        title: t('searchInMessages'),
        icon: 'search',
        onPress: () => navigation.navigate('DmSearch', { channelId: id }),
        testID: 'dm-search',
      },
      {
        title: t('markAsRead'),
        icon: 'check',
        disabled: unread === 0,
        onPress: () => store.clearDMUnread(id, 'entire-conversation'),
        testID: 'dm-read',
      },
      {
        title: t(dm.is_pinned ? 'unpinConversation' : 'pinConversation'),
        icon: 'pin',
        onPress: () =>
          void changeDm(
            id,
            dm.is_pinned ? store.unpinDM(id) : store.pinDM(id),
            (now) => now?.is_pinned !== dm.is_pinned,
          ),
        testID: 'dm-pin',
      },
      {
        title: t(dm.is_muted ? 'unmuteDM' : 'muteDM'),
        icon: dm.is_muted ? 'bell' : 'speakerMuted',
        onPress: () =>
          dm.is_muted
            ? void changeDm(id, store.unmuteDM(id), (now) => !now?.is_muted)
            : setOpen('mute'),
        testID: 'dm-mute',
      },
      friendship,
      {
        title: t('closeDM'),
        icon: 'close',
        onPress: () => void hide(),
        testID: 'dm-close',
      },
      {
        title: t(blocked ? 'unblockUser' : 'blockUser'),
        icon: 'lock',
        danger: !blocked,
        onPress: () =>
          void (blocked ? tell(useBlockStore.getState().unblockUser(person.id)) : block()),
        testID: 'dm-block',
      },
      {
        title: t('reportUser'),
        icon: 'shield',
        danger: true,
        onPress: () => setOpen('report'),
        testID: 'dm-report',
      },
      developer && {
        title: t('copyUserId'),
        icon: 'hash',
        onPress: () => void copy(),
        testID: 'dm-copy-id',
      },
    ],
    sheets: (
      <>
        <Menu
          title={t('muteDM')}
          open={open === 'mute'}
          onClose={() => setOpen(undefined)}
          items={DURATIONS.map(([duration, text]) => ({
            title: t(text),
            onPress: () =>
              void changeDm(id, store.muteDM(id, duration), (now) => now?.is_muted === true),
            testID: `mute-${duration}`,
          }))}
        />
        {open === 'report' && (
          <ReportSheet target={{ userId: person.id, name }} onClose={() => setOpen(undefined)} />
        )}
      </>
    ),
  };
}
