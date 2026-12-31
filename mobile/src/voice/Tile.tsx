import { Pressable, Text, View } from 'react-native';
import { useTranslation } from 'react-i18next';
import { Avatar } from '../ui/Avatar';
import { Icon, type IconName } from '../ui/Icon';
import { radius, space, themed, useTheme } from '../ui/theme';
import { Picture, type Video } from './video';

export type Sign = { icon: IconName; label: string; danger?: boolean };

type Props = {
  name: string;
  url?: string | null;
  speaking?: boolean;
  signs?: (Sign | false | undefined)[];
  video?: Video;
  /** A screen takes a line of its own. */
  wide?: boolean;
  detail?: string;
  onPress?: () => void;
  /** Shows the picture on the whole screen. */
  onFull?: () => void;
  testID: string;
};

/** One person, or one shared screen. */
export function Tile({
  name,
  url,
  speaking,
  signs = [],
  video,
  wide,
  detail,
  onPress,
  onFull,
  testID,
}: Props) {
  const styles = useStyles();
  const theme = useTheme();
  const { t } = useTranslation('voice');
  const shown = signs.filter((sign) => !!sign);
  return (
    <View style={[styles.tile, wide && styles.wide, speaking && styles.speaking]}>
      <Pressable
        accessibilityRole="button"
        accessibilityLabel={[name, detail, ...shown.map((sign) => sign.label)]
          .filter(Boolean)
          .join(', ')}
        accessibilityState={{ selected: !!speaking }}
        disabled={!onPress}
        onPress={onPress}
        style={styles.body}
        testID={testID}
      >
        {video ? <Picture video={video} /> : <Avatar name={name} url={url} size={64} />}
        <View style={styles.caption}>
          <Text numberOfLines={1} style={styles.name}>
            {detail ? `${name} · ${detail}` : name}
          </Text>
          {shown.map((sign) => (
            <Icon
              key={sign.icon}
              name={sign.icon}
              size={16}
              color={sign.danger ? theme.danger : theme.text}
            />
          ))}
        </View>
      </Pressable>
      {onFull && (
        <Pressable
          accessibilityRole="button"
          accessibilityLabel={`${t('fullscreen')}, ${name}`}
          onPress={onFull}
          style={styles.full}
          testID={`${testID}-full`}
        >
          <Icon name="search" size={18} color={theme.title} />
        </Pressable>
      )}
    </View>
  );
}

const useStyles = themed((theme) => ({
  tile: {
    flex: 1,
    height: 150,
    margin: space[1],
    overflow: 'hidden',
    borderRadius: radius.panel,
    borderWidth: 2,
    borderColor: 'transparent',
    backgroundColor: theme.raised,
  },
  wide: { flex: 0, height: 220 },
  speaking: { borderColor: theme.good },
  body: { flex: 1, alignItems: 'center', justifyContent: 'center' },
  caption: {
    position: 'absolute',
    left: 0,
    right: 0,
    bottom: 0,
    flexDirection: 'row',
    alignItems: 'center',
    gap: space[1],
    paddingHorizontal: space[2],
    paddingVertical: space[1],
    backgroundColor: theme.raised,
    opacity: 0.9,
  },
  name: { flex: 1, color: theme.title, fontSize: 13, fontWeight: '600' },
  full: {
    position: 'absolute',
    top: 0,
    right: 0,
    width: 44,
    height: 44,
    alignItems: 'center',
    justifyContent: 'center',
    borderRadius: radius.panel,
    backgroundColor: theme.raised,
  },
}));
