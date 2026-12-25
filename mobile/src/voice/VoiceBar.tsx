import { Pressable, Text, View } from 'react-native';
import { useTranslation } from 'react-i18next';
import { useChannelStore } from '../../../client/src/stores/channelStore';
import { useGroupCallAudioControlStore } from '../../../client/src/stores/groupCallAudioControlStore';
import { useGroupCallStore } from '../../../client/src/stores/groupCallStore';
import { useP2PCallStore } from '../../../client/src/stores/p2pCallStore';
import { useServerStore } from '../../../client/src/stores/serverStore';
import { useUIStore } from '../../../client/src/stores/uiStore';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { useVoiceStore } from '../../../client/src/stores/voiceStore';
import { navigation } from '../navigation';
import { IconButton } from '../ui/controls';
import { space, target, themed, useTheme } from '../ui/theme';
import { useVoiceActions } from './actions';
import { clock, peerOf } from './calls/peer';
import { useGroupRoom } from './group/liveGroup';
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

type BarProps = {
  id: string;
  state: string;
  color: string;
  name: string;
  onOpen: () => void;
  muted: boolean;
  /** Left out where the microphone cannot be changed now. */
  onMute?: () => void;
  leave: string;
  onLeave: () => void;
};

function Bar({ id, state, color, name, onOpen, muted, onMute, leave, onLeave }: BarProps) {
  const styles = useStyles();
  const theme = useTheme();
  const { t } = useTranslation('voice');
  return (
    <View style={styles.bar}>
      <Pressable
        accessibilityRole="button"
        accessibilityLabel={[t('returnToCall'), name, state].join(', ')}
        onPress={onOpen}
        style={styles.open}
        testID={id}
      >
        <Text numberOfLines={1} style={[styles.state, { color }]}>
          {state}
        </Text>
        <Text numberOfLines={1} style={styles.name}>
          {name}
        </Text>
      </Pressable>
      <IconButton
        icon={muted ? 'micMuted' : 'mic'}
        label={t(muted ? 'unmute' : 'mute')}
        color={muted ? theme.danger : undefined}
        disabled={!onMute}
        onPress={() => onMute?.()}
        testID={`${id}-mute`}
      />
      <IconButton
        icon="phone"
        label={leave}
        color={theme.danger}
        onPress={onLeave}
        testID={`${id}-leave`}
      />
    </View>
  );
}

/** The strips above the tabs while in a voice channel or in a call. */
export function VoiceBar() {
  return (
    <>
      <CallBar />
      <GroupBar />
      <ChannelBar />
    </>
  );
}

function CallBar() {
  const theme = useTheme();
  const { t } = useTranslation('common');
  const {
    activeCall: call,
    callDuration,
    declineCall,
    endCall,
    isMuted,
    toggleMute,
  } = useP2PCallStore();
  const deafened = useVoiceStore((s) => s.isDeafened);
  const failed = useP2PCallStore((s) => !!call && s.microphoneFailure?.call === call);
  if (!call) return null;
  const { name } = peerOf(call);
  const ringing = call.status === 'ringing';
  return (
    <Bar
      id="call-bar"
      state={ringing ? t('callingUser', { username: name }) : clock(callDuration)}
      color={ringing ? theme.muted : theme.good}
      name={name}
      onOpen={() => useUIStore.getState().openTab(call.id, 'p2p', name)}
      muted={isMuted || deafened || failed}
      onMute={ringing || deafened || failed ? undefined : toggleMute}
      leave={t('endCall')}
      onLeave={() => (ringing ? declineCall(call.id) : endCall())}
    />
  );
}

function GroupBar() {
  const theme = useTheme();
  const { t } = useTranslation(['voice', 'common', 'e2ee']);
  const session = useGroupCallStore((s) => s.session);
  const control = useGroupCallAudioControlStore((s) => s.control);
  const room = useGroupRoom((s) => s.room);
  const unsafe = useGroupRoom((s) => s.unsafe);
  const deafened = useVoiceStore((s) => s.isDeafened);
  if (!session) return null;
  const { credentials, groupId, label, nonce, phase } = session;
  const failed = unsafe || phase === 'error';
  const state = failed
    ? t(unsafe ? 'e2ee:voiceE2eeError' : 'common:somethingWentWrong')
    : room
    ? t('voiceConnected')
    : t(credentials ? 'reconnectingToVoice' : 'connectingToVoice');
  return (
    <Bar
      id="group-bar"
      state={state}
      color={failed ? theme.danger : room ? theme.good : theme.muted}
      name={label}
      onOpen={() => navigation.navigate('GroupCall', { channelId: groupId, name: label })}
      muted={!control || control.manualMuted || control.blocked || deafened}
      onMute={!room || !control || control.blocked || deafened ? undefined : control.toggle}
      leave={t('common:leaveCall')}
      onLeave={() => useGroupCallStore.getState().leave(nonce)}
    />
  );
}

function ChannelBar() {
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
    <Bar
      id="voice-bar"
      state={state}
      color={color}
      name={[name, server?.name].filter(Boolean).join(' / ')}
      onOpen={() =>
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
      muted={muted}
      onMute={serverMuted ? undefined : toggleMute}
      leave={t('leaveVoice')}
      onLeave={leaveVoice}
    />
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
