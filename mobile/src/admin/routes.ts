import i18n from '../../../client/src/i18n';
import type { Page } from '../routes';
import { AdminScreen } from './AdminScreen';

export type AdminRoutes = {
  /** Platform management; `section` as in the web client's settings, `id` one entry of it. */
  Admin: { section?: string; id?: string } | undefined;
};

export const adminPages: Page[] = [
  {
    name: 'Admin',
    component: AdminScreen,
    options: () => ({ title: i18n.t('settings:platformSettings') }),
  },
];
