/** What a cosmetic item looks like. */
import { useEffect, useId, useState, type ReactNode } from 'react';
import { Animated, Easing, Image, StyleSheet, Text, View, type TextStyle } from 'react-native';
import Svg, {
  Circle,
  Defs,
  Ellipse,
  G,
  Line,
  LinearGradient,
  Path,
  Pattern,
  Rect,
  Stop,
} from 'react-native-svg';
import { useReducedMotion } from '../../../../client/src/hooks/useReducedMotion';
import { useThemeBackground } from '../../../../client/src/hooks/useThemeBackground';
import type {
  EquippedCosmetic,
  FrameKey,
  NameplatePattern,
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

type AvatarProps = {
  name: string;
  url?: string | null;
  /** The moving picture, for whoever chose to see those always. */
  animatedUrl?: string | null;
  size: number;
  frame?: EquippedCosmetic;
  /** Frames move on an open profile, never in a list. */
  moving?: boolean;
};

export function FramedAvatar({ name, url, animatedUrl, size, frame, moving }: AvatarProps) {
  const styles = useStyles();
  const still = useReducedMotion() || !moving;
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
        <Avatar name={name} url={url} animatedUrl={animatedUrl} size={size} />
      )}
      {drawn && (
        <View pointerEvents="none" style={[styles.over, around]} testID="frame">
          {drawn.kind === 'frame_svg' ? (
            <FrameArt frame={drawn.asset.frame} moving={!still && frame?.animated} />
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

/** What is over a nameplate: the size of a tile and its drawing. */
const tiles: Record<NameplatePattern, [size: number, drawing: ReactNode][]> = {
  none: [],
  dots: [[8, <Circle key="dot" cx={4} cy={4} r={1.3} fill="#ffffff" opacity={0.35} />]],
  stripes: [[9, <Rect key="stripe" width={3} height={9} fill="#ffffff" opacity={0.18} />]],
  grain: [
    [3, <Circle key="light" cx={1.5} cy={1.5} r={0.8} fill="#ffffff" opacity={0.16} />],
    [5, <Circle key="dark" cx={2.5} cy={2.5} r={0.8} fill="#000000" opacity={0.2} />],
  ],
};
/** Keeps the words readable on a bright plate. */
const shade = gradient(['rgba(0,0,0,0.35)', 'rgba(0,0,0,0.1)'], 90);

/** Behind the content of a row, which has to be its parent. */
export function Nameplate({ item }: Item) {
  const styles = useStyles();
  const id = useId().replace(/\W/g, '');
  const asset = nameplateOf(item);
  if (!asset) return null;
  return (
    <View
      pointerEvents="none"
      style={[styles.over, styles.fill, styles.plate, gradient(asset.stops, asset.angle)]}
      testID="nameplate"
    >
      {tiles[asset.pattern].map(([size, drawing]) => (
        <View key={size} style={[styles.over, styles.fill]} testID={`pattern-${asset.pattern}`}>
          <Svg width="100%" height="100%">
            <Defs>
              <Pattern
                id={`${id}${size}`}
                width={size}
                height={size}
                patternUnits="userSpaceOnUse"
                patternTransform={asset.pattern === 'stripes' ? 'rotate(-45)' : undefined}
              >
                {drawing}
              </Pattern>
            </Defs>
            <Rect width="100%" height="100%" fill={`url(#${id}${size})`} />
          </Svg>
        </View>
      ))}
      <View style={[styles.over, styles.fill, shade]} />
    </View>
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

type Drawing = {
  still?: (paint: string) => ReactNode;
  /** The part that turns or flickers, and how long once takes. */
  moving?: { how: 'turn' | 'flicker'; ms: number; draw: (paint: string) => ReactNode };
};

const drawings: Record<FrameKey, Drawing> = {
  aurora: {
    moving: {
      how: 'turn',
      ms: 8000,
      draw: (paint) => (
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
    },
  },
  ember: {
    still: (paint) => <Circle {...ring} r={53} stroke={paint} strokeWidth={5} />,
    moving: {
      how: 'flicker',
      ms: 1200,
      draw: (paint) =>
        around(10).map((at) => (
          <Path
            key={at}
            d={`M${polar(52, at - 6)} Q${polar(60, at)} ${polar(52, at + 6)} Z`}
            fill={paint}
          />
        )),
    },
  },
  frost: {
    still: (paint) => (
      <>
        <Circle {...ring} r={53} stroke={paint} strokeWidth={4} />
        {around(12).map((at) => (
          <Path
            key={at}
            d={`M${polar(50, at)} L${polar(59, at)} M${polar(56, at - 5)} L${polar(
              54,
              at,
            )} L${polar(56, at + 5)}`}
            fill="none"
            stroke="#e0f7ff"
            strokeWidth={1.6}
            strokeLinecap="round"
          />
        ))}
      </>
    ),
  },
  sakura: {
    still: () => (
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
  },
  circuit: {
    still: () => (
      <>
        <Circle {...ring} r={52} stroke="#0b3d5c" strokeWidth={5} />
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
    moving: {
      how: 'turn',
      ms: 16000,
      draw: (paint) => (
        <Circle {...ring} r={52} stroke={paint} strokeWidth={2} strokeDasharray="14 10" />
      ),
    },
  },
  laurel: {
    still: () => (
      <>
        <Path
          d={`M${polar(54, 96)} A54 54 0 0 1 ${polar(54, 250)} M${polar(
            54,
            84,
          )} A54 54 0 0 0 ${polar(54, -70)}`}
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
  },
};

function FrameArt({ frame, moving }: { frame: FrameKey; moving?: boolean }) {
  const { still, moving: part } = drawings[frame];
  return (
    <>
      <Layer frame={frame}>
        {(paint) => (
          <>
            {still?.(paint)}
            {!moving && part?.draw(paint)}
          </>
        )}
      </Layer>
      {moving && part && (
        <Moving how={part.how} ms={part.ms}>
          <Layer frame={frame}>{part.draw}</Layer>
        </Moving>
      )}
    </>
  );
}

type MovingProps = { how: 'turn' | 'flicker'; ms: number; children: ReactNode };

function Moving({ how, ms, children }: MovingProps) {
  const styles = useStyles();
  const [part] = useState(() => new Animated.Value(0));
  const turns = how === 'turn';
  useEffect(() => {
    const go = (toValue: number) =>
      Animated.timing(part, {
        toValue,
        duration: ms,
        easing: turns ? Easing.linear : Easing.inOut(Easing.ease),
        useNativeDriver: true,
      });
    const loop = Animated.loop(turns ? go(1) : Animated.sequence([go(1), go(0)]));
    loop.start();
    return () => loop.stop();
  }, [part, turns, ms]);
  const rotate = part.interpolate({ inputRange: [0, 1], outputRange: ['0deg', '360deg'] });
  const opacity = part.interpolate({ inputRange: [0, 1], outputRange: [0.55, 1] });
  return (
    <Animated.View
      style={[styles.over, styles.fill, turns ? { transform: [{ rotate }] } : { opacity }]}
      testID="frame-moving"
    >
      {children}
    </Animated.View>
  );
}

function Layer({ frame, children }: { frame: FrameKey; children: (paint: string) => ReactNode }) {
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
      {children(`url(#${id})`)}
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
