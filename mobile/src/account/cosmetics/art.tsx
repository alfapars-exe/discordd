/** What a cosmetic item looks like, standing still. */
import { useId } from 'react';
import { Image, StyleSheet, Text, View, type TextStyle } from 'react-native';
import Svg, { Circle, Defs, Ellipse, G, Line, LinearGradient, Path, Stop } from 'react-native-svg';
import { useReducedMotion } from '../../../../client/src/hooks/useReducedMotion';
import { useThemeBackground } from '../../../../client/src/hooks/useThemeBackground';
import type {
  EquippedCosmetic,
  FrameKey,
  ProfileEffectKind,
} from '../../../../client/src/types/cosmetics';
import {
  COSMETIC_FRAME_SCALE,
  effectOf,
  frameOf,
  nameplateOf,
  nameStyleOf,
} from '../../../../client/src/utils/cosmetics';
import { nameStyleReadable } from '../../../../client/src/utils/cosmeticContrast';
import { assetSource } from '../../client/assets';
import { Avatar } from '../../ui/Avatar';
import { themed, useCustomColor } from '../../ui/theme';

type Item = { item?: EquippedCosmetic };

export const gradient = (colors: readonly string[], angle: number) => ({
  experimental_backgroundImage: `linear-gradient(${angle}deg, ${colors.join(', ')})`,
});

/** For a picture on the server, or one just chosen on this phone. */
export const picture = (url: string) =>
  /^(file|content):/.test(url) ? { uri: url } : assetSource(url);

type AvatarProps = { name: string; url?: string | null; size: number; frame?: EquippedCosmetic };

export function FramedAvatar({ name, url, size, frame }: AvatarProps) {
  const styles = useStyles();
  const still = useReducedMotion();
  const drawn = frameOf(frame);
  const outer = size * COSMETIC_FRAME_SCALE;
  const around = { width: outer, height: outer, margin: (size - outer) / 2 };
  return (
    <View style={{ width: size, height: size }}>
      {url && !url.startsWith('/') ? (
        <Image
          accessibilityIgnoresInvertColors
          source={picture(url)}
          style={{ width: size, height: size, borderRadius: size / 2 }}
        />
      ) : (
        <Avatar name={name} url={url} size={size} />
      )}
      {drawn && (
        <View pointerEvents="none" style={[styles.over, around]} testID="frame">
          {drawn.kind === 'frame_svg' ? (
            <FrameArt frame={drawn.asset.frame} />
          ) : (
            <Image
              accessibilityIgnoresInvertColors
              source={picture((!still && drawn.asset.animated_url) || drawn.asset.url)}
              style={styles.fill}
            />
          )}
        </View>
      )}
    </View>
  );
}

const mix = (from: string, to: string, part: number) =>
  `#${[1, 3, 5]
    .map((at) => {
      const [a, b] = [from, to].map((color) => parseInt(color.slice(at, at + 2), 16)) as [
        number,
        number,
      ];
      return Math.round(a + (b - a) * part)
        .toString(16)
        .padStart(2, '0');
    })
    .join('')}`;

/** A name that could not be read on this theme keeps the usual colour. */
export function StyledName({ name, item, style }: Item & { name: string; style?: TextStyle }) {
  const styles = useStyles();
  const background = useThemeBackground();
  const custom = useCustomColor();
  const asset = nameStyleOf(item);
  const font = asset && asset.font !== 'default' && styles[asset.font];
  if (!asset || !nameStyleReadable(asset.stops, background)) {
    return <Text style={[styles.name, style, font]}>{name}</Text>;
  }
  const [from, to = from] = asset.stops.map(custom) as [string, string?];
  // Scripts whose letters join or combine must not be cut into letters.
  const letters = /^[ -\u024f]*$/.test(name) ? [...name] : [name];
  return (
    <Text accessibilityLabel={name} style={[styles.name, style, font]}>
      {letters.map((letter, index) => (
        <Text key={index} style={{ color: mix(from, to, index / Math.max(1, letters.length - 1)) }}>
          {letter}
        </Text>
      ))}
    </Text>
  );
}

/** Behind the content of a row, which has to be its parent. */
export function Nameplate({ item }: Item) {
  const styles = useStyles();
  const asset = nameplateOf(item);
  if (!asset) return null;
  return (
    <View
      pointerEvents="none"
      style={[styles.over, styles.fill, styles.plate, gradient(asset.stops, asset.angle)]}
      testID="nameplate"
    />
  );
}

const marks: Record<ProfileEffectKind, string> = {
  sparkle: '✦',
  snow: '•',
  glow: '',
  petals: '❀',
  confetti: '▪',
  stars: '★',
};
const places = [
  [8, 20],
  [22, 62],
  [38, 12],
  [55, 48],
  [70, 18],
  [84, 60],
  [93, 30],
];

export function Effect({ item }: Item) {
  const styles = useStyles();
  const asset = effectOf(item);
  if (!asset) return null;
  const { effect, color } = asset;
  return (
    <View
      accessibilityElementsHidden
      importantForAccessibility="no-hide-descendants"
      pointerEvents="none"
      style={[styles.over, styles.fill, effect === 'glow' && gradient([`${color}00`, color], 180)]}
      testID="effect"
    >
      {!!marks[effect] &&
        places.map(([left, top]) => (
          <Text key={left} style={[styles.mark, { left: `${left}%`, top: `${top}%`, color }]}>
            {marks[effect]}
          </Text>
        ))}
    </View>
  );
}

// The drawings below follow client/src/components/cosmetics/frames.
const C = 60;
const polar = (r: number, degrees: number): [number, number] => {
  const angle = (degrees * Math.PI) / 180;
  return [C + r * Math.cos(angle), C + r * Math.sin(angle)];
};
const around = (count: number, first = 0) =>
  Array.from({ length: count }, (_, i) => first + (i * 360) / count);
const ring = { cx: C, cy: C, fill: 'none' };

const gradients: Partial<
  Record<FrameKey, { to: [number, number, number, number]; colors: string[] }>
> = {
  aurora: { to: [0, 0, 1, 1], colors: ['#3ee6c4', '#7c5cff', '#ff6bb5'] },
  ember: { to: [0, 1, 0, 0], colors: ['#ff3d00', '#ffc400'] },
  frost: { to: [0, 0, 1, 1], colors: ['#e0f7ff', '#5ab8ff'] },
  circuit: { to: [0, 0, 1, 0], colors: ['#00f5d4', '#00bbf9'] },
};

const drawings: Record<FrameKey, (paint: string) => React.ReactNode> = {
  aurora: (paint) => (
    <>
      <Circle {...ring} r={54} stroke={paint} strokeWidth={6} />
      <Circle
        {...ring}
        r={58}
        stroke={paint}
        strokeWidth={1.5}
        strokeDasharray="10 8"
        opacity={0.7}
      />
    </>
  ),
  ember: (paint) => (
    <>
      <Circle {...ring} r={53} stroke={paint} strokeWidth={5} />
      {around(10).map((at) => (
        <Path
          key={at}
          d={`M${polar(52, at - 6)} Q${polar(60, at)} ${polar(52, at + 6)} Z`}
          fill={paint}
        />
      ))}
    </>
  ),
  frost: (paint) => (
    <>
      <Circle {...ring} r={53} stroke={paint} strokeWidth={4} />
      {around(12).map((at) => (
        <Path
          key={at}
          d={`M${polar(50, at)} L${polar(59, at)} M${polar(56, at - 5)} L${polar(54, at)} L${polar(
            56,
            at + 5,
          )}`}
          fill="none"
          stroke="#e0f7ff"
          strokeWidth={1.6}
          strokeLinecap="round"
        />
      ))}
    </>
  ),
  sakura: () => (
    <>
      <Circle {...ring} r={53} stroke="#ffb3c6" strokeWidth={4} />
      {around(5, 20).map((at) => (
        <G key={at} transform={`translate(${polar(54, at)}) rotate(${at})`}>
          {around(5).map((turn) => (
            <Ellipse
              key={turn}
              cx={0}
              cy={-3.2}
              rx={2.4}
              ry={3.6}
              fill="#ffd6e0"
              transform={`rotate(${turn})`}
            />
          ))}
          <Circle cx={0} cy={0} r={1.4} fill="#ff6b9a" />
        </G>
      ))}
    </>
  ),
  circuit: (paint) => (
    <>
      <Circle {...ring} r={52} stroke="#0b3d5c" strokeWidth={5} />
      <Circle {...ring} r={52} stroke={paint} strokeWidth={2} strokeDasharray="14 10" />
      {around(8, 22.5).map((at) => {
        const [x1, y1] = polar(52, at);
        const [x2, y2] = polar(58, at);
        return (
          <G key={at}>
            <Line x1={x1} y1={y1} x2={x2} y2={y2} stroke="#00f5d4" strokeWidth={1.5} />
            <Circle cx={x2} cy={y2} r={2} fill="#00f5d4" />
          </G>
        );
      })}
    </>
  ),
  laurel: () => (
    <>
      <Path
        d={`M${polar(54, 96)} A54 54 0 0 1 ${polar(54, 250)} M${polar(54, 84)} A54 54 0 0 0 ${polar(
          54,
          -70,
        )}`}
        fill="none"
        stroke="#7a5c00"
        strokeWidth={1.4}
      />
      {[100, 118, 136, 154, 172, 190, 208, 226, 244]
        .flatMap((at) => [
          { at, lean: 30 },
          { at: 180 - at, lean: -30 },
        ])
        .map(({ at, lean }) => {
          const [x, y] = polar(54, at);
          return (
            <Ellipse
              key={at}
              cx={x}
              cy={y}
              rx={2.6}
              ry={6}
              fill="#c9a227"
              stroke="#7a5c00"
              strokeWidth={0.6}
              transform={`rotate(${at + lean} ${x} ${y})`}
            />
          );
        })}
    </>
  ),
};

function FrameArt({ frame }: { frame: FrameKey }) {
  const id = useId().replace(/\W/g, '');
  const colors = gradients[frame];
  return (
    <Svg viewBox="0 0 120 120" width="100%" height="100%">
      {colors && (
        <Defs>
          <LinearGradient
            id={id}
            x1={colors.to[0]}
            y1={colors.to[1]}
            x2={colors.to[2]}
            y2={colors.to[3]}
          >
            {colors.colors.map((color, index) => (
              <Stop key={color} offset={index / (colors.colors.length - 1)} stopColor={color} />
            ))}
          </LinearGradient>
        </Defs>
      )}
      {drawings[frame](`url(#${id})`)}
    </Svg>
  );
}

const useStyles = themed((theme) => ({
  over: { position: 'absolute' },
  fill: StyleSheet.absoluteFill as object,
  name: { color: theme.title, fontSize: 16, fontWeight: '600' },
  bold: { fontWeight: '900' },
  mono: { fontFamily: 'monospace' },
  plate: { opacity: 0.35 },
  mark: { position: 'absolute', fontSize: 14 },
}));
