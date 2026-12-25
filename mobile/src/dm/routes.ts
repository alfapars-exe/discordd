import type { Page } from '../routes';
import { Soon } from '../ui/Soon';
import { NewConversationScreen } from './NewConversationScreen';

export type DmRoutes = {
  Dm: { channelId: string; name: string };
  GroupDm: { channelId: string; name: string };
  /** Friends to write to, one or a group of them. */
  NewConversation: undefined;
};

export const dmPages: Page[] = [
  { name: 'Dm', component: Soon },
  { name: 'GroupDm', component: Soon },
  { name: 'NewConversation', component: NewConversationScreen },
];
