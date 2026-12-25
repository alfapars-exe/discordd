import type { Page } from '../routes';
import { Soon } from '../ui/Soon';
import { DmDetailsScreen } from './DmDetailsScreen';
import { DmPinsScreen } from './DmPinsScreen';
import { DmScreen } from './DmScreen';
import { DmSearchScreen } from './DmSearchScreen';
import { NewConversationScreen } from './NewConversationScreen';
import { SafetyNumberScreen } from './SafetyNumberScreen';

export type DmRoutes = {
  Dm: { channelId: string; name: string };
  DmDetails: { channelId: string };
  DmPins: { channelId: string };
  DmSearch: { channelId: string };
  /** The numbers to compare with someone, one for each of their devices. */
  SafetyNumber: { userId: string };
  GroupDm: { channelId: string; name: string };
  /** Friends to write to, one or a group of them. */
  NewConversation: undefined;
};

export const dmPages: Page[] = [
  { name: 'Dm', component: DmScreen },
  { name: 'DmDetails', component: DmDetailsScreen },
  { name: 'DmPins', component: DmPinsScreen },
  { name: 'DmSearch', component: DmSearchScreen },
  { name: 'SafetyNumber', component: SafetyNumberScreen },
  { name: 'GroupDm', component: Soon },
  { name: 'NewConversation', component: NewConversationScreen },
];
