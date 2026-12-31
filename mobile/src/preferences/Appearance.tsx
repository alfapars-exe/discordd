import { Pressable, Text, View } from 'react-native';
import { useTranslation } from 'react-i18next';
import { useReducedMotion } from '../../../client/src/hooks/useReducedMotion';
import { useSettingsStore } from '../../../client/src/stores/settingsStore';
import { useTimeFormatStore } from '../../../client/src/stores/timeFormatStore';
import { THEME_ORDER, THEMES } from '../../../client/src/styles/themes';
import { Heading, SwitchRow } from '../ui/controls';
import { Icon } from '../ui/Icon';
import { SelectRow } from '../ui/inputs';
import { radius, space, target, themed, useTheme } from '../ui/theme';
import { useAccountChoice } from './account';
import { Note, Related, SyncStatus } from './parts';
import { Preview } from './Preview';

export function Appearance() {
  const { t, i18n } = useTranslation('settings');
  const { saving, save } = useAccountChoice();
  const timeFormat = useTimeFormatStore((s) => s.timeFormat);
  const setTimeFormat = useTimeFormatStore((s) => s.setTimeFormat);
  const avatars = useSettingsStore((s) => s.avatarAnimation);
  const setAvatars = useSettingsStore((s) => s.setAvatarAnimation);
  const still = useReducedMotion();
  return (
    <>
      <SyncStatus />
      <Preview />
      <Heading>{t('themeTitle')}</Heading>
      <Note>{t('themeDescription')}</Note>
      <Themes />
      <Heading>{t('language')}</Heading>
      <SelectRow
        title={t('language')}
        value={i18n.language === 'en' ? 'en' : 'tr'}
        choices={[
          { value: 'tr', title: t('turkish') },
          { value: 'en', title: t('english') },
        ]}
        disabled={saving}
        onChange={(language) => void save({ language })}
        testID="language"
      />
      <SelectRow
        title={t('timeFormat')}
        value={timeFormat}
        choices={[
          { value: 'auto', title: t('timeFormatAuto') },
          { value: '12', title: t('timeFormat12') },
          { value: '24', title: t('timeFormat24') },
        ]}
        onChange={setTimeFormat}
        testID="time-format"
      />
      <Heading>{t('avatarAnimationMode')}</Heading>
      <SwitchRow
        title={t('avatarAnimationAlways')}
        detail={still ? t('phone:preferences.avatarsStill') : undefined}
        value={avatars === 'always'}
        onChange={(always) => setAvatars(always ? 'always' : 'hover')}
        testID="avatar-animation"
      />
      <Related section="accessibility" />
    </>
  );
}

function Themes() {
  const styles = useStyles();
  const theme = useTheme();
  const { t } = useTranslation('settings');
  const chosen = useSettingsStore((s) => s.themeId);
  const setTheme = useSettingsStore((s) => s.setTheme);
  return (
    <View accessibilityRole="radiogroup">
      {THEME_ORDER.map((id) => {
        const { nameKey, descKey, swatches } = THEMES[id];
        const selected = id === chosen;
        return (
          <Pressable
            key={id}
            accessibilityRole="radio"
            accessibilityLabel={`${t(nameKey)}, ${t(descKey)}`}
            accessibilityState={{ checked: selected }}
            onPress={() => setTheme(id)}
            style={styles.theme}
            testID={`theme-${id}`}
          >
            <View style={styles.swatches}>
              {swatches.map((color, index) => (
                <View key={index} style={[styles.swatch, { backgroundColor: color }]} />
              ))}
            </View>
            <View style={styles.grow}>
              <Text style={styles.name}>{t(nameKey)}</Text>
              <Text style={styles.detail}>{t(descKey)}</Text>
            </View>
            {selected && <Icon name="check" color={theme.primary} />}
          </Pressable>
        );
      })}
    </View>
  );
}

const useStyles = themed((theme) => ({
  theme: {
    minHeight: target.touch,
    flexDirection: 'row',
    alignItems: 'center',
    gap: space[3],
    paddingHorizontal: space[4],
    paddingVertical: space[2],
  },
  swatches: {
    overflow: 'hidden',
    flexDirection: 'row',
    borderRadius: radius.control,
    borderWidth: 1,
    borderColor: theme.border,
  },
  swatch: { width: 14, height: 32 },
  grow: { flex: 1 },
  name: { color: theme.title, fontSize: 16 },
  detail: { color: theme.muted, fontSize: 13 },
}));
