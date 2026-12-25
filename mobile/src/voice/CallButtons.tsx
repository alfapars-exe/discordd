import { useNavigation } from '@react-navigation/native';
import { useTranslation } from 'react-i18next';
import { useGroupCallStore } from '../../../client/src/stores/groupCallStore';
import { useGroupDMStore } from '../../../client/src/stores/groupDMStore';
import { useP2PCallStore } from '../../../client/src/stores/p2pCallStore';
import { toastError, useDm } from '../dm/dms';
import { IconButton } from '../ui/controls';
import { useTheme } from '../ui/theme';

/** Calls the others of a conversation. Whether someone may be called, the server says. */
export function CallButtons({ channelId }: { channelId: string }) {
  const { t } = useTranslation('common');
  const other = useDm(channelId)?.other_user.id;
  const group = useGroupDMStore((s) => s.groups.find(({ id }) => id === channelId));
  const busy = useP2PCallStore((s) => !!s.activeCall);
  if (group) return <GroupCallButton groupId={channelId} name={group.name} />;
  if (!other) return null;
  const call = useP2PCallStore.getState().initiateCall;
  return (
    <>
      <IconButton
        icon="phone"
        label={t('voiceCall')}
        disabled={busy}
        onPress={() => call(other, 'voice')}
        testID="call-voice"
      />
      <IconButton
        icon="camera"
        label={t('videoCall')}
        disabled={busy}
        onPress={() => call(other, 'video')}
        testID="call-video"
      />
    </>
  );
}

function GroupCallButton({ groupId, name }: { groupId: string; name: string }) {
  const theme = useTheme();
  const { t } = useTranslation('common');
  const navigation = useNavigation();
  const session = useGroupCallStore((s) => s.session);
  const { join, leave } = useGroupCallStore.getState();
  const inside = session?.groupId === groupId;
  const press = () => {
    if (inside) leave(session.nonce);
    // Without this phone's keys there is no call to join.
    else if (join(groupId)) navigation.navigate('GroupCall', { channelId: groupId, name });
    else toastError();
  };
  return (
    <IconButton
      icon="phone"
      label={t(inside ? 'leaveCall' : 'startCall')}
      color={inside ? theme.danger : undefined}
      disabled={!!session && !inside}
      onPress={press}
      testID="call-group"
    />
  );
}
