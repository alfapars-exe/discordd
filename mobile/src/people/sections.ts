import { useRoute, type RouteProp } from '@react-navigation/native';
import { getSettingsGroups } from '../../../client/src/components/settings/settingsNavigation';
import { hasPermission, Permissions } from '../../../client/src/utils/permissions';
import type { Routes } from '../routes';
import type { ServerSection } from '../servers/ServerSettingsScreen';
import { isOwner, useLoadedMembers, useMe } from './access';
import { BansSection } from './BansSection';
import { MembersSection } from './MembersSection';
import { OwnershipSection } from './OwnershipSection';

function useMine() {
  const { serverId } = useRoute<RouteProp<Routes, 'ServerSettings'>>().params;
  // The rights are not known yet where another server than the active one is opened.
  useLoadedMembers(serverId);
  return useMe(serverId);
}

function useMayManage() {
  const permissions = useMine()?.effective_permissions ?? 0;
  return getSettingsGroups(permissions, false, false, 'server').some(({ items }) =>
    items.some(({ id }) => id === 'members'),
  );
}

/** Members, bans and giving the server away. */
export const peopleSections: ServerSection[] = [
  {
    id: 'members',
    title: 'settings:members',
    group: 'settings:serverSettings',
    icon: 'members',
    component: MembersSection,
    useAllowed: useMayManage,
  },
  {
    id: 'bans',
    title: 'settings:bannedMembers',
    group: 'settings:serverSettings',
    icon: 'lock',
    component: BansSection,
    useAllowed: () => hasPermission(useMine()?.effective_permissions ?? 0, Permissions.BanMembers),
  },
  {
    id: 'ownership',
    title: 'settings:ownership.title',
    group: 'settings:serverSettings',
    icon: 'shield',
    component: OwnershipSection,
    useAllowed: () => isOwner(useMine()),
  },
];
