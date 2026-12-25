import { Text, View } from 'react-native';
import { useTranslation } from 'react-i18next';
import { IconButton } from '../ui/controls';
import { space, themed } from '../ui/theme';

export const PAGE_SIZE = 50;

type Props = { page: number; total: number; onChange: (page: number) => void };

/** The page before and after, when the server has more than one. */
export function Pager({ page, total, onChange }: Props) {
  const styles = useStyles();
  const { t } = useTranslation('settings');
  const pages = Math.ceil(total / PAGE_SIZE);
  if (pages < 2) return null;
  return (
    <View style={styles.pager}>
      <IconButton
        icon="back"
        label={t('phone:admin.pageBefore')}
        disabled={page === 0}
        onPress={() => onChange(page - 1)}
        testID="page-before"
      />
      <Text style={styles.text}>{t('platformLogsPage', { current: page + 1, total: pages })}</Text>
      <IconButton
        icon="forward"
        label={t('phone:admin.pageAfter')}
        disabled={page >= pages - 1}
        onPress={() => onChange(page + 1)}
        testID="page-after"
      />
    </View>
  );
}

const useStyles = themed((theme) => ({
  pager: { flexDirection: 'row', alignItems: 'center', justifyContent: 'center', gap: space[3] },
  text: { color: theme.text },
}));
