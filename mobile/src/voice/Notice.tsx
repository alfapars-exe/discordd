import { Linking, Text, View } from 'react-native';
import { useTranslation } from 'react-i18next';
import { useVoiceRecoveryStore } from '../../../client/src/stores/voiceRecoveryStore';
import { useVoiceStore } from '../../../client/src/stores/voiceStore';
import { Button } from '../ui/controls';
import { Sheet } from '../ui/Sheet';
import { radius, space, themed } from '../ui/theme';
import { useLiveRoom, type Capture } from './liveRoom';

type Action = { title: string; onPress: () => void; testID: string; danger?: boolean };

export function Notice({ text, actions = [] }: { text: string; actions?: (Action | false)[] }) {
  const styles = useStyles();
  return (
    <View style={styles.box}>
      <Text accessibilityRole="alert" style={styles.text}>
        {text}
      </Text>
      {actions.map(
        (action) =>
          action && (
            <Button
              key={action.testID}
              title={action.title}
              kind={action.danger ? 'danger' : 'plain'}
              onPress={action.onPress}
              testID={action.testID}
            />
          ),
      )}
    </View>
  );
}

/** Opens this app's page in the settings of the phone. */
export function useSettingsAction(): Action {
  const { t } = useTranslation('phone');
  return {
    title: t('voice.openSettings'),
    onPress: () => void Linking.openSettings(),
    testID: 'voice-settings-open',
  };
}

/** The phone's own question was answered with no; only its settings can change that. */
export function DeniedNotice({ device }: { device: 'microphone' | 'camera' }) {
  const { t } = useTranslation();
  return (
    <Notice
      text={t(device === 'camera' ? 'phone:voice.noCamera' : 'phone:voice.noMicrophone')}
      actions={[useSettingsAction()]}
    />
  );
}

const failures = {
  unsupported: 'recoveryUnsupported',
  access: 'recoveryAccess',
  session: 'recoverySession',
} as const;

/** What the web's VoiceRecoveryStatus says, or nothing while all is well. */
export function useRecoveryText(): string | undefined {
  const { t } = useTranslation('voice');
  const { phase, kind, attempt } = useVoiceRecoveryStore();
  if (phase === 'idle') return undefined;
  if (phase === 'offline') return t('recoveryOffline');
  if (phase === 'failed') return t(failures[kind as keyof typeof failures] ?? 'recoveryFailed');
  return t(kind.startsWith('encryption') ? 'recoveryEncryption' : 'recoveryConnection', {
    attempt,
    max: 3,
  });
}

/** What stopped the microphone or the camera of a call, and how to try again. */
export function CaptureNotices({
  microphoneFailed,
  retryMicrophone,
  camera,
  retryCamera,
}: Capture) {
  const { t } = useTranslation(['voice', 'settings']);
  return (
    <>
      {microphoneFailed && (
        <Notice
          text={t('microphoneCaptureStopped')}
          actions={[
            {
              title: t('microphoneCaptureRetry'),
              onPress: retryMicrophone,
              testID: 'voice-microphone-retry',
            },
          ]}
        />
      )}
      {camera.phase === 'error' && (
        <Notice
          text={t(`settings:${camera.error ?? 'cameraError'}`)}
          actions={[
            {
              title: t('settings:cameraRetry'),
              onPress: retryCamera,
              testID: 'voice-camera-retry',
            },
          ]}
        />
      )}
    </>
  );
}

/** Everything that is wrong with the connection, the microphone or the camera. */
export function VoiceNotices() {
  const { t } = useTranslation('voice');
  const text = useRecoveryText();
  const { phase, retry, leave } = useVoiceRecoveryStore();
  const live = useLiveRoom();
  return (
    <>
      {!!text && (
        <Notice
          text={text}
          actions={[
            phase === 'failed' &&
              !!retry && { title: t('recoveryRetry'), onPress: retry, testID: 'voice-retry' },
            !!leave && {
              title: t('disconnect'),
              onPress: leave,
              testID: 'voice-recovery-leave',
              danger: true,
            },
          ]}
        />
      )}
      <CaptureNotices {...live} />
    </>
  );
}

/** Shown above every page: the server sent this person out for being away. */
export function AfkNotice() {
  const styles = useStyles();
  const { t } = useTranslation('voice');
  const kick = useVoiceStore((s) => s.afkKickInfo);
  const dismiss = useVoiceStore((s) => s.dismissAFKKick);
  return (
    <Sheet open={!!kick} onClose={dismiss} title={t('afkKickTitle')}>
      <View style={styles.afk}>
        <Text style={styles.text}>
          {t('afkKickMessage', { channel: kick?.channelName, server: kick?.serverName })}
        </Text>
        <Button title={t('afkKickDismiss')} onPress={dismiss} testID="afk-dismiss" />
      </View>
    </Sheet>
  );
}

const useStyles = themed((theme) => ({
  box: {
    margin: space[2],
    padding: space[3],
    gap: space[2],
    borderRadius: radius.panel,
    backgroundColor: theme.raised,
  },
  text: { color: theme.text, fontSize: 15 },
  afk: { padding: space[4], gap: space[3] },
}));
