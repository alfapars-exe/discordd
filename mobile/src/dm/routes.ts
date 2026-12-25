import type { Page } from '../routes';
import { Soon } from '../ui/Soon';

export type DmRoutes = {
  Dm: { channelId: string; name: string };
  GroupDm: { channelId: string; name: string };
  /** Someone's profile, with their roles where a server is given. */
  Profile: { userId: string; serverId?: string };
};

export const dmPages: Page[] = [
  { name: 'Dm', component: Soon },
  { name: 'GroupDm', component: Soon },
  { name: 'Profile', component: Soon },
];
