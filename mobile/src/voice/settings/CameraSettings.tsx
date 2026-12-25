import { useCallback, useEffect } from 'react';
import { AppState, StyleSheet, View } from 'react-native';
import { RTCView, type MediaStream as PhoneStream } from '@livekit/react-native-webrtc';
import { useFocusEffect } from '@react-navigation/native';
import { useTranslation } from 'react-i18next';
import { useCameraPreview } from '../../../../client/src/hooks/useCameraPreview';
import { useP2PCallStore } from '../../../../client/src/stores/p2pCallStore';
import { useVoiceStore } from '../../../../client/src/stores/voiceStore';
import { Form, Note } from '../../preferences/parts';
import { Button, Heading } from '../../ui/controls';
import { SelectRow } from '../../ui/inputs';
import { radius, space, themed } from '../../ui/theme';
import { useGroupRoom } from '../group/liveGroup';
import { DeniedNotice } from '../Notice';

function useCameraRuns() {
  const channel = useVoiceStore((s) => s.isCameraEnabled);
  const group = useGroupRoom((s) => s.wantsCamera);
  const call = useP2PCallStore((s) => !!s.activeCall && s.isVideoOn);
  return channel || group || call;
}

/** Which camera and how sharp; the picture is seen here only, and only when asked for. */
export function CameraSettings() {
  const styles = useStyles();
  const { t } = useTranslation('settings');
  const quality = useVoiceStore((s) => s.cameraQuality);
  const fps = useVoiceStore((s) => s.cameraFps);
  const device = useVoiceStore((s) => s.cameraDevice);
  const { setCameraQuality, setCameraFps, setCameraDevice } = useVoiceStore.getState();
  const { devices, status, error, stream, startPreview, stopPreview } = useCameraPreview();
  // The phone gives its camera only once; the call keeps it.
  const busy = useCameraRuns();
  const testing = status === 'starting' || status === 'active';

  // Neither in the background nor below another page.
  useEffect(() => {
    const watch = AppState.addEventListener('change', (state) => {
      if (state === 'background') stopPreview();
    });
    return () => watch.remove();
  }, [stopPreview]);
  useFocusEffect(useCallback(() => stopPreview, [stopPreview]));

  const change =
    <T,>(set: (value: T) => void) =>
    (value: T) => {
      set(value);
      if (testing) void startPreview();
    };
  const known = devices.filter(({ deviceId }) => deviceId);
  return (
    <>
      <Heading>{t('cameraDevice')}</Heading>
      <SelectRow
        title={t('cameraDevice')}
        value={device}
        choices={[
          { value: '', title: t('defaultDevice') },
          ...known.map(({ deviceId, label }, index) => ({
            value: deviceId,
            title: label || t('cameraNumber', { number: index + 1 }),
          })),
          ...(device && !known.some(({ deviceId }) => deviceId === device)
            ? [{ value: device, title: t('cameraSelectedUnavailable') }]
            : []),
        ]}
        onChange={change(setCameraDevice)}
        testID="camera-device"
      />
      <SelectRow
        title={t('cameraQuality')}
        value={quality}
        choices={[
          { value: '360p', title: t('cameraQuality360') },
          { value: '720p', title: t('cameraQuality720') },
          { value: '1080p', title: t('cameraQuality1080') },
        ]}
        onChange={change(setCameraQuality)}
        testID="camera-quality"
      />
      <SelectRow
        title={t('cameraFps')}
        value={fps}
        choices={[
          { value: 15, title: t('cameraFps15') },
          { value: 30, title: t('cameraFps30') },
        ]}
        onChange={change(setCameraFps)}
        testID="camera-fps"
      />
      {stream && (
        <View style={styles.preview} testID="camera-preview">
          <RTCView
            streamURL={(stream as unknown as PhoneStream).toURL()}
            objectFit="contain"
            style={StyleSheet.absoluteFill}
          />
        </View>
      )}
      {error === 'cameraPermissionDenied' ? (
        <DeniedNotice device="camera" />
      ) : (
        error && <Note problem>{t(error)}</Note>
      )}
      <Note>{t('cameraPreviewPrivate')}</Note>
      <Form>
        <Button
          title={t(testing ? 'cameraTestStop' : 'cameraTest')}
          kind="plain"
          busy={status === 'starting'}
          disabled={busy}
          onPress={() => (testing ? stopPreview() : void startPreview())}
          testID="camera-test"
        />
      </Form>
    </>
  );
}

const useStyles = themed(() => ({
  preview: {
    height: 220,
    margin: space[3],
    borderRadius: radius.panel,
    backgroundColor: '#000000',
    overflow: 'hidden',
  },
}));
