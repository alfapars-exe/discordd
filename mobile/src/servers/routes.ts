import type { Page } from '../routes';
import { Soon } from '../ui/Soon';
import { ServerSettingsScreen } from './ServerSettingsScreen';

export type ServerRoutes = {
  ServerSettings: { serverId: string; section?: string };
  Invite: { code: string };
  AuditLog: { serverId?: string; channelId: string; name: string };
};

export const serverPages: Page[] = [
  { name: 'ServerSettings', component: ServerSettingsScreen },
  { name: 'Invite', component: Soon },
  { name: 'AuditLog', component: Soon },
];
