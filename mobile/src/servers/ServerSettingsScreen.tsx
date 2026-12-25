import { StackActions, useNavigation, useRoute, type RouteProp } from '@react-navigation/native';
import { useTranslation } from 'react-i18next';
import { peopleSections } from '../people/sections';
import type { Routes } from '../routes';
import { Page } from '../ui/Screen';
import { SectionList, SectionPage, type Section } from '../ui/sections';
import { serverSections } from './sections';
import { Notice, ServerPage, useTitle } from './shared';

export type ServerSection = Section<{ serverId: string }>;
const sections: ServerSection[] = [...serverSections, ...peopleSections];
const always = () => true;

/** The settings of one server, or the section the route names. */
export function ServerSettingsScreen() {
  const { t } = useTranslation();
  const navigation = useNavigation();
  const { serverId, section: wanted } = useRoute<RouteProp<Routes, 'ServerSettings'>>().params;
  const section = sections.find(({ id }) => id === wanted);
  useTitle(t(section?.title ?? 'settings:serverSettings'));
  return (
    <ServerPage serverId={serverId}>
      <Page>
        {section ? (
          <OpenSection key={section.id} section={section} serverId={serverId} />
        ) : (
          <SectionList
            sections={sections}
            onOpen={(id) =>
              navigation.dispatch(StackActions.push('ServerSettings', { serverId, section: id }))
            }
          />
        )}
      </Page>
    </ServerPage>
  );
}

function OpenSection({ section, serverId }: { section: ServerSection; serverId: string }) {
  const { t } = useTranslation('settings');
  const useAllowed = section.useAllowed ?? always;
  return useAllowed() ? (
    <SectionPage section={section} serverId={serverId} />
  ) : (
    <Notice text={t('noPermission')} />
  );
}
