import { useEffect, useRef, useState } from 'react';
import {
  ActivityIndicator,
  Animated,
  Modal,
  PanResponder,
  Platform,
  StyleSheet,
  Text,
  useWindowDimensions,
  View,
  type GestureResponderEvent,
  type ImageURISource,
} from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { useTranslation } from 'react-i18next';
import { copyToClipboard } from '../../../client/src/utils/constants';
import { useToastStore } from '../../../client/src/stores/toastStore';
import { IconButton, Row } from '../ui/controls';
import type { IconName } from '../ui/Icon';
import { space, themed, useTheme } from '../ui/theme';
import { StillGif } from './Expression';
import { useOpenLink } from './links';
import { useLook } from './look';

export type ViewerPicture = {
  key: string;
  name: string;
  source?: ImageURISource;
  /** A GIF, which waits for a tap where the reader does not let it play. */
  moves?: boolean;
  /** For a picture that has to be fetched or decrypted once it is looked at. */
  open?: () => Promise<ImageURISource>;
  /** Called with what `open` gave once it is no longer needed. */
  release?: (source: ImageURISource) => void;
  save?: () => void;
  /** Opens the file outside the app. */
  original?: () => void;
  /** An address anyone can open; not for files that need an account or a key. */
  link?: string;
};

type Props = {
  pictures: ViewerPicture[];
  start?: number;
  /** Who sent it and when. */
  detail?: string;
  /** Called after the viewer has closed. */
  onForward?: () => void;
  onClose: () => void;
};

const MAX = 4;

/** Pictures on the whole screen, one at a time. */
export function Viewer({ pictures, start = 0, detail, onForward, onClose }: Props) {
  const styles = useStyles();
  const { t } = useTranslation(['chat', 'common']);
  const insets = useSafeAreaInsets();
  const openLink = useOpenLink();
  const [at, setAt] = useState(start);
  const [menu, setMenu] = useState(false);
  const [leaving, setLeaving] = useState(false);
  const picture = pictures[Math.min(at, pictures.length - 1)];
  if (!picture) return null;
  const { link, save } = picture;
  const original = picture.original ?? (link ? () => openLink(link) : undefined);
  const go = (step: number) =>
    setAt((now) => Math.min(pictures.length - 1, Math.max(0, now + step)));

  // Only forwarding hides the viewer; whoever closes it takes it away.
  const left = () => {
    onClose();
    onForward?.();
  };
  const forward = () => {
    // iOS shows no second modal before the first is gone, and is the only one to say when.
    if (Platform.OS === 'ios') setLeaving(true);
    else left();
  };
  const copy = async (text: string) => {
    const { addToast } = useToastStore.getState();
    await copyToClipboard(text).then(
      () => addToast('success', t('messageLinkCopied')),
      () => addToast('error', t('messageLinkCopyFailed')),
    );
  };
  const items: { icon: IconName; title: string; testID: string; run: () => void }[] = [
    ...(onForward
      ? [
          {
            icon: 'forward' as const,
            title: t('forwardMessage'),
            testID: 'viewer-forward',
            run: forward,
          },
        ]
      : []),
    ...(original
      ? [
          {
            icon: 'screen' as const,
            title: t('lightboxOpenOriginal'),
            testID: 'viewer-original',
            run: original,
          },
        ]
      : []),
    ...(link
      ? [
          {
            icon: 'attach' as const,
            title: t('copyMessageLink'),
            testID: 'viewer-link',
            run: () => void copy(link),
          },
        ]
      : []),
    ...(save
      ? [
          {
            icon: 'down' as const,
            title: t('lightboxDownload'),
            testID: 'viewer-save',
            run: save,
          },
        ]
      : []),
  ];

  return (
    <Modal
      visible={!leaving}
      transparent
      animationType="fade"
      onRequestClose={onClose}
      onDismiss={left}
    >
      <View
        accessibilityViewIsModal
        accessibilityLabel={t('imagePreview')}
        style={[styles.screen, { paddingTop: insets.top, paddingBottom: insets.bottom }]}
        testID="viewer"
      >
        <View style={styles.bar}>
          <IconButton
            icon="close"
            color={LIGHT}
            label={t('common:close')}
            onPress={onClose}
            testID="viewer-close"
          />
          <View style={styles.grow}>
            <Text numberOfLines={1} style={styles.name}>
              {picture.name}
            </Text>
            {!!detail && <Text style={styles.detail}>{detail}</Text>}
          </View>
          {items.length > 0 && (
            <IconButton
              icon="more"
              color={LIGHT}
              label={t('mediaActions')}
              selected={menu}
              onPress={() => setMenu(!menu)}
              testID="viewer-menu"
            />
          )}
        </View>
        {menu && (
          <View style={styles.menu}>
            {items.map(({ run, ...item }) => (
              <Row
                key={item.testID}
                {...item}
                onPress={() => {
                  setMenu(false);
                  run();
                }}
              />
            ))}
          </View>
        )}
        <Zoomable key={picture.key} picture={picture} onSwipe={go} />
        {pictures.length > 1 && (
          <View style={styles.bar}>
            <IconButton
              icon="back"
              color={LIGHT}
              label={t('lightboxPrevious')}
              disabled={at === 0}
              onPress={() => go(-1)}
              testID="viewer-previous"
            />
            <Text style={[styles.detail, styles.count]}>
              {at + 1} / {pictures.length}
            </Text>
            <IconButton
              icon="forward"
              color={LIGHT}
              label={t('lightboxNext')}
              disabled={at === pictures.length - 1}
              onPress={() => go(1)}
              testID="viewer-next"
            />
          </View>
        )}
      </View>
    </Modal>
  );
}

const distance = ({ nativeEvent: { touches } }: GestureResponderEvent) =>
  touches.length > 1
    ? Math.hypot(touches[0]!.pageX - touches[1]!.pageX, touches[0]!.pageY - touches[1]!.pageY)
    : 0;

/** Pinch, drag and double tap; at its own size a sideways swipe turns the page. */
function Zoomable({
  picture,
  onSwipe,
}: {
  picture: ViewerPicture;
  onSwipe: (step: number) => void;
}) {
  const styles = useStyles();
  const theme = useTheme();
  const { t } = useTranslation('chat');
  const { width, height } = useWindowDimensions();
  const [source, setSource] = useState(picture.source);
  const { playsGifs } = useLook();
  const [started, setStarted] = useState(false);
  const [failed, setFailed] = useState(false);
  const [zoom] = useState(() => ({
    scale: new Animated.Value(1),
    move: new Animated.ValueXY(),
    // The values the running gesture started from.
    now: { scale: 1, x: 0, y: 0 },
    base: { scale: 1, x: 0, y: 0, distance: 0 },
    tapped: 0,
  }));
  const latest = useRef({ onSwipe, width, height });
  latest.current = { onSwipe, width, height };

  const { open, release } = picture;
  useEffect(() => {
    if (!open) return undefined;
    let wanted = true;
    let mine: ImageURISource | undefined;
    open().then(
      (opened) => {
        mine = opened;
        if (wanted) setSource(opened);
        else release?.(opened);
      },
      () => wanted && setFailed(true),
    );
    return () => {
      wanted = false;
      if (mine) release?.(mine);
    };
    // The picture is fixed for this view: another one gets another key.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const [show] = useState(() => (scale: number, x: number, y: number) => {
    const next = Math.min(MAX, Math.max(1, scale));
    const reachX = ((next - 1) * latest.current.width) / 2;
    const reachY = ((next - 1) * latest.current.height) / 2;
    zoom.now = {
      scale: next,
      x: Math.min(reachX, Math.max(-reachX, x)),
      y: Math.min(reachY, Math.max(-reachY, y)),
    };
    zoom.scale.setValue(zoom.now.scale);
    zoom.move.setValue({ x: zoom.now.x, y: zoom.now.y });
  });
  const [hands] = useState(() =>
    PanResponder.create({
      onStartShouldSetPanResponder: () => true,
      onMoveShouldSetPanResponder: () => true,
      onPanResponderGrant: () => {
        zoom.base = { ...zoom.now, distance: 0 };
      },
      onPanResponderMove: (event, { dx, dy }) => {
        const apart = distance(event);
        if (apart && !zoom.base.distance) zoom.base = { ...zoom.now, distance: apart };
        if (apart) {
          show((zoom.base.scale * apart) / zoom.base.distance, zoom.base.x, zoom.base.y);
        } else if (zoom.now.scale > 1 && !zoom.base.distance) {
          show(zoom.now.scale, zoom.base.x + dx, zoom.base.y + dy);
        }
      },
      onPanResponderRelease: (_event, { dx, dy }) => {
        if (zoom.base.distance) return;
        if (Math.abs(dx) < 8 && Math.abs(dy) < 8) {
          const second = Date.now() - zoom.tapped < 300;
          zoom.tapped = second ? 0 : Date.now();
          if (second) show(zoom.now.scale > 1 ? 1 : 2.5, 0, 0);
        } else if (zoom.now.scale === 1 && Math.abs(dx) > 60 && Math.abs(dx) > Math.abs(dy)) {
          latest.current.onSwipe(dx < 0 ? 1 : -1);
        }
      },
    }),
  );

  if (failed) return <Text style={[styles.detail, styles.failed]}>{t('lightboxImageFailed')}</Text>;
  if (!source) return <ActivityIndicator color={theme.primary} style={styles.grow} />;
  if (picture.moves && !playsGifs && !started)
    return <StillGif name={picture.name} onPress={() => setStarted(true)} style={styles.grow} />;
  return (
    <View
      {...hands.panHandlers}
      accessible
      accessibilityRole="image"
      accessibilityLabel={picture.name}
      accessibilityActions={[
        { name: 'increment', label: t('lightboxZoomIn') },
        { name: 'decrement', label: t('lightboxZoomOut') },
        { name: 'activate', label: t('lightboxResetZoom') },
      ]}
      onAccessibilityAction={({ nativeEvent: { actionName } }) => {
        const step = { increment: 1, decrement: -1 }[actionName];
        show(step ? zoom.now.scale + step : 1, 0, 0);
      }}
      style={styles.stage}
      testID="viewer-picture"
    >
      <Animated.Image
        accessibilityIgnoresInvertColors
        source={source}
        resizeMode="contain"
        onError={() => setFailed(true)}
        style={[
          StyleSheet.absoluteFill,
          { transform: [...zoom.move.getTranslateTransform(), { scale: zoom.scale }] },
        ]}
      />
    </View>
  );
}

/** Pictures are shown on black in every theme. */
const LIGHT = '#ffffff';

const useStyles = themed((theme) => ({
  screen: { flex: 1, backgroundColor: 'rgba(0,0,0,0.95)' },
  bar: {
    zIndex: 1,
    flexDirection: 'row',
    alignItems: 'center',
    gap: space[2],
    paddingHorizontal: space[2],
  },
  menu: { zIndex: 1, backgroundColor: theme.raised },
  grow: { flex: 1 },
  stage: { flex: 1, overflow: 'hidden' },
  name: { color: LIGHT, fontSize: 15, fontWeight: '700' },
  detail: { color: LIGHT, fontSize: 13, opacity: 0.8 },
  count: { flex: 1, textAlign: 'center' },
  failed: { flex: 1, textAlign: 'center', textAlignVertical: 'center' },
}));
