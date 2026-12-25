import type { Page } from '../routes';
import { Soon } from '../ui/Soon';

export type AdminRoutes = {
  /** The platform's own administration, for platform admins. */
  Admin: undefined;
};

export const adminPages: Page[] = [{ name: 'Admin', component: Soon }];
