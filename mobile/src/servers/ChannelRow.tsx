import { useEffect, useMemo } from 'react';
import { Pressable, Text, View } from 'react-native';
import { useNavigation } from '@react-navigation/native';
import { useTranslation } from 'react-i18next';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { useChannelPermissionStore } from '../../../client/src/stores/channelPermissionStore';
import { useChannelStore } from '../../../client/src/stores/channelStore';
import {
  deriveSidebarVoiceStates,
  useVoicePendingMoveStore,
} from '../../../client/src/stores/voicePendingMoveStore';
import { useVoiceRecoveryStore } from '../../../client/src/stores/voiceRecoveryStore';
import { useVoiceStore } from '../../../client/src/stores/voiceStore';
import type { Channel, VoiceState } from '../../../client/src/types';
import {
  hasPermission,
  Permissions,
  resolveChannelPermissions,
} from '../../../client/src/utils/permissions';
import { Avatar } from '../ui/Avatar';
import { Badge } from '../ui/controls';
import { Icon, type IconName } from '../ui/Icon';
import { radius, space, target, themed, useTheme } from '../ui/theme';
import { useMe } from './shared';

export const signs: Record<Channel['type'], IconName> = {
  text: 'hash',
  voice: 'speaker',
  audit: 'shield',
  thread: 'reply',
};

/** Who is in each voice channel, with those on their way in. */
export function useVoicePeople(serverId: string): Record<string, VoiceState[]> {
  const user = useAuthStore((s) => s.user);
  const states = useVoiceStore((s) => s.voiceStates);
  const pendingVoiceChannelId = useVoiceStore((s) => s.pendingVoiceChannelId);
  const currentVoiceChannelId = useVoiceStore((s) => s.currentVoiceChannelId);
  const isMuted = useVoiceStore((s) => s.isMuted);
  const isDeafened = useVoiceStore((s) => s.isDeafened);
  const isServerMuted = useVoiceStore((s) => s.isServerMuted);
  const isServerDeafened = useVoiceStore((s) => s.isServerDeafened);
  const recoveryPhase = useVoiceRecoveryStore((s) => s.phase);
  const moves = useVoicePendingMoveStore((s) => s.moves);

  // Who may join a voice channel depends on its own permissions.
  const categories = useChannelStore((s) => s.categories);
  useEffect(() => {
    const voice = categories.flatMap((group) => group.channels).filter((c) => c.type === 'voice');
    if (voice.length)
      void useChannelPermissionStore
        .getState()
        .fetchOverridesForChannels(voice.map((channel) => channel.id));
  }, [categories, serverId]);

  return useMemo(
    () =>
      deriveSidebarVoiceStates(states, moves, {
        user,
        pendingVoiceChannelId,
        currentVoiceChannelId,
        recoveryPhase,
        isMuted,
        isDeafened,
        isServerMuted,
        isServerDeafened,
      }).byChannel,
    [
      states,
      moves,
      user,
      pendingVoiceChannelId,
      currentVoiceChannelId,
      recoveryPhase,
      isMuted,
      isDeafened,
      isServerMuted,
      isServerDeafened,
    ],
  );
}

function useLocked(serverId: string, channel: Channel): boolean {
  const me = useMe(serverId);
  const overrides = useChannelPermissionStore((s) => s.overridesByChannel[channel.id]);
  if (channel.type !== 'voice' || !me) return false;
  const roles = me.roles.map((role) => role.id);
  const held = resolveChannelPermissions(me.effective_permissions, roles, overrides ?? []);
  return !hasPermission(held, Permissions.ConnectVoice);
}

type Props = {
  channel: Channel;
  serverId: string;
  count: number;
  muted: boolean;
  people?: VoiceState[];
  onPress: () => void;
  onLongPress: () => void;
};

/** A channel, and the people in it where it is a voice channel. */
export function ChannelRow({
  channel,
  serverId,
  count,
  muted,
  people = [],
  onPress,
  onLongPress,
}: Props) {
  const styles = useStyles();
  const { t } = useTranslation(['voice', 'common']);
  const locked = useLocked(serverId, channel);
  const bot = useVoiceStore((s) => !!s.musicBotStates[channel.id]?.is_active);
  const { name } = channel;
  const label = [
    name,
    count > 0 && `${count} ${t('common:shellUnread')}`,
    locked && t('voiceChannelLocked'),
    channel.type === 'voice' && people.length > 0 && String(people.length),
  ];
  return (
    <View>
      <Pressable
        accessibilityRole="button"
        accessibilityLabel={label.filter(Boolean).join(', ')}
        accessibilityActions={[{ name: 'menu', label: t('common:menu') }]}
        onAccessibilityAction={onLongPress}
        onPress={onPress}
        onLongPress={onLongPress}
        style={({ pressed }) => [styles.channel, pressed && styles.pressed, muted && styles.quiet]}
        testID={`channel-${name}`}
      >
        <Icon name={locked ? 'lock' : signs[channel.type]} size={20} />
        <Text numberOfLines={1} style={[styles.name, count > 0 && styles.unread]}>
          {name}
        </Text>
        {channel.type === 'voice' && (people.length > 0 || channel.user_limit > 0) && (
          <Text style={styles.limit}>
            {channel.user_limit > 0 ? `${people.length}/${channel.user_limit}` : people.length}
          </Text>
        )}
        <Badge count={count} />
      </Pressable>
      {people.map((person) => (
        <Person key={person.user_id} person={person} serverId={serverId} />
      ))}
      {bot && (
        <Pressable
          accessibilityRole="button"
          accessibilityLabel={t('music:botControls')}
          onPress={onPress}
          style={styles.person}
          testID={`music-bot-${name}`}
        >
          <Icon name="music" size={20} />
          <Text style={styles.personName}>MusicBot</Text>
        </Pressable>
      )}
    </View>
  );
}

function Person({ person, serverId }: { person: VoiceState; serverId: string }) {
  const styles = useStyles();
  const theme = useTheme();
  const { t } = useTranslation('voice');
  const navigation = useNavigation();
  const speaking = useVoiceStore((s) => !!s.activeSpeakers[person.user_id]);
  const name = person.display_name || person.username;
  const muted = person.is_muted || person.is_server_muted;
  const deafened = person.is_deafened || person.is_server_deafened;
  const label = [
    name,
    muted && t(person.is_server_muted ? 'serverMuted' : 'phone:servers.muted'),
    deafened && t(person.is_server_deafened ? 'serverDeafened' : 'phone:servers.deafened'),
    person.is_streaming && t('common:screenShare'),
  ];
  return (
    <Pressable
      accessibilityRole="button"
      accessibilityLabel={label.filter(Boolean).join(', ')}
      onPress={() => navigation.navigate('Profile', { userId: person.user_id, serverId })}
      style={({ pressed }) => [styles.person, pressed && styles.pressed]}
      testID={`in-voice-${person.username}`}
    >
      <View style={[styles.ring, speaking && styles.speaking]}>
        <Avatar name={name} url={person.avatar_url} size={24} />
      </View>
      <Text numberOfLines={1} style={styles.personName}>
        {name}
      </Text>
      {person.is_streaming && <Icon name="screen" size={16} color={theme.primary} />}
      {muted && (
        <Icon
          name="micMuted"
          size={16}
          color={person.is_server_muted ? theme.danger : theme.muted}
        />
      )}
      {deafened && (
        <Icon
          name="headphonesMuted"
          size={16}
          color={person.is_server_deafened ? theme.danger : theme.muted}
        />
      )}
    </Pressable>
  );
}

const useStyles = themed((theme) => ({
  channel: {
    minHeight: target.touch,
    flexDirection: 'row',
    alignItems: 'center',
    gap: space[2],
    paddingHorizontal: space[2],
    borderRadius: radius.control,
  },
  pressed: { backgroundColor: theme.field },
  quiet: { opacity: 0.5 },
  name: { flex: 1, color: theme.text, fontSize: 16 },
  unread: { color: theme.title, fontWeight: '700' },
  limit: { color: theme.muted, fontSize: 12 },
  person: {
    minHeight: target.touch,
    flexDirection: 'row',
    alignItems: 'center',
    gap: space[2],
    paddingLeft: space[5],
    paddingRight: space[2],
    borderRadius: radius.control,
  },
  ring: { padding: 1, borderRadius: 14, borderWidth: 2, borderColor: 'transparent' },
  speaking: { borderColor: theme.good },
  personName: { flex: 1, color: theme.text, fontSize: 14 },
}));
