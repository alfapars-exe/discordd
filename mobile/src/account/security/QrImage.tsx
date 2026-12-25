import { useMemo } from 'react';
import { View } from 'react-native';
import Svg, { Path } from 'react-native-svg';
import { radius, themed } from '../../ui/theme';
import { qrCode } from './qr';

/** The light edge that a camera needs around the code. */
const EDGE = 4;

type Props = { text: string; label: string; testID?: string };

/** Drawn here, so that the text goes nowhere; nothing for one that is too long. */
export function QrImage({ text, label, testID }: Props) {
  const styles = useStyles();
  const rows = useMemo(() => qrCode(text), [text]);
  if (!rows) return null;
  const dark = rows.flatMap((row, y) =>
    row.map((on, x) => (on ? `M${x + EDGE} ${y + EDGE}h1v1h-1z` : '')),
  );
  const size = rows.length + EDGE * 2;
  return (
    <View
      accessible
      accessibilityRole="image"
      accessibilityLabel={label}
      style={styles.paper}
      testID={testID}
    >
      <Svg viewBox={`0 0 ${size} ${size}`} width="100%" height="100%">
        <Path d={dark.join('')} fill="#000000" />
      </Svg>
    </View>
  );
}

const useStyles = themed(() => ({
  // Cameras want dark on light, whatever the theme is.
  paper: {
    width: 240,
    height: 240,
    alignSelf: 'center',
    overflow: 'hidden',
    borderRadius: radius.control,
    backgroundColor: '#ffffff',
  },
}));
