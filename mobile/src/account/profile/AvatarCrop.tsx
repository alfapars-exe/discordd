import { useEffect, useRef, useState } from 'react';
import {
  Image,
  Modal,
  Text,
  useWindowDimensions,
  View,
  type GestureResponderEvent,
  type ImageSize,
} from 'react-native';
import { useTranslation } from 'react-i18next';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { useToastStore } from '../../../../client/src/stores/toastStore';
import { pickedFile } from '../../client/files';
import { Button } from '../../ui/controls';
import { Slider } from '../../ui/inputs';
import { radius, space, themed, type } from '../../ui/theme';
import { useTask } from '../hooks';

const MAX_ZOOM = 3;
/** Avatars are never shown larger. */
const PIXELS = 512;
const start = { x: 0, y: 0, zoom: 1 };
const between = (value: number, low: number, high: number) => Math.min(high, Math.max(low, value));

/** The middle of the fingers, and how far apart they are. */
function fingers({ nativeEvent: { touches } }: GestureResponderEvent) {
  const [a, b = a] = touches;
  if (!a || !b) return undefined;
  return {
    count: touches.length,
    x: (a.pageX + b.pageX) / 2,
    y: (a.pageY + b.pageY) / 2,
    apart: Math.hypot(a.pageX - b.pageX, a.pageY - b.pageY),
  };
}

type Props = {
  file: File;
  /** For the icon of a server, which is not round. */
  square?: boolean;
  onClose: () => void;
  onDone: (file: File) => void;
};

/** Moves and enlarges a picture under a window in its final shape. */
export function AvatarCrop({ file, square, onClose, onDone }: Props) {
  const { t } = useTranslation('settings');
  const styles = useStyles();
  const insets = useSafeAreaInsets();
  const toast = useToastStore((s) => s.addToast);
  const window = useWindowDimensions();
  const side = Math.min(window.width - space[4] * 2, window.height / 2);
  const uri = URL.createObjectURL(file);
  const [image, setImage] = useState<ImageSize>();
  const [view, setView] = useState(start);
  const [busy, run] = useTask();
  const last = useRef<ReturnType<typeof fingers>>(undefined);

  useEffect(() => {
    let open = true;
    Image.getSize(uri).then(
      (size) => open && setImage(size),
      () => {
        if (!open) return;
        toast('error', t('avatarUploadError'));
        onClose();
      },
    );
    return () => {
      open = false;
    };
    // Only another picture is measured again.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [uri]);

  const { width, height } = image ?? { width: 1, height: 1 };
  /** Points on the screen for each pixel of the picture. */
  const scaleAt = (zoom: number) => (side / Math.min(width, height)) * zoom;
  const scale = scaleAt(view.zoom);

  const change = (move: (now: typeof start) => typeof start) =>
    setView((now) => {
      const next = move(now);
      const zoom = between(next.zoom, 1, MAX_ZOOM);
      const grown = zoom / now.zoom;
      const spare = (length: number) => (length * scaleAt(zoom) - side) / 2;
      return {
        zoom,
        x: between(next.x * grown, -spare(width), spare(width)),
        y: between(next.y * grown, -spare(height), spare(height)),
      };
    });
  const zoomTo = (zoom: number) => change((now) => ({ ...now, zoom }));

  const onMove = (event: GestureResponderEvent) => {
    const before = last.current;
    const now = fingers(event);
    last.current = now;
    // A finger more or less moves the middle, not the picture.
    if (!now || before?.count !== now.count) return;
    change(({ x, y, zoom }) => ({
      x: x + now.x - before.x,
      y: y + now.y - before.y,
      zoom: before.apart ? (zoom * now.apart) / before.apart : zoom,
    }));
  };

  const apply = () =>
    run(async () => {
      // Loaded when needed: its native part is missing where there is no phone.
      const { default: editor } =
        require('@react-native-community/image-editor') as typeof import('@react-native-community/image-editor');
      const size = Math.floor(side / scale);
      const corner = (length: number, moved: number) =>
        between(Math.round((length - size) / 2 - moved / scale), 0, length - size);
      const pixels = Math.min(PIXELS, size);
      try {
        const cut = await editor.cropImage(uri, {
          offset: { x: corner(width, view.x), y: corner(height, view.y) },
          size: { width: size, height: size },
          displaySize: { width: pixels, height: pixels },
          format: 'png',
        });
        onDone(pickedFile(cut.uri, { name: 'avatar.png', type: 'image/png', size: cut.size }));
      } catch {
        // Notices are shown behind this window.
        toast('error', t('avatarUploadError'));
        onClose();
      }
    });

  return (
    <Modal visible animationType="slide" onRequestClose={onClose}>
      <View
        accessibilityViewIsModal
        style={[
          styles.page,
          { paddingTop: insets.top + space[4], paddingBottom: insets.bottom + space[4] },
        ]}
      >
        <Text accessibilityRole="header" style={styles.title}>
          {t('cropModalTitle')}
        </Text>
        <View
          onStartShouldSetResponder={() => true}
          onMoveShouldSetResponder={() => true}
          onResponderTerminationRequest={() => false}
          onResponderGrant={(event) => {
            last.current = fingers(event);
          }}
          onResponderMove={onMove}
          style={[
            styles.window,
            { width: side, height: side, borderRadius: square ? radius.control : side / 2 },
          ]}
          testID="crop-area"
        >
          {image && (
            <Image
              accessibilityIgnoresInvertColors
              source={{ uri }}
              style={{
                width: width * scale,
                height: height * scale,
                transform: [{ translateX: view.x }, { translateY: view.y }],
              }}
            />
          )}
        </View>
        <Slider
          title={t('phone:account.zoom')}
          value={view.zoom}
          min={1}
          max={MAX_ZOOM}
          step={0.05}
          onChange={zoomTo}
          onDone={zoomTo}
          show={(value) => `${Math.round(value * 100)}%`}
          testID="crop-zoom"
        />
        <View style={styles.buttons}>
          <Button
            title={t('cropModalApply')}
            busy={busy}
            disabled={!image}
            onPress={() => void apply()}
            testID="crop-apply"
          />
          <Button
            title={t('cropModalReset')}
            kind="plain"
            onPress={() => setView(start)}
            testID="crop-reset"
          />
          <Button title={t('cancel')} kind="plain" onPress={onClose} testID="crop-cancel" />
        </View>
      </View>
    </Modal>
  );
}

const useStyles = themed((theme) => ({
  page: { flex: 1, gap: space[4], backgroundColor: theme.background },
  title: {
    paddingHorizontal: space[4],
    color: theme.title,
    fontSize: type.section.size,
    fontWeight: '800',
  },
  window: {
    overflow: 'hidden',
    alignSelf: 'center',
    alignItems: 'center',
    justifyContent: 'center',
    backgroundColor: theme.field,
  },
  buttons: { paddingHorizontal: space[4], gap: space[3] },
}));
