import { useState } from 'react';
import { useNavigation } from '@react-navigation/native';
import { useTranslation } from 'react-i18next';
import { useConfirm } from '../../../client/src/hooks/useConfirm';
import { useReadStateStore } from '../../../client/src/stores/readStateStore';
import { useServerStore } from '../../../client/src/stores/serverStore';
import { Permissions } from '../../../client/src/utils/permissions';
import { Menu, type MenuItem } from '../ui/Menu';
import { mutes, neighbour } from './order';
import { serverAdmin, tell, useMe, usePermission } from './shared';

/** What can be done with the chosen server. */
export function ServerMenu({
  serverId,
  open,
  onClose,
}: {
  serverId: string;
  open: boolean;
  onClose: () => void;
}) {
  const { t } = useTranslation(['servers', 'e2ee', 'phone']);
  const navigation = useNavigation();
  const confirm = useConfirm();
  const [muting, setMuting] = useState(false);
  const servers = useServerStore((s) => s.servers);
  const muted = useServerStore((s) => s.mutedServerIds.has(serverId));
  const active = useServerStore((s) => (s.activeServer?.id === serverId ? s.activeServer : null));
  const isOwner = !!useMe(serverId)?.roles.some((role) => role.is_owner);
  const canInvite = usePermission(serverId, Permissions.ManageInvites);
  const canCreate = usePermission(serverId, Permissions.ManageChannels);
  const canManage = usePermission(serverId, ...serverAdmin);
  const failed = t('common:somethingWentWrong');
  const store = useServerStore.getState();

  const close = () => {
    setMuting(false);
    onClose();
  };
  const move = (step: 1 | -1, testID: string, title: string): MenuItem => {
    const ids = neighbour(
      servers.map((s) => s.id),
      serverId,
      step,
    );
    return {
      title,
      testID,
      keepOpen: true,
      disabled: !ids,
      onPress: async () => {
        if (!ids) return;
        const ok = await store.reorderServers(ids.map((id, position) => ({ id, position })));
        if (!ok) {
          close();
          tell(false, '', t('reorderError'));
        }
      },
    };
  };
  const encrypt = async () => {
    const on = !active?.e2ee_enabled;
    const title = t(on ? 'e2ee:enableE2EE' : 'e2ee:disableE2EE');
    const message = t(on ? 'e2ee:enableE2EEConfirmServer' : 'e2ee:disableE2EEConfirmServer');
    if (!(await confirm({ title, message, confirmLabel: title, danger: !on }))) return;
    tell(
      await store.toggleE2EE(serverId, on),
      t(on ? 'e2ee:e2eeEnabled' : 'e2ee:e2eeDisabled'),
      t('e2ee:e2eeToggleFailed'),
    );
  };
  const leave = async () => {
    const title = t('leaveServerConfirm');
    const message = t('leaveServerConfirmDesc');
    if (!(await confirm({ title, message, confirmLabel: title, danger: true }))) return;
    tell(await store.leaveServer(serverId), t('serverLeft'), failed);
  };

  const items: (MenuItem | false | undefined)[] = muting
    ? mutes.map(([duration, key]) => ({
        title: t(key),
        testID: `server-mute-${duration}`,
        onPress: async () =>
          tell(await store.muteServer(serverId, duration), t('serverMuted'), failed),
      }))
    : [
        {
          title: t('markAllAsRead'),
          icon: 'check',
          testID: 'server-read',
          onPress: async () =>
            tell(
              await useReadStateStore.getState().markAllAsRead(serverId),
              t('allMarkedAsRead'),
              failed,
            ),
        },
        canInvite && {
          title: t('inviteFriends'),
          icon: 'friends',
          testID: 'server-invite',
          onPress: () => navigation.navigate('InviteFriends', { serverId }),
        },
        {
          title: t('common:members'),
          icon: 'members',
          testID: 'server-members',
          onPress: () => navigation.navigate('Members', { serverId }),
        },
        {
          title: t('serverEvents'),
          icon: 'bell',
          testID: 'server-events',
          onPress: () => navigation.navigate('ServerEvents', { serverId }),
        },
        canCreate && {
          title: t('channels:createChannelOrCategory'),
          icon: 'plus',
          testID: 'server-create',
          onPress: () => navigation.navigate('NewChannel', { serverId }),
        },
        canManage && {
          title: t('serverSettings'),
          icon: 'settings',
          testID: 'server-settings',
          onPress: () => navigation.navigate('ServerSettings', { serverId }),
        },
        isOwner &&
          !!active && {
            title: t(active.e2ee_enabled ? 'e2ee:disableE2EE' : 'e2ee:enableE2EE'),
            icon: 'lock',
            testID: 'server-encryption',
            onPress: encrypt,
          },
        muted
          ? {
              title: t('unmuteServer'),
              icon: 'speaker',
              testID: 'server-unmute',
              onPress: async () =>
                tell(await store.unmuteServer(serverId), t('serverUnmuted'), failed),
            }
          : {
              title: t('muteServer'),
              icon: 'speakerMuted',
              testID: 'server-mute',
              keepOpen: true,
              onPress: () => setMuting(true),
            },
        servers.length > 1 && move(-1, 'server-up', t('phone:servers.moveUp')),
        servers.length > 1 && move(1, 'server-down', t('phone:servers.moveDown')),
        {
          title: t('leaveServer'),
          icon: 'back',
          danger: true,
          disabled: isOwner,
          detail: isOwner ? t('ownerCannotLeave') : undefined,
          testID: 'server-leave',
          onPress: leave,
        },
      ];
  return (
    <Menu
      open={open}
      onClose={close}
      title={servers.find((s) => s.id === serverId)?.name}
      items={items}
    />
  );
}
