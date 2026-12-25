import { StyleSheet, Text } from 'react-native';
import { useTranslation } from 'react-i18next';
import { Page } from './Screen';
import { space, theme } from './theme';

/** Holds the place of a page that is not on the phone yet. */
export function Soon() {
  const { t } = useTranslation('common');
  return (
    <Page>
      <Text style={styles.text}>{t('loading')}</Text>
    </Page>
  );
}

const styles = StyleSheet.create({
  text: { padding: space[5], color: theme.muted, textAlign: 'center' },
});
