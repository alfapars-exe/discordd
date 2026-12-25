import type { Page } from '../routes';
import { Soon } from '../ui/Soon';

export type AccountRoutes = {
  /** The person's own settings; `section` as in the web client's settings. */
  Settings: { section?: string } | undefined;
};

export const accountPages: Page[] = [{ name: 'Settings', component: Soon }];
