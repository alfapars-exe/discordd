import { useState } from 'react';
import { useNavigation } from '@react-navigation/native';
import { useTranslation } from 'react-i18next';
import * as channelApi from '../../../client/src/api/channels';
import { getMessages } from '../../../client/src/api/messages';
import { useConfirm } from '../../../client/src/hooks/useConfirm';
import { useChannelStore } from '../../../client/src/stores/channelStore';
import { useReadStateStore } from '../../../client/src/stores/readStateStore';
import type { Category, Channel } from '../../../client/src/types';
import { Permissions } from '../../../client/src/utils/permissions';
import { Menu, type MenuItem } from '../ui/Menu';
import { mutes, neighbour } from './order';
import { tell, usePermission } from './shared';

/** Deletes after a question; answers whether it is gone. */
export function useDelete(serverId: string) {
  const { t } = useTranslation('channels');
  const confirm = useConfirm();
  const fetchChannels = () => void useChannelStore.getState().fetchChannels(serverId);
  return {
    async channel({ id, name }: Channel) {
      const title = t('deleteChannel');
      const message = t('deleteConfirm', { name });
      if (!(await confirm({ title, message, confirmLabel: title, danger: true }))) return false;
      const res = await channelApi.deleteChannel(serverId, id);
      tell(res.success, t('channelDeleted'), t('channelDeleteError'));
      if (res.success) fetchChannels();
      return res.success;
    },
    async category({ id, name }: Category) {
      const title = t('deleteCategory');
      const message = t('deleteCategoryConfirm', { name });
      if (!(await confirm({ title, message, confirmLabel: title, danger: true }))) return false;
      const res = await channelApi.deleteCategory(serverId, id);
      tell(res.success, t('categoryDeleted'), t('categoryDeleteError'));
      if (res.success) fetchChannels();
      return res.success;
    },
  };
}

type Props = { serverId: string; onClose: () => void };

/** What can be done with a channel of the chosen server. */
export function ChannelMenu({ serverId, channel, onClose }: Props & { channel: Channel | null }) {
  const { t } = useTranslation(['channels', 'servers', 'phone']);
  const navigation = useNavigation();
  const remove = useDelete(serverId);
  const [muting, setMuting] = useState(false);
  const canManage = usePermission(serverId, Permissions.ManageChannels);
  const muted = useChannelStore((s) => !!channel && s.mutedChannelIds.has(channel.id));
  const unread = useReadStateStore((s) => (channel && s.unreadCounts[channel.id]) || 0);
  const siblings = useChannelStore(
    (s) =>
      s.categories.find((group) => group.channels.some((one) => one.id === channel?.id))?.channels,
  );
  const failed = t('common:somethingWentWrong');
  const store = useChannelStore.getState();

  const close = () => {
    setMuting(false);
    onClose();
  };
  const read = async (id: string) => {
    const res = await getMessages(serverId, id, undefined, 1);
    const last = res.data?.messages.at(-1);
    if (last) useReadStateStore.getState().markAsRead(id, last.id);
    else tell(false, '', failed);
  };
  const move = (id: string, step: 1 | -1, testID: string, title: string): MenuItem => {
    const ids = neighbour(siblings?.map((one) => one.id) ?? [], id, step);
    return {
      title,
      testID,
      keepOpen: true,
      disabled: !ids,
      onPress: async () => {
        if (!ids) return;
        if (await store.reorderChannels(ids.map((one, position) => ({ id: one, position }))))
          return;
        close();
        tell(false, '', t('reorderError'));
      },
    };
  };

  let items: (MenuItem | false | undefined)[] = [];
  if (channel && muting)
    items = mutes.map(([duration, key]) => ({
      title: t(key),
      testID: `channel-mute-${duration}`,
      onPress: async () =>
        tell(await store.muteChannel(channel.id, duration), t('channelMuted'), failed),
    }));
  else if (channel)
    items = [
      unread > 0 && {
        title: t('phone:servers.markRead'),
        icon: 'check',
        testID: 'channel-read',
        onPress: () => read(channel.id),
      },
      channel.type === 'text' &&
        (muted
          ? {
              title: t('unmuteChannel'),
              icon: 'speaker',
              testID: 'channel-unmute',
              onPress: async () =>
                tell(await store.unmuteChannel(channel.id), t('channelUnmuted'), failed),
            }
          : {
              title: t('muteChannel'),
              icon: 'speakerMuted',
              testID: 'channel-mute',
              keepOpen: true,
              onPress: () => setMuting(true),
            }),
      ...(canManage
        ? [
            {
              title: t('editChannel'),
              icon: 'edit' as const,
              testID: 'channel-edit',
              onPress: () =>
                navigation.navigate('ChannelSettings', { serverId, channelId: channel.id }),
            },
            move(channel.id, -1, 'channel-up', t('phone:servers.moveUp')),
            move(channel.id, 1, 'channel-down', t('phone:servers.moveDown')),
            {
              title: t('deleteChannel'),
              icon: 'trash' as const,
              danger: true,
              testID: 'channel-delete',
              onPress: () => void remove.channel(channel),
            },
          ]
        : []),
    ];
  return <Menu open={!!channel} onClose={close} title={channel?.name} items={items} />;
}

/** What a manager can do with a category of the chosen server. */
export function CategoryMenu({
  serverId,
  category,
  onClose,
}: Props & { category: Category | null }) {
  const { t } = useTranslation(['channels', 'phone']);
  const navigation = useNavigation();
  const remove = useDelete(serverId);
  const categories = useChannelStore((s) => s.categories);
  const move = (id: string, step: 1 | -1, testID: string, title: string): MenuItem => {
    const all = categories.map((group) => group.category.id).filter(Boolean);
    const ids = neighbour(all, id, step);
    return {
      title,
      testID,
      keepOpen: true,
      disabled: !ids,
      onPress: async () => {
        if (!ids) return;
        const order = ids.map((one, position) => ({ id: one, position }));
        if (await useChannelStore.getState().reorderCategories(order)) return;
        onClose();
        tell(false, '', t('reorderError'));
      },
    };
  };
  const items: MenuItem[] = category
    ? [
        {
          title: t('createChannel'),
          icon: 'plus',
          testID: 'category-add',
          onPress: () => navigation.navigate('NewChannel', { serverId, categoryId: category.id }),
        },
        {
          title: t('renameCategory'),
          icon: 'edit',
          testID: 'category-edit',
          onPress: () =>
            navigation.navigate('CategorySettings', { serverId, categoryId: category.id }),
        },
        move(category.id, -1, 'category-up', t('phone:servers.moveUp')),
        move(category.id, 1, 'category-down', t('phone:servers.moveDown')),
        {
          title: t('deleteCategory'),
          icon: 'trash',
          danger: true,
          testID: 'category-delete',
          onPress: () => void remove.category(category),
        },
      ]
    : [];
  return <Menu open={!!category} onClose={onClose} title={category?.name} items={items} />;
}
