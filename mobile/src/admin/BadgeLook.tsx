import { Children, type ComponentType, type ReactElement } from 'react';
import { Image, StyleSheet, Text, View } from 'react-native';
import Svg, {
  Circle,
  Defs,
  Line,
  LinearGradient,
  Path,
  Polygon,
  Polyline,
  Rect,
  Stop,
} from 'react-native-svg';
import type { Badge } from '../../../client/src/types';
import { getBadgeIcon } from '../../../client/src/utils/badgeIcons';
import { assetSource } from '../client/assets';
import { space } from '../ui/theme';

const SHAPES: Record<string, ComponentType<object>> = {
  circle: Circle,
  line: Line,
  path: Path,
  polygon: Polygon,
  polyline: Polyline,
  rect: Rect,
};

/** The web's own drawing of a ready-made icon, with the phone's shapes. */
export function BadgeIcon({
  name,
  color,
  size = 16,
}: {
  name: string;
  color: string;
  size?: number;
}) {
  const drawing = getBadgeIcon(name)?.svg as ReactElement<{ children: ReactElement<object>[] }>;
  if (!drawing) return null;
  const { children, ...look } = drawing.props;
  return (
    <Svg {...look} width={size} height={size} color={color}>
      {Children.map(children, (shape) => {
        const Shape = SHAPES[shape.type as string];
        return Shape && <Shape {...shape.props} />;
      })}
    </Svg>
  );
}

type Look = Pick<Badge, 'name' | 'icon' | 'icon_type' | 'color1' | 'color2'>;

/** A badge as people see it next to a name. */
export function BadgeLook({ badge }: { badge: Look }) {
  const { name, icon, icon_type, color1, color2 } = badge;
  return (
    <View style={[styles.badge, { backgroundColor: color1 }]}>
      {color2 && (
        <Svg style={StyleSheet.absoluteFill}>
          <Defs>
            <LinearGradient id="colors" x1="0" y1="0" x2="1" y2="1">
              <Stop offset="0" stopColor={color1} />
              <Stop offset="1" stopColor={color2} />
            </LinearGradient>
          </Defs>
          <Rect width="100%" height="100%" fill="url(#colors)" />
        </Svg>
      )}
      {icon_type === 'builtin' ? (
        <BadgeIcon name={icon} color="#fff" />
      ) : (
        <Image accessibilityIgnoresInvertColors source={assetSource(icon)} style={styles.icon} />
      )}
      <Text style={styles.name}>{name}</Text>
    </View>
  );
}

// White on the badge's own colours, in both themes.
const styles = StyleSheet.create({
  badge: {
    flexDirection: 'row',
    alignItems: 'center',
    alignSelf: 'flex-start',
    gap: space[1],
    paddingHorizontal: space[2],
    paddingVertical: space[1],
    borderRadius: 999,
    overflow: 'hidden',
  },
  icon: { width: 16, height: 16 },
  name: { color: '#fff', fontWeight: '600' },
});
