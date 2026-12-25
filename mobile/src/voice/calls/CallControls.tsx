import { useState, type ReactNode } from 'react';
import { View } from 'react-native';
import { useNavigation } from '@react-navigation/native';
import { useTranslation } from 'react-i18next';
import { useToastStore } from '../../../../client/src/stores/toastStore';
import { useVoiceStore } from '../../../../client/src/stores/voiceStore';
import { Heading, IconButton, Row } from '../../ui/controls';
import { Sheet } from '../../ui/Sheet';
import { space, themed, useTheme } from '../../ui/theme';
import { mayUse, useVoiceActions } from '../actions';
import { OutputSheet } from '../OutputSheet';
import { canShareScreen } from '../ScreenShare';
import { TalkButton } from '../TalkButton';
import { flipCamera } from '../useMediaControls';
import { ScreenQuality } from './ScreenQuality';

type Props = {
  /** What this person chose, whatever else silences them. */
  muted: boolean;
  /** Nothing is sent now, for whichever reason. */
  silent: boolean;
  /** Whether the microphone, the camera and the screen can be used yet. */
  ready: boolean;
  microphoneBlocked?: boolean;
  onMute: () => void;
  camera: boolean;
  cameraTrack?: MediaStreamTrack;
  onCamera: () => void;
  onDeniedCamera: () => void;
  sharing: boolean;
  shareBusy?: boolean;
  onShare: () => void;
  onEnd: () => void;
  endLabel: string;
  /** Volumes, above the other options. */
  children?: ReactNode;
};

/** The buttons of a call between two people and of one in a group. */
export function CallControls(props: Props) {
  const { muted, silent, ready, camera, cameraTrack, sharing } = props;
  const styles = useStyles();
  const theme = useTheme();
  const { t } = useTranslation(['voice', 'common', 'phone']);
  const navigation = useNavigation();
  const { toggleDeafen } = useVoiceActions();
  const deafened = useVoiceStore((s) => s.isDeafened);
  const talk = useVoiceStore((s) => s.inputMode === 'push_to_talk');
  const [open, setOpen] = useState(false);
  const [output, setOutput] = useState(false);

  const toggleCamera = async () => {
    if (!camera && !(await mayUse('camera'))) return props.onDeniedCamera();
    props.onCamera();
  };
  const flip = () => {
    if (!cameraTrack) return;
    flipCamera(cameraTrack).catch(() =>
      useToastStore.getState().addToast('error', t('phone:voice.flipFailed')),
    );
  };
  const label = deafened
    ? t(muted ? 'unmuteAfterUndeafen' : 'muteAfterUndeafen')
    : t(muted ? 'unmute' : 'mute');
  return (
    <View>
      {talk && ready && <TalkButton muted={silent} />}
      <View style={styles.controls}>
        <IconButton
          icon={silent ? 'micMuted' : 'mic'}
          label={label}
          color={silent ? theme.danger : undefined}
          disabled={!ready || props.microphoneBlocked}
          onPress={props.onMute}
          testID="call-mute"
        />
        <IconButton
          icon={deafened ? 'headphonesMuted' : 'headphones'}
          label={t(deafened ? 'undeafen' : 'deafen')}
          color={deafened ? theme.danger : undefined}
          onPress={toggleDeafen}
          testID="call-deafen"
        />
        <IconButton
          icon="camera"
          label={t(camera ? 'cameraOff' : 'cameraOn')}
          selected={camera}
          disabled={!ready}
          onPress={() => void toggleCamera()}
          testID="call-camera"
        />
        {canShareScreen() && (
          <IconButton
            icon="screen"
            label={t(sharing ? 'stopScreenShare' : 'screenShare')}
            selected={sharing}
            disabled={!ready || props.shareBusy}
            onPress={props.onShare}
            testID="call-screen"
          />
        )}
        <IconButton
          icon="more"
          label={t('phone:voice.options')}
          onPress={() => setOpen(true)}
          testID="call-more"
        />
        <IconButton
          icon="phone"
          label={props.endLabel}
          color={theme.danger}
          onPress={props.onEnd}
          testID="call-end"
        />
      </View>
      <Sheet open={open} onClose={() => setOpen(false)} title={t('phone:voice.options')}>
        {props.children}
        {camera && (
          <Row title={t('phone:voice.flip')} icon="camera" onPress={flip} testID="call-flip" />
        )}
        <Row
          title={t('phone:voice.output')}
          icon="speaker"
          onPress={() => setOutput(true)}
          testID="call-output"
        />
        <Row
          title={t('phone:voice.settings')}
          icon="settings"
          onPress={() => {
            setOpen(false);
            navigation.navigate('Settings', { section: 'voice' });
          }}
          testID="call-settings"
        />
        {canShareScreen() && (
          <>
            <Heading>{t('screenShare')}</Heading>
            <ScreenQuality />
          </>
        )}
        <OutputSheet open={output} onClose={() => setOutput(false)} />
      </Sheet>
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
