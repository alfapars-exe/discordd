import { Text, View } from 'react-native';
import { useTranslation } from 'react-i18next';
import { useAccessibilityStore } from '../../../client/src/stores/accessibilityStore';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { useTimeFormatStore } from '../../../client/src/stores/timeFormatStore';
import { formatTime } from '../../../client/src/utils/dateFormat';
import { Avatar } from '../ui/Avatar';
import { Heading } from '../ui/controls';
import { radius, saturate, space, themed } from '../ui/theme';

/** The colour of a role is the server's own, not the theme's. */
const ROLE = '#57f287';
const spread = { compact: 0.85, default: 1, cozy: 1.15 };

/** Two sample messages that follow every choice at once. */
export function Preview() {
  const styles = useStyles();
  const { t } = useTranslation('settings');
  const user = useAuthStore((s) => s.user);
  const choices = useAccessibilityStore();
  const { chatFontSize, density, messageGroupGapPx, messageStyle, officialMessageStyle } = choices;
  const name = user?.display_name || user?.username || t('acc.previewIdentity');
  const text = [styles.text, { fontSize: chatFontSize }];
  const padding = space[3] * spread[density];
  const picture = messageStyle === 'default' && (
    <Avatar name={name} url={user?.avatar_url} size={36} />
  );
  return (
    <>
      <Heading>{t('acc.preview')}</Heading>
      <View style={[styles.box, { padding, gap: messageGroupGapPx }]} testID="preview">
        <View style={styles.message}>
          {picture}
          <View style={styles.grow}>
            <Author name={name} />
            <Text style={text} testID="preview-text">
              {t('acc.previewMsg1')}
            </Text>
          </View>
        </View>
        <View
          style={[
            styles.message,
            officialMessageStyle !== 'default' && styles.official,
            officialMessageStyle === 'prominent' && styles.prominent,
          ]}
          testID="preview-official"
        >
          {picture}
          <View style={styles.grow}>
            <Author name={name} />
            <Text style={text}>
              {t('acc.previewMsg2')}{' '}
              <Text
                style={[styles.link, choices.alwaysUnderlineLinks && styles.underlined]}
                testID="preview-link"
              >
                https://example.com
              </Text>
            </Text>
          </View>
        </View>
      </View>
    </>
  );
}

function Author({ name }: { name: string }) {
  const styles = useStyles();
  const { roleColorMode, saturateCustomColors, saturation, showDisplayNameStyles } =
    useAccessibilityStore();
  useTimeFormatStore((s) => s.timeFormat); // read by formatTime()
  const color = saturateCustomColors ? saturate(ROLE, saturation) : ROLE;
  const colored = showDisplayNameStyles && roleColorMode === 'names';
  return (
    <View style={styles.head}>
      {roleColorMode === 'dots' && (
        <View style={[styles.dot, { backgroundColor: color }]} testID="preview-dot" />
      )}
      <Text style={[styles.author, colored && { color }]} testID="preview-author">
        {name}
      </Text>
      <Text style={styles.time} testID="preview-time">
        {formatTime('2026-01-01T21:38:00')}
      </Text>
    </View>
  );
}

const useStyles = themed((theme) => ({
  box: {
    marginHorizontal: space[4],
    borderRadius: radius.panel,
    borderWidth: 1,
    borderColor: theme.border,
    backgroundColor: theme.surface,
  },
  message: { flexDirection: 'row', gap: space[3] },
  official: { paddingLeft: space[2], borderLeftWidth: 3, borderLeftColor: theme.border },
  prominent: { borderLeftColor: theme.primary, backgroundColor: theme.selected },
  grow: { flex: 1 },
  head: { flexDirection: 'row', alignItems: 'center', gap: space[2] },
  dot: { width: 8, height: 8, borderRadius: 4 },
  author: { flexShrink: 1, color: theme.title, fontWeight: '700' },
  time: { color: theme.muted, fontSize: 12 },
  text: { color: theme.text },
  link: { color: theme.primary },
  underlined: { textDecorationLine: 'underline' },
}));
