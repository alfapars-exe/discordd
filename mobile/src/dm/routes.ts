import type { Page } from '../routes';
import { Soon } from '../ui/Soon';

export type DmRoutes = {
  Dm: { channelId: string; name: string };
  GroupDm: { channelId: string; name: string };
};

export const dmPages: Page[] = [
  { name: 'Dm', component: Soon },
  { name: 'GroupDm', component: Soon },
];
