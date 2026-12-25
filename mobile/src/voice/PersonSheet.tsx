import { useCallback, useState } from 'react';
import { useNavigation } from '@react-navigation/native';
import { useTranslation } from 'react-i18next';
import { useChannelPermissions } from '../../../client/src/hooks/useChannelPermissions';
import { useChannelPermissionStore } from '../../../client/src/stores/channelPermissionStore';
import { useChannelStore } from '../../../client/src/stores/channelStore';
import {
  ownVoicePeerValue,
  VOICE_PEER_VOLUME_RANGE,
  voicePeerVolume,
} from '../../../client/src/stores/voicePreferenceMaps';
import { useVoiceStore } from '../../../client/src/stores/voiceStore';
import type { VoiceState } from '../../../client/src/types';
import {
  hasPermission,
  Permissions,
  resolveChannelPermissions,
} from '../../../client/src/utils/permissions';
import { useMe } from '../people/access';
import { Heading, Row, SwitchRow } from '../ui/controls';
import { Slider } from '../ui/inputs';
import { Sheet } from '../ui/Sheet';
import { useEntranceMute } from './entrance';

type Props = { serverId: string; person: VoiceState; onClose: () => void };

const percent = (value: number) => `${value}%`;

/** The channels this account may move someone into. */
function useMoveTargets(serverId: string, from: string) {
  const me = useMe(serverId);
  const categories = useChannelStore((s) => s.categoriesByServer[serverId]);
  const overrides = useChannelPermissionStore((s) => s.overridesByChannel);
  if (!me) return [];
  const roles = me.roles.map((role) => role.id);
  return (categories ?? [])
    .flatMap((group) => group.channels)
    .filter((channel) => channel.type === 'voice' && channel.id !== from)
    .filter((channel) =>
      hasPermission(
        resolveChannelPermissions(me.effective_permissions, roles, overrides[channel.id] ?? []),
        Permissions.MoveMembers,
      ),
    );
}

/** What one can do about someone else in the voice channel. */
export function PersonSheet({ serverId, person, onClose }: Props) {
  const { t } = useTranslation(['voice', 'common']);
  const navigation = useNavigation();
  const { user_id: id, channel_id: channelId } = person;
  const name = person.display_name || person.username;
  const { hasChannelPerm: may } = useChannelPermissions(channelId, serverId);
  const volumes = useVoiceStore((s) => s.userVolumes);
  const screenVolumes = useVoiceStore((s) => s.screenShareVolumes);
  const quiet = useVoiceStore((s) => ownVoicePeerValue(s.localMutedUsers, id) ?? false);
  const watching = useVoiceStore((s) => s.watchingScreenShares[id] ?? false);
  const { setUserVolume, setScreenShareVolume, toggleLocalMute, toggleWatchScreenShare } =
    useVoiceStore.getState();
  const [moving, setMoving] = useState(false);
  const targets = useMoveTargets(serverId, channelId);
  const send = useCallback(
    (op: string, data: object) =>
      useVoiceStore.getState()._wsSend?.(op, { target_user_id: id, ...data }),
    [id],
  );
  const [min, max] = VOICE_PEER_VOLUME_RANGE;
  const mute = may(Permissions.MuteMembers);
  const deafen = may(Permissions.DeafenMembers);
  const move = may(Permissions.MoveMembers);
  const entrance = useEntranceMute({ serverId, userId: id, name }, true);

  if (moving) {
    return (
      <Sheet open onClose={onClose} title={t('moveToChannel')}>
        {targets.map((channel) => (
          <Row
            key={channel.id}
            icon="speaker"
            title={channel.name}
            onPress={() => {
              send('voice_move_user', { target_channel_id: channel.id });
              onClose();
            }}
            testID={`person-move-${channel.name}`}
          />
        ))}
      </Sheet>
    );
  }
  return (
    <Sheet open onClose={onClose} title={name}>
      <Slider
        title={t('userVolume')}
        value={voicePeerVolume(volumes, id)}
        min={min}
        max={max}
        step={5}
        show={percent}
        onDone={(value) => setUserVolume(id, value)}
        testID="person-volume"
      />
      {person.is_streaming && watching && (
        <Slider
          title={t('screenShareVolume')}
          value={voicePeerVolume(screenVolumes, id)}
          min={min}
          max={max}
          step={5}
          show={percent}
          onDone={(value) => setScreenShareVolume(id, value)}
          testID="person-screen-volume"
        />
      )}
      <SwitchRow
        title={t('localMute')}
        value={quiet}
        onChange={() => toggleLocalMute(id)}
        testID="person-quiet"
      />
      {person.is_streaming && (
        <Row
          icon="screen"
          title={t(watching ? 'stopWatchingScreenShare' : 'watchScreenShare')}
          onPress={() => {
            toggleWatchScreenShare(id);
            onClose();
          }}
          testID="person-watch"
        />
      )}
      <Row
        icon="person"
        title={t('common:viewProfile')}
        onPress={() => {
          onClose();
          navigation.navigate('Profile', { userId: id, serverId });
        }}
        testID="person-profile"
      />
      {(mute || deafen || move || entrance) && <Heading>{t('phone:voice.moderation')}</Heading>}
      {mute && (
        <SwitchRow
          title={t('serverMute')}
          value={person.is_server_muted}
          onChange={(on) => send('voice_admin_state_update', { is_server_muted: on })}
          testID="person-server-mute"
        />
      )}
      {entrance && (
        <Row
          icon={entrance.icon}
          title={entrance.title}
          danger={entrance.danger}
          onPress={() => {
            onClose();
            entrance.onPress();
          }}
          testID={entrance.testID}
        />
      )}
      {deafen && (
        <SwitchRow
          title={t('serverDeafen')}
          value={person.is_server_deafened}
          onChange={(on) => send('voice_admin_state_update', { is_server_deafened: on })}
          testID="person-server-deafen"
        />
      )}
      {move && targets.length > 0 && (
        <Row
          icon="forward"
          title={t('moveToChannel')}
          onPress={() => setMoving(true)}
          testID="person-move"
        />
      )}
      {move && (
        <Row
          danger
          icon="phone"
          title={t('disconnectFromVoice')}
          onPress={() => {
            send('voice_disconnect_user', {});
            onClose();
          }}
          testID="person-disconnect"
        />
      )}
    </Sheet>
  );
}
