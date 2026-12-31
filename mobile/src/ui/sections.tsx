import type { ComponentType } from 'react';
import { useTranslation } from 'react-i18next';
import type { IconName } from './Icon';
import { Heading, Row } from './controls';

/**
 * One page of settings. Every area lists its own in `<area>/sections.ts`, under
 * the ids of the web client's settings; the list and the page are shared.
 */
export type Section<P = object> = {
  id: string;
  /** Texts as `namespace:key`. */
  title: string;
  group: string;
  icon: IconName;
  component: ComponentType<P>;
  /** A hook: whether this person gets to see it. The page itself checks it too. */
  useAllowed?: () => boolean;
};

const always = () => true;

function SectionRow({ section, onOpen }: { section: Section<any>; onOpen: (id: string) => void }) {
  const { t } = useTranslation();
  const useAllowed = section.useAllowed ?? always;
  if (!useAllowed()) return null;
  return (
    <Row
      title={t(section.title)}
      icon={section.icon}
      onPress={() => onOpen(section.id)}
      testID={`section-${section.id}`}
    />
  );
}

/** The sections by group, in the order given. */
export function SectionList({
  sections,
  onOpen,
}: {
  sections: Section<any>[];
  onOpen: (id: string) => void;
}) {
  const { t } = useTranslation();
  const groups = [...new Set(sections.map((section) => section.group))];
  return groups.map((group) => (
    <SectionGroup key={group} title={t(group)}>
      {sections
        .filter((section) => section.group === group)
        .map((section) => (
          <SectionRow key={section.id} section={section} onOpen={onOpen} />
        ))}
    </SectionGroup>
  ));
}

function SectionGroup({ title, children }: { title: string; children: React.ReactNode }) {
  return (
    <>
      <Heading>{title}</Heading>
      {children}
    </>
  );
}

/** The page of one section, or nothing where it is not allowed (any more). */
export function SectionPage<P extends object>({ section, ...rest }: { section: Section<P> } & P) {
  const useAllowed = section.useAllowed ?? always;
  const Body = section.component;
  return useAllowed() ? <Body {...(rest as unknown as P)} /> : null;
}
