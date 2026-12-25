import { Children, isValidElement, useEffect, type ComponentType, type ReactElement } from 'react';
import { Image, Text, View } from 'react-native';
import Svg, { Circle, Line, Path, Polygon, Polyline, Rect } from 'react-native-svg';
import { useTranslation } from 'react-i18next';
import type { Badge } from '../../../client/src/types';
import { useUserBadges } from '../../../client/src/hooks/useUserBadges';
import { useBadgeStore } from '../../../client/src/stores/badgeStore';
import { getBadgeIcon } from '../../../client/src/utils/badgeIcons';
import { resolveAssetUrl } from '../../../client/src/utils/constants';
import { Row } from '../ui/controls';
import { Icon } from '../ui/Icon';
import { Sheet } from '../ui/Sheet';
import { space, themed, useTheme } from '../ui/theme';
import { tell, useBusy } from './actions';
import { Gradient } from './Gradient';
import { Note } from './Person';

const parts: Record<string, ComponentType<any>> = {
  path: Path,
  circle: Circle,
  rect: Rect,
  line: Line,
  polygon: Polygon,
  polyline: Polyline,
};

/** The web client draws its badge icons for a browser; the shapes are the same here. */
function BadgeIcon({ badge, size = 14 }: { badge: Badge; size?: number }) {
  if (badge.icon_type === 'custom') {
    return (
      <Image source={{ uri: resolveAssetUrl(badge.icon) }} style={{ width: size, height: size }} />
    );
  }
  const drawing = getBadgeIcon(badge.icon)?.svg as ReactElement<any> | undefined;
  if (!drawing) return null;
  const { children, ...props } = drawing.props;
  return (
    <Svg {...props} width={size} height={size} stroke="#ffffff">
      {Children.map(children, (child) => {
        const Part = isValidElement(child) && parts[child.type as string];
        return Part ? <Part {...(child.props as object)} /> : null;
      })}
    </Svg>
  );
}

export function BadgePill({ badge }: { badge: Badge }) {
  const styles = useStyles();
  return (
    <View accessible accessibilityLabel={badge.name} style={styles.pill}>
      <Gradient colors={[badge.color1, badge.color2 ?? badge.color1]} />
      <BadgeIcon badge={badge} />
      <Text style={styles.pillText}>{badge.name}</Text>
    </View>
  );
}

const MOST = 3;

/** For the people who run HiChat: gives and takes the badges that exist. */
export function BadgeSheet({
  userId,
  name,
  onClose,
}: {
  userId: string;
  name: string;
  onClose: () => void;
}) {
  const { t } = useTranslation('common');
  const theme = useTheme();
  const badges = useBadgeStore((s) => s.badges);
  const loaded = useBadgeStore((s) => s.loaded);
  const held = useUserBadges(userId).map(({ badge_id }) => badge_id);
  const { busy, run } = useBusy();
  useEffect(() => {
    void useBadgeStore.getState().fetchBadges();
  }, []);

  const change = (id: string) => {
    const store = useBadgeStore.getState();
    return held.includes(id)
      ? store.unassignBadge(id, userId)
      : store.assignBadge(id, userId).then(Boolean);
  };
  return (
    <Sheet open onClose={onClose} title={t('assignBadge')}>
      <Note text={t('badgeAssignDesc', { username: name })} />
      {badges.length === 0 && <Note text={loaded ? t('noResults') : t('loading')} />}
      {badges.map((badge) => {
        const has = held.includes(badge.id);
        return (
          <Row
            key={badge.id}
            title={badge.name}
            start={<BadgePill badge={badge} />}
            end={has && <Icon name="check" color={theme.primary} />}
            selected={has}
            disabled={busy || (!has && held.length >= MOST)}
            onPress={() => void run(() => tell(change(badge.id)))}
            testID={`badge-${badge.id}`}
          />
        );
      })}
    </Sheet>
  );
}

const useStyles = themed(() => ({
  pill: {
    overflow: 'hidden',
    flexDirection: 'row',
    alignItems: 'center',
    gap: space[1],
    paddingHorizontal: space[2],
    paddingVertical: 4,
    borderRadius: 12,
  },
  // On the badge's own colours, whatever the theme.
  pillText: { color: '#ffffff', fontSize: 12, fontWeight: '700' },
}));
