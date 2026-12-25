import { useEffect, useState } from 'react';
import { Pressable, StyleSheet, Text, View } from 'react-native';
import { RTCView } from '@livekit/react-native-webrtc';
import { useNavigation, useRoute, type RouteProp } from '@react-navigation/native';
import { useTranslation } from 'react-i18next';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { useP2PCallStore } from '../../../../client/src/stores/p2pCallStore';
import { useVoiceStore } from '../../../../client/src/stores/voiceStore';
import type { P2PCall } from '../../../../client/src/types';
import { Avatar } from '../../ui/Avatar';
import { ConnectionBanner } from '../../ui/ConnectionBanner';
import { radius, space, themed } from '../../ui/theme';
import { DeniedNotice, Notice, useSettingsAction } from '../Notice';
import type { VoiceRoutes } from '../routes';
import { prepareScreenCapture } from '../screenCapture';
import { FullScreen } from '../video';
import { CallControls } from './CallControls';
import { clock, peerOf } from './peer';
import { PeerVolume } from './PeerVolume';

function StreamView({ stream, mirror, fit }: ViewProps) {
  return (
    <RTCView
      // A new track in the same stream needs a new view.
      key={stream.getVideoTracks()[0]?.id}
      streamURL={(stream as MediaStream & { toURL: () => string }).toURL()}
      style={StyleSheet.absoluteFill}
      objectFit={fit ? 'cover' : 'contain'}
      mirror={mirror}
    />
  );
}
type ViewProps = { stream: MediaStream; mirror?: boolean; fit?: boolean };

/** The other person's screen and camera, each filling the phone when tapped. */
function RemoteVideos({ name }: { name: string }) {
  const styles = useStyles();
  const { t } = useTranslation('voice');
  const screen = useP2PCallStore((s) => s.remoteScreenVideoStream);
  const camera = useP2PCallStore((s) => s.remoteCameraStream);
  const old = useP2PCallStore((s) => s.remoteStream);
  // A client that does not name its sources sends one picture.
  const streams = screen || camera ? [screen, camera] : [old];
  const shown = streams.filter((stream) => !!stream);
  const [full, setFull] = useState<string>();
  const chosen = shown.find((stream) => stream.id === full);
  return (
    <>
      {shown.map((stream) => (
        <Pressable
          key={stream.id}
          accessibilityRole="button"
          accessibilityLabel={[name, t('fullscreen')].join(', ')}
          onPress={() => setFull(stream.id)}
          style={styles.video}
          testID={stream === screen ? 'call-remote-screen' : 'call-remote-camera'}
        >
          <StreamView stream={stream} />
        </Pressable>
      ))}
      <FullScreen open={!!chosen} onClose={() => setFull(undefined)}>
        {chosen && <StreamView stream={chosen} />}
      </FullScreen>
    </>
  );
}

/** A call between two people: ringing, going on, or over. */
export function CallScreen() {
  const styles = useStyles();
  const { t } = useTranslation('common');
  const navigation = useNavigation();
  const { params } = useRoute<RouteProp<VoiceRoutes, 'Call'>>();
  useEffect(() => navigation.setOptions({ title: params.name }), [navigation, params.name]);
  const call = useP2PCallStore((s) => s.activeCall);
  return (
    <View style={styles.screen}>
      <ConnectionBanner />
      {call?.id === params.channelId ? (
        <Call call={call} />
      ) : (
        <View style={styles.middle}>
          <Text style={styles.text}>{t('callEnded')}</Text>
        </View>
      )}
    </View>
  );
}

function Call({ call }: { call: P2PCall }) {
  const styles = useStyles();
  const { t } = useTranslation(['common', 'voice']);
  const insets = useSafeAreaInsets();
  const peer = peerOf(call);
  const {
    callDuration,
    declineCall,
    endCall,
    isMuted,
    isScreenSharePending,
    isScreenSharing,
    isVideoOn,
    localStream,
    microphoneFailure,
    microphoneRetrying,
    peerConnection,
    remoteScreenAudioStream,
    remoteStream,
    retryMicrophone,
    toggleMute,
    toggleScreenShare,
    toggleVideo,
  } = useP2PCallStore();
  const deafened = useVoiceStore((s) => s.isDeafened);
  const settings = useSettingsAction();
  const [denied, setDenied] = useState(false);
  const ringing = call.status === 'ringing';
  const failed = microphoneFailure?.call === call;
  const own = isVideoOn && !isScreenSharing ? localStream?.getVideoTracks()[0] : undefined;
  return (
    <>
      <View style={styles.stage} testID="call-stage">
        {remoteStream ? (
          <RemoteVideos name={peer.name} />
        ) : (
          <View style={styles.middle}>
            <Avatar name={peer.name} url={peer.avatar} size={120} />
            <Text style={styles.name}>{peer.name}</Text>
          </View>
        )}
        {own && localStream && (
          <View style={styles.own} testID="call-own-camera">
            <StreamView
              stream={localStream}
              mirror={own.getSettings().facingMode !== 'environment'}
              fit
            />
          </View>
        )}
      </View>
      <Text accessibilityLiveRegion="polite" style={styles.text} testID="call-state">
        {ringing ? t('callingUser', { username: peer.name }) : clock(callDuration)}
      </Text>
      {failed && (
        <Notice
          text={t('voice:p2pMicrophoneUnavailable')}
          actions={[
            !microphoneRetrying && {
              title: t('voice:microphoneCaptureRetry'),
              onPress: () => void retryMicrophone(call),
              testID: 'call-microphone-retry',
            },
            settings,
          ]}
        />
      )}
      {denied && <DeniedNotice device="camera" />}
      <View style={{ paddingBottom: insets.bottom }}>
        <CallControls
          muted={isMuted}
          silent={isMuted || deafened || failed}
          ready={!ringing && !!peerConnection}
          onMute={toggleMute}
          camera={isVideoOn}
          cameraTrack={own}
          onCamera={() => {
            setDenied(false);
            // Asking for it took a while.
            if (useP2PCallStore.getState().activeCall === call) toggleVideo();
          }}
          onDeniedCamera={() => setDenied(true)}
          sharing={isScreenSharing}
          shareBusy={isScreenSharePending && !isScreenSharing}
          onShare={() => {
            prepareScreenCapture();
            toggleScreenShare();
          }}
          onEnd={() => (ringing ? declineCall(call.id) : endCall())}
          endLabel={t('endCall')}
        >
          <PeerVolume id={peer.id} shares={!!remoteScreenAudioStream} />
        </CallControls>
      </View>
    </>
  );
}

const useStyles = themed((theme) => ({
  screen: { flex: 1, backgroundColor: theme.background },
  stage: { flex: 1 },
  middle: { flex: 1, alignItems: 'center', justifyContent: 'center', gap: space[3] },
  name: { color: theme.title, fontSize: 22, fontWeight: '800' },
  text: { padding: space[3], color: theme.muted, fontSize: 16, textAlign: 'center' },
  video: {
    flex: 1,
    margin: space[1],
    overflow: 'hidden',
    borderRadius: radius.panel,
    // Beside a picture there is always black.
    backgroundColor: '#000000',
  },
  own: {
    position: 'absolute',
    right: space[3],
    bottom: space[3],
    width: 100,
    height: 140,
    overflow: 'hidden',
    borderRadius: radius.panel,
    backgroundColor: '#000000',
  },
}));
