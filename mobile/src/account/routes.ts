import type { Page } from '../routes';
import { SettingsScreen } from './SettingsScreen';
import { TransferServer } from './security/TransferServer';

export type AccountRoutes = {
  /** The person's own settings; `section` as in the web client's settings. */
  Settings: { section?: string } | undefined;
  /** Giving a server of one's own to another member. */
  TransferServer: { serverId: string };
};

export const accountPages: Page[] = [
  { name: 'Settings', component: SettingsScreen },
  { name: 'TransferServer', component: TransferServer },
];
