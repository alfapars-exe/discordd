import i18n from '../../../client/src/i18n';
import type { Page } from '../routes';
import { ChatScreen } from './ChatScreen';
import { PinsScreen } from './PinsScreen';
import { SearchScreen } from './SearchScreen';

type Place = { serverId: string; channelId: string };

export type ChatRoutes = {
  Chat: Place & { name: string };
  /** Finds messages of one channel. */
  Search: Place;
  Pins: Place;
};

export const chatPages: Page[] = [
  {
    name: 'Chat',
    component: ChatScreen,
    options: ({ route }) => ({ title: `# ${route.params.name}` }),
  },
  {
    name: 'Search',
    component: SearchScreen,
    options: () => ({ title: i18n.t('chat:searchMessages') }),
  },
  {
    name: 'Pins',
    component: PinsScreen,
    options: () => ({ title: i18n.t('chat:pinnedMessages') }),
  },
];
