import { useEffect } from 'react';
import { Text, View } from 'react-native';
import { StackActions, useNavigation, useRoute, type RouteProp } from '@react-navigation/native';
import { useTranslation } from 'react-i18next';
import { getAuthGeneration } from '../../../client/src/api/client';
import { useAuthStore } from '../../../client/src/stores/authStore';
import type { Routes } from '../routes';
import { Page } from '../ui/Screen';
import { SectionList } from '../ui/sections';
import { space, themed } from '../ui/theme';
import { adminSections } from './sections';

export function AdminScreen() {
  const styles = useStyles();
  const { t } = useTranslation();
  const navigation = useNavigation();
  const { section: wanted, id } = useRoute<RouteProp<Routes, 'Admin'>>().params ?? {};
  const allowed = useAuthStore((s) => s.user?.is_platform_admin === true);
  const account = useAuthStore((s) => `${s.user?.id}:${getAuthGeneration()}`);
  const section = adminSections.find((one) => one.id === wanted);
  const title = t(section?.title ?? 'settings:platformSettings');
  useEffect(() => navigation.setOptions({ title }), [navigation, title]);

  if (!allowed) {
    return (
      <View style={styles.screen}>
        <Text accessibilityRole="alert" style={styles.text} testID="admin-no-access">
          {t('phone:admin.noAccess')}
        </Text>
      </View>
    );
  }
  if (!section) {
    return (
      <Page>
        <SectionList
          sections={adminSections}
          onOpen={(next) => navigation.dispatch(StackActions.push('Admin', { section: next }))}
        />
      </Page>
    );
  }
  const Body = section.component;
  return (
    <View key={account} style={styles.screen}>
      <Body id={id} />
    </View>
  );
}

const useStyles = themed((theme) => ({
  screen: { flex: 1, backgroundColor: theme.background },
  text: { padding: space[5], color: theme.text, fontSize: 16, textAlign: 'center' },
}));
