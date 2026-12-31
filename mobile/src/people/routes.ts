import type { Page } from '../routes';
import { FriendsScreen } from './FriendsScreen';
import { MembersScreen } from './MembersScreen';
import { ProfileScreen } from './ProfileScreen';

export type PeopleRoutes = {
  /** Someone's profile, with their roles where a server is given. */
  Profile: { userId: string; serverId?: string };
  Members: { serverId: string };
  /** Friends, requests and suggestions. */
  Friends: undefined;
};

export const peoplePages: Page[] = [
  { name: 'Profile', component: ProfileScreen },
  { name: 'Members', component: MembersScreen },
  { name: 'Friends', component: FriendsScreen },
];
