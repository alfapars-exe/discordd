import { useEffect } from 'react';
import { Text } from 'react-native';
import { useTranslation } from 'react-i18next';
import { useBadgeStore } from '../../../client/src/stores/badgeStore';
import type { UserBadge } from '../../../client/src/types';
import { ListState } from '../inbox/ListState';
import { Heading, Row } from '../ui/controls';
import { Icon } from '../ui/Icon';
import { space, themed } from '../ui/theme';
import { BadgeLook } from './BadgeLook';
import { loadBadges } from './Badges';
import { useChange, useFreshLoad } from './useAdmin';

const MAX = 3;
const NONE: UserBadge[] = [];

/** Gives and takes back badges, up to three for one person. */
export function UserBadges({ userId }: { userId: string }) {
  const styles = useStyles();
  const { t } = useTranslation('common');
  const { loading, failed, reload } = useFreshLoad(loadBadges);
  const { badges, assignBadge, unassignBadge, fetchUserBadges } = useBadgeStore();
  const owned = useBadgeStore((s) => s.userBadgesMap[userId]) ?? NONE;
  const { busy, run } = useChange();

  useEffect(() => void fetchUserBadges(userId), [fetchUserBadges, userId]);

  return (
    <>
      <Heading>{t('assignBadge')}</Heading>
      <Text style={styles.note}>{t('badgeLimitHint', { count: owned.length, max: MAX })}</Text>
      {!badges.length && (
        <ListState
          loading={loading}
          error={failed && t('phone:admin.badgesFailed')}
          empty={t('phone:admin.noBadges')}
          onRetry={() => void reload()}
        />
      )}
      {badges.map((badge) => {
        const has = owned.some((one) => one.badge_id === badge.id);
        const change = has ? unassignBadge : assignBadge;
        return (
          <Row
            key={badge.id}
            title={badge.name}
            detail={has ? t('badgeAssigned') : undefined}
            start={<BadgeLook badge={badge} />}
            end={has ? <Icon name="check" /> : undefined}
            selected={has}
            disabled={busy || (!has && owned.length >= MAX)}
            onPress={() =>
              void run(async () => ({ success: !!(await change(badge.id, userId)) }), {
                failed: 'phone:admin.badgeFailed',
              })
            }
            testID={`user-badge-${badge.id}`}
          />
        );
      })}
    </>
  );
}

const useStyles = themed((theme) => ({
  note: { paddingHorizontal: space[4], color: theme.muted },
}));
