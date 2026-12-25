import { useEffect, useState } from 'react';
import { StackActions, useNavigation, useRoute, type RouteProp } from '@react-navigation/native';
import { useTranslation } from 'react-i18next';
import { SETTINGS_SECTIONS } from '../../../client/src/components/settings/settingsNavigation';
import type { SettingsTab } from '../../../client/src/stores/settingsStore';
import { preferenceSections } from '../preferences/sections';
import type { Routes } from '../routes';
import { Row } from '../ui/controls';
import { Page } from '../ui/Screen';
import { SectionList, SectionPage, type Section } from '../ui/sections';
import { voiceSections } from '../voice/sections';
import { ExactField, Form, Note } from './parts';
import { accountSections, ownScroll, profilePages, securityPages } from './sections';
import { contains } from '../client/contains';

export const settings: Section[] = [...accountSections, ...preferenceSections, ...voiceSections];
const pages = [...settings, ...securityPages, ...profilePages];

/** The list of settings, or the one the route names. */
export function SettingsScreen() {
  const { t } = useTranslation();
  const navigation = useNavigation();
  const wanted = useRoute<RouteProp<Routes, 'Settings'>>().params?.section;
  const section = pages.find(({ id }) => id === wanted);
  const title = t(section?.title ?? 'settings:title');
  useEffect(() => navigation.setOptions({ title }), [navigation, title]);
  const body = section ? <SectionPage key={section.id} section={section} /> : <AllSettings />;
  return section && ownScroll.has(section.id) ? body : <Page>{body}</Page>;
}

type Hit = { section: Section; title: string; under?: string };

function AllSettings() {
  const { t } = useTranslation();
  const navigation = useNavigation();
  const [query, setQuery] = useState('');
  const open = (id: string) => navigation.dispatch(StackActions.push('Settings', { section: id }));
  const words = query.trim();

  // The web client's list also names what is inside a section; on the phone
  // some of that has a page of its own.
  const hits = settings
    .flatMap((section): Hit[] => [
      { section, title: t(section.title), under: t(section.group) },
      ...(SETTINGS_SECTIONS[section.id as SettingsTab] ?? []).map(({ id, labelKey }) => ({
        section:
          pages.find((page) => page.id === `${section.id}-${id}`) ??
          pages.find((page) => page.id === id) ??
          section,
        title: t(`settings:${labelKey}`),
        under: t(section.title),
      })),
    ])
    .filter(({ title, under }) => contains(`${under} ${title}`, words));

  return (
    <>
      <Form>
        <ExactField
          label={t('settings:searchSettings')}
          value={query}
          onChangeText={setQuery}
          clearButtonMode="while-editing"
          returnKeyType="search"
          testID="settings-search"
        />
        {!!words && !hits.length && <Note>{t('common:noResults')}</Note>}
      </Form>
      {words ? (
        hits.map((hit) => <HitRow key={`${hit.under}/${hit.title}`} {...hit} onOpen={open} />)
      ) : (
        <SectionList sections={settings} onOpen={open} />
      )}
    </>
  );
}

const always = () => true;

function HitRow({ section, title, under, onOpen }: Hit & { onOpen: (id: string) => void }) {
  const useAllowed = section.useAllowed ?? always;
  if (!useAllowed()) return null;
  return (
    <Row
      title={title}
      detail={under}
      icon={section.icon}
      onPress={() => onOpen(section.id)}
      testID={`found-${section.id}`}
    />
  );
}
