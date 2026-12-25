import { Image, Text, View } from 'react-native';
import { useTranslation } from 'react-i18next';
import { useReducedMotion } from '../../../../client/src/hooks/useReducedMotion';
import { useAccessibilityStore } from '../../../../client/src/stores/accessibilityStore';
import type { CosmeticSlots } from '../../../../client/src/types/cosmetics';
import { themeOf } from '../../../../client/src/utils/cosmetics';
import { radius, space, themed, useCustomColor, useTheme } from '../../ui/theme';
import { Effect, FramedAvatar, gradient, picture, StyledName } from './art';

type Props = {
  username: string;
  displayName?: string | null;
  avatarUrl?: string | null;
  animatedAvatarUrl?: string | null;
  bannerUrl?: string | null;
  animatedBannerUrl?: string | null;
  accentColor?: string | null;
  bio?: string | null;
  pronouns?: string | null;
  customStatus?: string | null;
  cosmetics?: CosmeticSlots;
};

const AVATAR = 80;

/** One's own profile as others see it, with what is not saved yet. */
export function ProfileCard({ username, cosmetics = {}, ...profile }: Props) {
  const { t } = useTranslation('settings');
  const styles = useStyles();
  const colors = useTheme();
  const custom = useCustomColor();
  const styled = useAccessibilityStore((s) => s.showDisplayNameStyles);
  const still = useReducedMotion();
  const displayName = profile.displayName?.trim();
  const name = displayName || username;
  const theme = themeOf(cosmetics.profile_theme);
  const banner = (!still && profile.animatedBannerUrl) || profile.bannerUrl;
  const bio = profile.bio?.trim();
  return (
    <View style={styles.card} testID="profile-card">
      <View style={styles.hero}>
        {banner ? (
          <Image
            accessibilityIgnoresInvertColors
            source={picture(banner)}
            style={styles.banner}
            testID="profile-card-banner"
          />
        ) : (
          <View
            style={[
              styles.banner,
              theme
                ? gradient(theme.gradient.map(custom), theme.angle)
                : {
                    backgroundColor: profile.accentColor
                      ? custom(profile.accentColor)
                      : colors.selected,
                  },
            ]}
          />
        )}
        <Effect item={cosmetics.profile_effect} />
        <View style={styles.avatar}>
          <FramedAvatar
            moving
            name={name}
            url={(!still && profile.animatedAvatarUrl) || profile.avatarUrl}
            size={AVATAR}
            frame={cosmetics.avatar_frame}
          />
        </View>
      </View>
      <View style={styles.body}>
        <StyledName
          name={name}
          item={styled ? cosmetics.name_style : undefined}
          style={styles.name}
        />
        {!!displayName && <Text style={styles.quiet}>@{username}</Text>}
        {!!profile.customStatus && <Text style={styles.text}>{profile.customStatus}</Text>}
        {!!profile.pronouns?.trim() && <Text style={styles.quiet}>{profile.pronouns.trim()}</Text>}
        {!!bio && (
          <>
            <Text style={styles.about}>{t('profileAboutMe')}</Text>
            <Text style={styles.text}>{bio}</Text>
          </>
        )}
      </View>
    </View>
  );
}

const useStyles = themed((theme) => ({
  card: { overflow: 'hidden', borderRadius: radius.panel, backgroundColor: theme.raised },
  hero: { paddingBottom: AVATAR / 2 },
  // The server cuts banners to this shape.
  banner: { width: '100%', aspectRatio: 5 / 2, resizeMode: 'cover' },
  avatar: {
    position: 'absolute',
    bottom: 0,
    left: space[4],
    borderWidth: 4,
    borderColor: theme.raised,
    borderRadius: AVATAR,
    backgroundColor: theme.raised,
  },
  body: { padding: space[4], gap: space[1] },
  name: { fontSize: 20, fontWeight: '800' },
  quiet: { color: theme.muted, fontSize: 14 },
  text: { color: theme.text, fontSize: 15 },
  about: { marginTop: space[2], color: theme.muted, fontSize: 13, fontWeight: '700' },
}));
