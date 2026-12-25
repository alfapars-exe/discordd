import type { Page } from '../routes';
import { Soon } from '../ui/Soon';

export type InboxRoutes = {
  Saved: undefined;
};

export const inboxPages: Page[] = [{ name: 'Saved', component: Soon }];
