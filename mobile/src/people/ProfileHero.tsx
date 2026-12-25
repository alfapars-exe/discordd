import { Image, Text, View } from 'react-native';
import { useTranslation } from 'react-i18next';
import type { UserBadge, UserProfile } from '../../../client/src/types';
import { useReducedMotion } from '../../../client/src/hooks/useReducedMotion';
import { useAccessibilityStore } from '../../../client/src/stores/accessibilityStore';
import { useUserCosmetics } from '../../../client/src/hooks/useUserCosmetics';
import { nameStyleReadable } from '../../../client/src/utils/cosmeticContrast';
import {
  COSMETIC_FRAME_SCALE,
  frameOf,
  nameStyleOf,
  themeOf,
} from '../../../client/src/utils/cosmetics';
import { resolveAssetUrl } from '../../../client/src/utils/constants';
import { formatDate } from '../../../client/src/utils/dateFormat';
import { Avatar } from '../ui/Avatar';
import { space, type, themed, useCustomColor, useTheme } from '../ui/theme';
import { BadgePill } from './Badges';
import { Gradient } from './Gradient';
import { StatusDot } from './Person';

export type Identity = {
  id: string;
  username: string;
  display_name?: string | null;
  avatar_url?: string | null;
  nickname?: string | null;
  custom_status?: string | null;
  created_at?: string;
};

const SIZE = 88;
const color = /^#[0-9a-f]{6}$/i;

type Props = {
  who: Identity;
  profile?: Partial<UserProfile> | null;
  status: string;
  badges: UserBadge[];
  serverId?: string;
};

/** Banner, picture, name, badges and what they say about themselves. */
export function ProfileHero({ who, profile, status, badges, serverId }: Props) {
  const styles = useStyles();
  const theme = useTheme();
  const { t } = useTranslation('common');
  const still = useReducedMotion();
  const worn = useUserCosmetics(who.id, serverId ?? null);
  const look = themeOf(worn.profile_theme);
  const custom = useCustomColor();
  const styled = useAccessibilityStore((s) => s.showDisplayNameStyles);
  const style = styled ? nameStyleOf(worn.name_style) : null;
  const frame = frameOf(worn.avatar_frame);

  const moving = (animated?: string | null, plain?: string | null) =>
    (!still && animated) || plain || undefined;
  const banner = profile?.banner_url && moving(profile.banner_animated_url, profile.banner_url);
  const accent = color.test(profile?.accent_color ?? '') ? profile!.accent_color! : undefined;
  const ring =
    frame?.kind === 'frame_raster' ? moving(frame.asset.animated_url, frame.asset.url) : undefined;
  const name = who.nickname || who.display_name || who.username;
  const nameColor =
    style && nameStyleReadable(style.stops, theme.background)
      ? custom(style.stops[0]!)
      : theme.title;

  return (
    <View>
      <View
        style={[styles.banner, !!accent && { backgroundColor: custom(accent) }]}
        testID="banner"
      >
        {banner ? (
          <Image
            source={{ uri: resolveAssetUrl(banner) }}
            style={styles.fill}
            testID="banner-picture"
          />
        ) : (
          look && <Gradient colors={look.gradient} angle={look.angle} />
        )}
      </View>
      <View style={styles.picture}>
        <Avatar
          name={name}
          url={moving(profile?.avatar_animated_url, who.avatar_url)}
          size={SIZE}
        />
        {ring && <Image source={{ uri: resolveAssetUrl(ring) }} style={styles.frame} />}
        <View
          accessible
          accessibilityLabel={t(status as 'online')}
          style={styles.status}
          testID="profile-status"
        >
          <StatusDot status={status} size={22} />
        </View>
      </View>
      <View style={styles.body}>
        <Text
          accessibilityRole="header"
          style={[styles.name, { color: nameColor }, style?.font === 'mono' && styles.mono]}
          testID="profile-name"
        >
          {name}
        </Text>
        {name !== who.username && <Text style={styles.quiet}>@{who.username}</Text>}
        {!!who.custom_status && <Text style={styles.text}>{who.custom_status}</Text>}
        {!!who.created_at && (
          <Text style={styles.quiet}>{t('joinedAt', { date: formatDate(who.created_at) })}</Text>
        )}
        {badges.length > 0 && (
          <View style={styles.badges}>
            {badges.map(({ id, badge }) => badge && <BadgePill key={id} badge={badge} />)}
          </View>
        )}
        {!!profile?.pronouns && <Text style={styles.quiet}>{profile.pronouns}</Text>}
        {!!profile?.bio && (
          <>
            <Text accessibilityRole="header" style={styles.about}>
              {t('settings:profileAboutMe')}
            </Text>
            <Text selectable style={styles.text}>
              {profile.bio}
            </Text>
          </>
        )}
      </View>
    </View>
  );
}

const useStyles = themed((theme) => ({
  banner: { height: 120, overflow: 'hidden', backgroundColor: theme.selected },
  fill: { width: '100%', height: '100%' },
  picture: {
    width: SIZE + 8,
    marginTop: -SIZE / 2,
    marginLeft: space[4],
    padding: 4,
    borderRadius: SIZE,
    backgroundColor: theme.background,
  },
  frame: {
    position: 'absolute',
    top: 4 - (SIZE * (COSMETIC_FRAME_SCALE - 1)) / 2,
    left: 4 - (SIZE * (COSMETIC_FRAME_SCALE - 1)) / 2,
    width: SIZE * COSMETIC_FRAME_SCALE,
    height: SIZE * COSMETIC_FRAME_SCALE,
  },
  status: { position: 'absolute', right: 4, bottom: 4 },
  body: { paddingHorizontal: space[4], paddingTop: space[2], gap: space[1] },
  name: { fontSize: type.title.size, fontWeight: '800' },
  mono: { fontFamily: 'monospace' },
  quiet: { color: theme.muted, fontSize: 14 },
  text: { color: theme.text, fontSize: 15 },
  about: { paddingTop: space[2], color: theme.muted, fontSize: 13, fontWeight: '700' },
  badges: { flexDirection: 'row', flexWrap: 'wrap', gap: space[2], paddingVertical: space[1] },
}));
