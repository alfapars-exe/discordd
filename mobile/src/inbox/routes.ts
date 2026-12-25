import i18n from '../../../client/src/i18n';
import type { Page } from '../routes';
import { SavedScreen } from './SavedScreen';

export type InboxRoutes = { Saved: undefined };

export const inboxPages: Page[] = [
  { name: 'Saved', component: SavedScreen, options: () => ({ title: i18n.t('saved:title') }) },
];
