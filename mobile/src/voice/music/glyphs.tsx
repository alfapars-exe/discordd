import { Pressable } from 'react-native';
import Svg, { Path } from 'react-native-svg';
import { target, themed, useTheme } from '../../ui/theme';

/** HiChat's own signs for playing sound, on the same 24-unit grid as ui/Icon. */
const paths = {
  play: 'M7 4.5v15l12-7.5z',
  pause: 'M8 5v14M16 5v14',
  stop: 'M6 6h12v12H6z',
  skip: 'M5 5v14l10-7zM19 5v14',
  shuffle: 'M3 7h4l10 10h4M18 14l3 3-3 3M3 17h4l3-3M14 10l3-3h4M18 4l3 3-3 3',
  repeat: 'M17 2l4 4-4 4M3 11V9a3 3 0 013-3h15M7 22l-4-4 4-4M21 13v2a3 3 0 01-3 3H3',
  repeatOne: 'M17 2l4 4-4 4M3 11V9a3 3 0 013-3h15M7 22l-4-4 4-4M21 13v2a3 3 0 01-3 3H3M11 11l1-1v4',
} as const;

type Props = {
  glyph: keyof typeof paths;
  /** Read out by screen readers. */
  label: string;
  onPress: () => void;
  selected?: boolean;
  danger?: boolean;
  disabled?: boolean;
  testID: string;
};

export function GlyphButton({ glyph, label, onPress, selected, danger, disabled, testID }: Props) {
  const styles = useStyles();
  const theme = useTheme();
  return (
    <Pressable
      accessibilityRole="button"
      accessibilityLabel={label}
      accessibilityState={{ disabled: !!disabled, selected: !!selected }}
      disabled={disabled}
      onPress={onPress}
      style={[styles.button, disabled && styles.off]}
      testID={testID}
    >
      <Svg width={24} height={24} viewBox="0 0 24 24" fill="none" accessible={false}>
        <Path
          d={paths[glyph]}
          stroke={danger ? theme.danger : selected ? theme.primary : theme.text}
          strokeWidth={2}
          strokeLinecap="round"
          strokeLinejoin="round"
        />
      </Svg>
    </Pressable>
  );
}

const useStyles = themed(() => ({
  button: {
    width: target.touch,
    height: target.touch,
    alignItems: 'center',
    justifyContent: 'center',
  },
  off: { opacity: 0.5 },
}));
