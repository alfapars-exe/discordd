import { Pressable, Text, View } from 'react-native';
import { useTranslation } from 'react-i18next';
import { useChannelStore } from '../../../client/src/stores/channelStore';
import { useServerStore } from '../../../client/src/stores/serverStore';
import { useUIStore } from '../../../client/src/stores/uiStore';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { useVoiceStore } from '../../../client/src/stores/voiceStore';
import { IconButton } from '../ui/controls';
import { space, target, themed, useTheme } from '../ui/theme';
import { useVoiceActions } from './actions';
import { useRecoveryText } from './Notice';

/** The name of a channel whose server may not be the one on screen. */
export function useChannelName(channelId: string | null): string | undefined {
  return useChannelStore((s) =>
    channelId === null
      ? undefined
      : [s.categories, ...Object.values(s.categoriesByServer)]
          .flat()
          .flatMap((group) => group?.channels ?? [])
          .find((channel) => channel.id === channelId)?.name,
  );
}

/** The strip above the tabs while in a voice channel. */
export function VoiceBar() {
  const styles = useStyles();
  const theme = useTheme();
  const { t } = useTranslation('voice');
  const { leaveVoice, toggleMute } = useVoiceActions();
  const pending = useVoiceStore((s) => s.pendingVoiceChannelId);
  const current = useVoiceStore((s) => s.currentVoiceChannelId);
  const serverId = useVoiceStore((s) => s.currentVoiceServerId);
  const server = useServerStore((s) => s.servers.find(({ id }) => id === serverId));
  const muted = useVoiceStore((s) => s.isMuted || s.isServerMuted);
  const serverMuted = useVoiceStore((s) => s.isServerMuted);
  const me = useAuthStore((s) => s.user?.id ?? '');
  const quality = useVoiceStore((s) => s.connectionQuality[me]);
  const recovering = useRecoveryText();
  const channelId = pending ?? current;
  const name = useChannelName(channelId) ?? '';
  if (!channelId) return null;

  const weak = quality === 'poor' || quality === 'lost';
  const state =
    recovering ??
    (pending
      ? t('connectingToVoice')
      : weak
      ? t(quality === 'poor' ? 'connectionQualityPoor' : 'connectionQualityLost')
      : t('voiceConnected'));
  const color = recovering || weak ? theme.warning : pending ? theme.muted : theme.good;
  return (
    <View style={styles.bar}>
      <Pressable
        accessibilityRole="button"
        accessibilityLabel={[t('returnToCall'), name, state].join(', ')}
        onPress={() =>
          useUIStore.getState().openTab(
            channelId,
            'voice',
            name,
            server && {
              serverId: server.id,
              serverName: server.name,
              serverIconUrl: server.icon_url,
            },
          )
        }
        style={styles.open}
        testID="voice-bar"
      >
        <Text numberOfLines={1} style={[styles.state, { color }]}>
          {state}
        </Text>
        <Text numberOfLines={1} style={styles.name}>
          {[name, server?.name].filter(Boolean).join(' / ')}
        </Text>
      </Pressable>
      <IconButton
        icon={muted ? 'micMuted' : 'mic'}
        label={t(muted ? 'unmute' : 'mute')}
        color={muted ? theme.danger : undefined}
        disabled={serverMuted}
        onPress={toggleMute}
        testID="voice-bar-mute"
      />
      <IconButton
        icon="phone"
        label={t('leaveVoice')}
        color={theme.danger}
        onPress={leaveVoice}
        testID="voice-bar-leave"
      />
    </View>
  );
}

const useStyles = themed((theme) => ({
  bar: {
    flexDirection: 'row',
    alignItems: 'center',
    paddingLeft: space[4],
    backgroundColor: theme.raised,
  },
  open: { flex: 1, minHeight: target.touch, justifyContent: 'center', paddingVertical: space[1] },
  state: { fontSize: 13, fontWeight: '700' },
  name: { color: theme.text, fontSize: 14 },
}));
