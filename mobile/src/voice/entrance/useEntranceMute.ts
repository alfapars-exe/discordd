import { useEffect, useState } from 'react';
import { useTranslation } from 'react-i18next';
import {
  entranceErrorKey,
  listMutes,
  muteMember,
  unmuteMember,
} from '../../../../client/src/api/entrance';
import { useAuthStore } from '../../../../client/src/stores/authStore';
import { Permissions } from '../../../../client/src/utils/permissions';
import { tell, usePermission } from '../../servers/shared';
import type { MenuItem } from '../../ui/Menu';

type Member = { serverId: string; userId: string; name: string };

/**
 * The item of a member's menu that mutes or unmutes their entrance sound on this
 * server; none for oneself, without the permission, or while the state is not known.
 * It asks the server when `open` becomes true.
 */
export function useEntranceMute(
  { serverId, userId, name }: Member,
  open: boolean,
): MenuItem | undefined {
  const { t } = useTranslation('entrance');
  const permitted = usePermission(serverId, Permissions.MuteMembers);
  const other = useAuthStore((s) => s.user?.id !== userId);
  const [muted, setMuted] = useState<boolean>();
  const asking = open && other && !!permitted;

  useEffect(() => {
    if (!asking) return;
    let current = true;
    setMuted(undefined);
    void listMutes(serverId).then((answer) => {
      if (current && answer.data) setMuted(answer.data.user_ids.includes(userId));
    });
    return () => {
      current = false;
    };
  }, [asking, serverId, userId]);

  if (!asking || muted === undefined) return undefined;
  return {
    title: t(muted ? 'unmuteEntrance' : 'muteEntrance'),
    icon: muted ? 'speaker' : 'speakerOff',
    danger: !muted,
    testID: 'member-entrance-mute',
    onPress: async () => {
      const answer = await (muted ? unmuteMember : muteMember)(serverId, userId);
      tell(
        answer.success,
        t(muted ? 'unmutedToast' : 'mutedToast', { name }),
        t(entranceErrorKey(answer)),
      );
    },
  };
}
