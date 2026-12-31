import { useState } from 'react';
import { Image, Pressable, Text, type StyleProp, type ViewStyle } from 'react-native';
import { useTranslation } from 'react-i18next';
import {
  emojiAnimatedUrl,
  emojiStaticUrl,
  type CustomEmojiRef,
} from '../../../client/src/utils/expressionTokens';
import {
  stickerAnimatedUrl,
  stickerStaticUrl,
  type StickerRef,
} from '../../../client/src/utils/stickerTokens';
import { assetSource } from '../client/assets';
import { radius, space, target, themed } from '../ui/theme';
import { useLook } from './look';

/** One of the servers' own emoji, or its name where it may not or cannot be shown. */
export function CustomEmoji({
  emoji,
  size,
  shown = true,
  still,
}: {
  emoji: CustomEmojiRef;
  size: number;
  shown?: boolean;
  still?: boolean;
}) {
  const look = useLook();
  const [failed, setFailed] = useState(false);
  const name = `:${emoji.name}:`;
  if (!shown || failed) return <Text>{name}</Text>;
  const moves = emoji.animated && !still && !look.still && !look.disableAnimatedEmoji;
  return (
    <Image
      accessibilityLabel={name}
      accessibilityIgnoresInvertColors
      source={assetSource(moves ? emojiAnimatedUrl(emoji.id) : emojiStaticUrl(emoji.id))}
      style={{ width: size, height: size }}
      resizeMode="contain"
      onError={() => setFailed(true)}
    />
  );
}

export function Sticker({
  sticker,
  size = 160,
  onLongPress,
}: {
  sticker: StickerRef;
  size?: number;
  onLongPress?: () => void;
}) {
  const styles = useStyles();
  const { t } = useTranslation('expressions');
  const look = useLook();
  const [touched, setTouched] = useState(false);
  const [failed, setFailed] = useState(false);
  if (failed)
    return <Text style={styles.name}>{t('stickerFallback', { name: sticker.name })}</Text>;
  const moves =
    sticker.animated &&
    look.stickerAnimation !== 'never' &&
    (touched || (look.stickerAnimation === 'always' && !look.still));
  return (
    <Pressable
      accessibilityRole="imagebutton"
      accessibilityLabel={t('stickerAlt', { name: sticker.name })}
      onPress={() => setTouched((now) => !now)}
      onLongPress={onLongPress}
      testID={`sticker-${sticker.name}`}
    >
      <Image
        accessibilityIgnoresInvertColors
        source={assetSource(moves ? stickerAnimatedUrl(sticker.id) : stickerStaticUrl(sticker.id))}
        style={{ width: size, height: size }}
        resizeMode="contain"
        onError={() => setFailed(true)}
      />
    </Pressable>
  );
}

/** A GIF from Klipy. It plays by itself only where the reader lets it. */
export function Gif({ url, onLongPress }: { url: string; onLongPress?: () => void }) {
  const styles = useStyles();
  const { t } = useTranslation('chat');
  const { playsGifs } = useLook();
  const [started, setStarted] = useState(false);
  const [ratio, setRatio] = useState(4 / 3);
  const plays = started || playsGifs;
  return (
    <Pressable
      accessibilityRole="imagebutton"
      accessibilityLabel={t('gif')}
      onPress={() => setStarted((now) => !now)}
      onLongPress={onLongPress}
      style={[styles.gif, { aspectRatio: ratio }]}
      testID="gif"
    >
      {plays ? (
        <Image
          accessibilityIgnoresInvertColors
          source={{ uri: url }}
          style={styles.fill}
          resizeMode="contain"
          onLoad={({ nativeEvent: { source } }) => {
            if (source?.width && source.height) setRatio(source.width / source.height);
          }}
        />
      ) : (
        <Text style={styles.label}>{t('gif')}</Text>
      )}
    </Pressable>
  );
}

/** Stands for a GIF that waits for a tap: the phone cannot show one without playing it. */
export function StillGif({
  name,
  onPress,
  onLongPress,
  style,
}: {
  name: string;
  onPress: () => void;
  onLongPress?: () => void;
  style?: StyleProp<ViewStyle>;
}) {
  const styles = useStyles();
  const { t } = useTranslation('chat');
  return (
    <Pressable
      accessibilityRole="imagebutton"
      accessibilityLabel={name}
      onPress={onPress}
      onLongPress={onLongPress}
      style={[styles.still, style]}
      testID={`still-${name}`}
    >
      <Text style={styles.label}>{t('gif')}</Text>
    </Pressable>
  );
}

const useStyles = themed((theme) => ({
  name: { color: theme.muted },
  gif: {
    width: 240,
    maxHeight: 320,
    minHeight: target.touch,
    marginTop: space[1],
    justifyContent: 'center',
    overflow: 'hidden',
    borderRadius: radius.control,
    backgroundColor: theme.field,
  },
  still: { minHeight: 80, justifyContent: 'center', backgroundColor: theme.field },
  fill: { width: '100%', height: '100%' },
  label: { color: theme.title, fontWeight: '800', textAlign: 'center' },
}));
