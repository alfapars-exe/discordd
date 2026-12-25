import type { ComponentType } from 'react';
import type { NativeStackNavigationOptions } from '@react-navigation/native-stack';
import type { AccountRoutes } from './account/routes';
import type { AdminRoutes } from './admin/routes';
import type { ChatRoutes } from './chat/routes';
import type { DmRoutes } from './dm/routes';
import type { InboxRoutes } from './inbox/routes';
import type { ServerRoutes } from './servers/routes';
import type { VoiceRoutes } from './voice/routes';

/** Every page that opens over the tabs. Each area lists its own. */
export type Routes = { Tabs: undefined } & AccountRoutes &
  AdminRoutes &
  ChatRoutes &
  DmRoutes &
  InboxRoutes &
  ServerRoutes &
  VoiceRoutes;

export type Page = {
  name: Exclude<keyof Routes, 'Tabs'>;
  // The navigator hands each page its own route; the page declares which.
  component: ComponentType<any>;
  options?:
    | NativeStackNavigationOptions
    | ((page: { route: { params?: any } }) => NativeStackNavigationOptions);
};

declare global {
  namespace ReactNavigation {
    interface RootParamList extends Routes {}
  }
}
