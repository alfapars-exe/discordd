import { Image, Text, View } from 'react-native';
import { resolveAssetUrl } from '../../../client/src/utils/constants';
import { themed } from './theme';

type Props = { name: string; url?: string | null; size: number; square?: boolean };

/** A picture, or the first letter of the name where there is none. */
export function Avatar({ name, url, size, square }: Props) {
  const styles = useStyles();
  const shape = { width: size, height: size, borderRadius: square ? size / 3.5 : size / 2 };
  if (url) {
    return (
      <Image
        accessibilityIgnoresInvertColors
        source={{ uri: resolveAssetUrl(url) }}
        style={shape}
      />
    );
  }
  return (
    <View style={[styles.letter, shape]}>
      <Text style={[styles.text, { fontSize: size * 0.42 }]}>
        {([...name][0] ?? '?').toLocaleUpperCase()}
      </Text>
    </View>
  );
}

const useStyles = themed((theme) => ({
  letter: { alignItems: 'center', justifyContent: 'center', backgroundColor: theme.selected },
  text: { color: theme.title, fontWeight: '700' },
}));
