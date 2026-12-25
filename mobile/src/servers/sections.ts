import { Permissions } from '../../../client/src/utils/permissions';
import { SoundboardAdmin } from '../voice/soundboard';
import { ApplicationsSection } from './ApplicationsSection';
import { ChannelsSection } from './ChannelSettings';
import { EntranceSection } from './EntranceSection';
import { EmojisSection, StickersSection } from './ExpressionsSection';
import { GeneralSection } from './GeneralSection';
import { InvitesSection } from './InvitesSection';
import { RolesSection } from './RoleSettings';
import type { ServerSection } from './ServerSettingsScreen';
import { allowedWith, managers } from './shared';

const group = 'settings:serverSettings';
const useManager = allowedWith(...managers);

export const serverSections: ServerSection[] = [
  {
    id: 'server-general',
    title: 'settings:general',
    group,
    icon: 'servers',
    component: GeneralSection,
    useAllowed: useManager,
  },
  {
    id: 'channels',
    title: 'settings:channels',
    group,
    icon: 'hash',
    component: ChannelsSection,
    useAllowed: useManager,
  },
  {
    id: 'roles',
    title: 'settings:roles',
    group,
    icon: 'shield',
    component: RolesSection,
    useAllowed: useManager,
  },
  {
    id: 'invites',
    title: 'settings:invites',
    group,
    icon: 'friends',
    component: InvitesSection,
    useAllowed: useManager,
  },
  {
    id: 'emojis',
    title: 'settings:emojis',
    group,
    icon: 'smile',
    component: EmojisSection,
    useAllowed: useManager,
  },
  {
    id: 'stickers',
    title: 'settings:stickers',
    group,
    icon: 'bookmark',
    component: StickersSection,
    useAllowed: useManager,
  },
  {
    id: 'soundboard',
    title: 'soundboard:soundboard',
    group,
    icon: 'speaker',
    component: SoundboardAdmin,
    useAllowed: allowedWith(Permissions.ManageSoundboard),
  },
  {
    id: 'entrance-sounds',
    title: 'settings:serverEntranceSounds',
    group,
    icon: 'music',
    component: EntranceSection,
    useAllowed: allowedWith(Permissions.ManageSoundboard, Permissions.MuteMembers),
  },
  {
    id: 'server-applications',
    title: 'settings:serverApplications.title',
    group,
    icon: 'settings',
    component: ApplicationsSection,
    useAllowed: allowedWith(Permissions.ManageApplications),
  },
];
