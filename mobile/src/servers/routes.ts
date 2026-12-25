import type { Page } from '../routes';
import { AddServerScreen } from './AddServerScreen';
import { AuditScreen } from './AuditScreen';
import { CategorySettingsScreen, ChannelSettingsScreen, NewChannelScreen } from './ChannelSettings';
import { EventFormScreen } from './EventFormScreen';
import { EventsScreen } from './EventsScreen';
import { InviteFriendsScreen } from './InviteFriendsScreen';
import { InviteScreen } from './InviteScreen';
import { RoleScreen } from './RoleSettings';
import { ServerSettingsScreen } from './ServerSettingsScreen';

export type ServerRoutes = {
  ServerSettings: { serverId: string; section?: string };
  ChannelSettings: { serverId: string; channelId: string };
  CategorySettings: { serverId: string; categoryId: string };
  NewChannel: { serverId: string; categoryId?: string };
  RoleSettings: { serverId: string; roleId: string };
  AddServer: undefined;
  Invite: { code: string };
  InviteFriends: { serverId: string; channelId?: string };
  ServerEvents: { serverId: string; eventId?: string };
  EventForm: { serverId: string; eventId?: string };
  AuditLog: { serverId?: string; channelId: string; name: string };
};

export const serverPages: Page[] = [
  { name: 'ServerSettings', component: ServerSettingsScreen },
  { name: 'ChannelSettings', component: ChannelSettingsScreen },
  { name: 'CategorySettings', component: CategorySettingsScreen },
  { name: 'NewChannel', component: NewChannelScreen },
  { name: 'RoleSettings', component: RoleScreen },
  { name: 'AddServer', component: AddServerScreen },
  { name: 'Invite', component: InviteScreen },
  { name: 'InviteFriends', component: InviteFriendsScreen },
  { name: 'ServerEvents', component: EventsScreen },
  { name: 'EventForm', component: EventFormScreen },
  {
    name: 'AuditLog',
    component: AuditScreen,
    options: ({ route }) => ({ title: route.params.name }),
  },
];
