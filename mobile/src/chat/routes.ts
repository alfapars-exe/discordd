import type { Page } from '../routes';
import { ChatScreen } from './ChatScreen';

export type ChatRoutes = {
  Chat: { serverId: string; channelId: string; name: string };
};

export const chatPages: Page[] = [
  {
    name: 'Chat',
    component: ChatScreen,
    options: ({ route }) => ({ title: `# ${route.params.name}` }),
  },
];
