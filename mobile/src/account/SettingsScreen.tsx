import { useEffect } from 'react';
import { StackActions, useNavigation, useRoute, type RouteProp } from '@react-navigation/native';
import { useTranslation } from 'react-i18next';
import { preferenceSections } from '../preferences/sections';
import type { Routes } from '../routes';
import { Page } from '../ui/Screen';
import { SectionList, SectionPage, type Section } from '../ui/sections';
import { accountSections } from './sections';

export const settings: Section[] = [...accountSections, ...preferenceSections];

/** The list of settings, or the one the route names. */
export function SettingsScreen() {
  const { t } = useTranslation();
  const navigation = useNavigation();
  const wanted = useRoute<RouteProp<Routes, 'Settings'>>().params?.section;
  const section = settings.find(({ id }) => id === wanted);
  const title = t(section?.title ?? 'settings:title');
  useEffect(() => navigation.setOptions({ title }), [navigation, title]);
  return (
    <Page>
      {section ? (
        <SectionPage key={section.id} section={section} />
      ) : (
        <SectionList
          sections={settings}
          onOpen={(id) => navigation.dispatch(StackActions.push('Settings', { section: id }))}
        />
      )}
    </Page>
  );
}
