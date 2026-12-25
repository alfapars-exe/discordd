import { useId } from 'react';
import { StyleSheet } from 'react-native';
import Svg, { Defs, LinearGradient, Rect, Stop } from 'react-native-svg';
import { useCustomColor } from '../ui/theme';

/** Fills the view it is in, turned as in CSS: 0 goes up, 90 to the right. */
export function Gradient({ colors, angle = 135 }: { colors: readonly string[]; angle?: number }) {
  const id = `g${useId().replace(/\W/g, '')}`;
  const custom = useCustomColor();
  const turn = (angle * Math.PI) / 180;
  const x = Math.sin(turn) / 2;
  const y = Math.cos(turn) / 2;
  return (
    <Svg width="100%" height="100%" pointerEvents="none" style={StyleSheet.absoluteFill}>
      <Defs>
        <LinearGradient id={id} x1={0.5 - x} y1={0.5 + y} x2={0.5 + x} y2={0.5 - y}>
          {colors.map((color, index) => (
            <Stop
              key={index}
              offset={index / Math.max(1, colors.length - 1)}
              stopColor={custom(color)}
            />
          ))}
        </LinearGradient>
      </Defs>
      <Rect width="100%" height="100%" fill={`url(#${id})`} />
    </Svg>
  );
}
