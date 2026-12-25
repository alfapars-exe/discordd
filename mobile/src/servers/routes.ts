import type { Page } from '../routes';
import { Soon } from '../ui/Soon';

export type ServerRoutes = {
  ServerSettings: { serverId: string; section?: string };
  Members: { serverId: string };
  Invite: { code: string };
  AuditLog: { serverId?: string; channelId: string; name: string };
};

export const serverPages: Page[] = [
  { name: 'ServerSettings', component: Soon },
  { name: 'Members', component: Soon },
  { name: 'Invite', component: Soon },
  { name: 'AuditLog', component: Soon },
];
