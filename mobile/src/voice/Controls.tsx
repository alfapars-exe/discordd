import { useState } from 'react';
import { Platform, View } from 'react-native';
import { useNavigation } from '@react-navigation/native';
import { useTranslation } from 'react-i18next';
import { useToastStore } from '../../../client/src/stores/toastStore';
import { useVoiceStore } from '../../../client/src/stores/voiceStore';
import { IconButton } from '../ui/controls';
import { Menu } from '../ui/Menu';
import { Sheet } from '../ui/Sheet';
import { space, themed, useTheme } from '../ui/theme';
import { mayUse, useVoiceActions } from './actions';
import { useLiveRoom } from './liveRoom';
import { MusicPanel } from './music';
import { OutputSheet } from './OutputSheet';
import { SoundboardSheet } from './soundboard';
import { TalkButton } from './TalkButton';
import { cameraOf, flipCamera } from './useMediaControls';

/** On an iPhone it takes a part of the app that is not there yet (see the voice notes). */
export const canShareScreen = () => Platform.OS === 'android';

type Props = { serverId: string; channelId: string; onDeniedCamera: () => void };

/** What this person can do in the voice channel they are in. */
export function Controls({ serverId, channelId, onDeniedCamera }: Props) {
  const styles = useStyles();
  const theme = useTheme();
  const { t } = useTranslation(['voice', 'phone', 'soundboard']);
  const navigation = useNavigation();
  const { leaveVoice, toggleMute, toggleDeafen, toggleScreenShare } = useVoiceActions();
  const room = useLiveRoom((s) => s.room);
  const starting = useLiveRoom((s) => s.camera.phase === 'starting');
  const isMuted = useVoiceStore((s) => s.isMuted);
  const isDeafened = useVoiceStore((s) => s.isDeafened);
  const isServerMuted = useVoiceStore((s) => s.isServerMuted);
  const isServerDeafened = useVoiceStore((s) => s.isServerDeafened);
  const camera = useVoiceStore((s) => s.isCameraEnabled);
  const streaming = useVoiceStore((s) => s.isStreaming);
  const talk = useVoiceStore((s) => s.inputMode === 'push_to_talk');
  const [open, setOpen] = useState<'more' | 'output' | 'soundboard' | 'music'>();
  const close = () => setOpen(undefined);
  const muted = isMuted || isServerMuted || isDeafened || isServerDeafened;

  const toggleCamera = async () => {
    const { setCameraEnabled } = useVoiceStore.getState();
    if (camera) return setCameraEnabled(false);
    if (!(await mayUse('camera'))) return onDeniedCamera();
    // Asking took a while: the person may have left, or be somewhere else.
    if (useVoiceStore.getState().currentVoiceChannelId === channelId) setCameraEnabled(true);
  };
  const flip = () => {
    const track = cameraOf(room)?.mediaStreamTrack;
    if (track)
      flipCamera(track).catch(() =>
        useToastStore.getState().addToast('error', t('phone:voice.flipFailed')),
      );
  };
  return (
    <View>
      {talk && <TalkButton muted={muted} />}
      <View accessibilityLabel={t('voiceRoomControls')} style={styles.controls}>
        <IconButton
          icon={muted ? 'micMuted' : 'mic'}
          label={
            isServerMuted
              ? t('serverMuted')
              : isDeafened
              ? t('unmuteAfterUndeafen')
              : t(isMuted ? 'unmute' : 'mute')
          }
          color={muted ? theme.danger : undefined}
          disabled={isServerMuted}
          onPress={toggleMute}
          testID="voice-mute"
        />
        <IconButton
          icon={isDeafened || isServerDeafened ? 'headphonesMuted' : 'headphones'}
          label={isServerDeafened ? t('serverDeafened') : t(isDeafened ? 'undeafen' : 'deafen')}
          color={isDeafened || isServerDeafened ? theme.danger : undefined}
          disabled={isServerDeafened}
          onPress={toggleDeafen}
          testID="voice-deafen"
        />
        <IconButton
          icon="camera"
          label={t(camera ? 'cameraOff' : 'cameraOn')}
          selected={camera}
          disabled={!room || starting}
          onPress={() => void toggleCamera()}
          testID="voice-camera"
        />
        {canShareScreen() && (
          <IconButton
            icon="screen"
            label={t(streaming ? 'stopScreenShare' : 'screenShare')}
            selected={streaming}
            disabled={!room && !streaming}
            onPress={toggleScreenShare}
            testID="voice-screen"
          />
        )}
        <IconButton
          icon="speaker"
          label={t('phone:voice.output')}
          onPress={() => setOpen('output')}
          testID="voice-output"
        />
        <IconButton
          icon="more"
          label={t('phone:voice.more')}
          onPress={() => setOpen('more')}
          testID="voice-more"
        />
        <IconButton
          icon="phone"
          label={t('leaveVoice')}
          color={theme.danger}
          onPress={() => {
            leaveVoice();
            if (navigation.canGoBack()) navigation.goBack();
          }}
          testID="voice-leave"
        />
      </View>
      <Menu
        open={open === 'more'}
        onClose={close}
        items={[
          camera && {
            title: t('phone:voice.flip'),
            icon: 'camera',
            onPress: flip,
            testID: 'voice-flip',
          },
          {
            title: t('phone:voice.music'),
            icon: 'music',
            onPress: () => setOpen('music'),
            testID: 'voice-music',
          },
          {
            title: t('soundboard:soundboard'),
            icon: 'speaker',
            onPress: () => setOpen('soundboard'),
            testID: 'voice-soundboard',
          },
          {
            title: t('phone:voice.settings'),
            icon: 'settings',
            onPress: () => navigation.navigate('Settings', { section: 'voice' }),
            testID: 'voice-settings',
          },
        ]}
      />
      <OutputSheet open={open === 'output'} onClose={close} />
      <Sheet open={open === 'music'} onClose={close} title={t('phone:voice.music')}>
        <MusicPanel serverId={serverId} channelId={channelId} />
      </Sheet>
      <SoundboardSheet open={open === 'soundboard'} onClose={close} />
    </View>
  );
}

const useStyles = themed((theme) => ({
  controls: {
    flexDirection: 'row',
    justifyContent: 'space-around',
    paddingVertical: space[2],
    backgroundColor: theme.surface,
  },
}));
