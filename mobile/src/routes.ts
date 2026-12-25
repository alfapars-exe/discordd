import type { ComponentType } from 'react';
import type { NavigatorScreenParams } from '@react-navigation/native';
import type { NativeStackNavigationOptions } from '@react-navigation/native-stack';
import type { AccountRoutes } from './account/routes';
import type { AdminRoutes } from './admin/routes';
import type { ChatRoutes } from './chat/routes';
import type { DmRoutes } from './dm/routes';
import type { InboxRoutes } from './inbox/routes';
import type { PeopleRoutes } from './people/routes';
import type { PreferenceRoutes } from './preferences/routes';
import type { ServerRoutes } from './servers/routes';
import type { VoiceRoutes } from './voice/routes';

export type TabRoutes = {
  Servers: undefined;
  Messages: undefined;
  Inbox: undefined;
  You: undefined;
};

/** Every page that opens over the tabs. Each area lists its own. */
export type Routes = { Tabs: NavigatorScreenParams<TabRoutes> | undefined } & AccountRoutes &
  AdminRoutes &
  ChatRoutes &
  DmRoutes &
  InboxRoutes &
  PeopleRoutes &
  PreferenceRoutes &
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
