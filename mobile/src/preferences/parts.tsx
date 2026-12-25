import { useState } from 'react';
import { Text, View } from 'react-native';
import { StackActions, useNavigation } from '@react-navigation/native';
import { useTranslation } from 'react-i18next';
import { usePreferencesStore } from '../../../client/src/stores/preferencesStore';
import { Button, Heading, Row } from '../ui/controls';
import { Icon } from '../ui/Icon';
import { space, themed } from '../ui/theme';

/** A paragraph between the rows, such as what a choice means. */
export function Note({
  children,
  problem,
  testID,
}: {
  children: string;
  problem?: boolean;
  testID?: string;
}) {
  const styles = useStyles();
  return (
    <Text
      accessibilityRole={problem ? 'alert' : undefined}
      style={[styles.note, problem && styles.problem]}
      testID={testID}
    >
      {children}
    </Text>
  );
}

/** Fields and buttons with the margins of the rows. */
export function Form({ children }: { children: React.ReactNode }) {
  return <View style={useStyles().form}>{children}</View>;
}

/** Whether the choices on this page have reached the account. */
export function SyncStatus() {
  const { t } = useTranslation('settings');
  const status = usePreferencesStore((s) => s.syncStatus);
  const error = usePreferencesStore((s) => s.syncError);
  const retry = usePreferencesStore((s) => s.retrySync);
  const legacy = usePreferencesStore((s) => s.legacyImportAvailable);
  const importLegacy = usePreferencesStore((s) => s.importLegacyPreferences);
  const [importing, setImporting] = useState(false);
  const [importFailed, setImportFailed] = useState(false);
  const failed = status === 'error';
  const otherAccount = failed && error === 'preferences_account_mismatch';
  const text = otherAccount
    ? 'accountChanged'
    : failed && error === 'preferences_apply_failed'
    ? 'applyError'
    : status;

  const bringOver = async () => {
    setImporting(true);
    const done = await importLegacy().catch(() => false);
    setImporting(false);
    setImportFailed(!done);
  };

  return (
    <>
      {status !== 'idle' && (
        <Note problem={failed} testID="sync-status">
          {t(`preferencesSync.${text}`)}
        </Note>
      )}
      {failed && (
        <Form>
          <Button
            title={t('preferencesSync.retry')}
            kind="plain"
            onPress={() => void retry().catch(() => {})}
            testID="sync-retry"
          />
        </Form>
      )}
      {legacy && !otherAccount && (
        <>
          <Note>{t('preferencesSync.legacyDescription')}</Note>
          <Form>
            <Button
              title={t('preferencesSync.importLegacy')}
              kind="plain"
              busy={importing}
              onPress={bringOver}
              testID="sync-import"
            />
          </Form>
          {importFailed && <Note problem>{t('preferencesSync.legacyError')}</Note>}
        </>
      )}
    </>
  );
}

const related = {
  accessibility: { title: 'accessibility', detail: 'workspace.accessibilityDescription' },
  appearance: { title: 'appearance', detail: 'workspace.appearanceDescription' },
  'activity-privacy': { title: 'activityPrivacyTitle', detail: 'activityPrivacyMasterHint' },
  'registered-games': { title: 'registeredGamesTitle', detail: 'activityPrivacyLocalNotice' },
};

/** The way to a page that belongs to this one. */
export function Related({ section }: { section: keyof typeof related }) {
  const { t } = useTranslation('settings');
  const navigation = useNavigation();
  const { title, detail } = related[section];
  return (
    <>
      <Heading>{t('workspace.related')}</Heading>
      <Row
        title={t(title)}
        detail={t(detail)}
        end={<Icon name="forward" />}
        onPress={() => navigation.dispatch(StackActions.push('Settings', { section }))}
        testID={`related-${section}`}
      />
    </>
  );
}

const useStyles = themed((theme) => ({
  note: {
    paddingHorizontal: space[4],
    paddingVertical: space[2],
    color: theme.muted,
    fontSize: 14,
  },
  problem: { color: theme.danger },
  form: { paddingHorizontal: space[4], paddingVertical: space[2], gap: space[3] },
}));
