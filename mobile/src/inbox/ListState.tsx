import { ActivityIndicator, Text, View } from 'react-native';
import { useTranslation } from 'react-i18next';
import { Button } from '../ui/controls';
import { space, themed, useTheme } from '../ui/theme';

type Props = {
  loading: boolean;
  /** What went wrong, if anything did. */
  error?: string | false | null;
  empty: string;
  onRetry?: () => void;
};

/** What a list shows in place of rows. */
export function ListState({ loading, error, empty, onRetry }: Props) {
  const styles = useStyles();
  const theme = useTheme();
  const { t } = useTranslation('chat');
  if (loading) {
    return (
      <View style={styles.box}>
        <ActivityIndicator color={theme.primary} />
      </View>
    );
  }
  return (
    <View style={styles.box}>
      <Text accessibilityRole={error ? 'alert' : undefined} style={styles.text}>
        {error || empty}
      </Text>
      {!!error && onRetry && (
        <Button title={t('reminderRetry')} kind="plain" onPress={onRetry} testID="retry" />
      )}
    </View>
  );
}

const useStyles = themed((theme) => ({
  box: { padding: space[5], gap: space[3], alignItems: 'center' },
  text: { color: theme.muted, fontSize: 16, textAlign: 'center' },
}));
