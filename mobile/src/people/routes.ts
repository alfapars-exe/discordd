import type { Page } from '../routes';
import { Soon } from '../ui/Soon';

export type PeopleRoutes = {
  /** Someone's profile, with their roles where a server is given. */
  Profile: { userId: string; serverId?: string };
  Members: { serverId: string };
  /** Friends, requests and suggestions. */
  Friends: undefined;
};

export const peoplePages: Page[] = [
  { name: 'Profile', component: Soon },
  { name: 'Members', component: Soon },
  { name: 'Friends', component: Soon },
];
