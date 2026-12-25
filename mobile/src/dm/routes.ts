import type { Page } from '../routes';
import { DmDetailsScreen } from './DmDetailsScreen';
import { DmPinsScreen } from './DmPinsScreen';
import { DmScreen } from './DmScreen';
import { DmSearchScreen } from './DmSearchScreen';
import { GroupAddScreen } from './GroupAddScreen';
import { GroupDetailsScreen } from './GroupDetailsScreen';
import { GroupDmScreen } from './GroupDmScreen';
import { GroupPinsScreen } from './GroupPinsScreen';
import { GroupSearchScreen } from './GroupSearchScreen';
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
  GroupDetails: { channelId: string };
  GroupAdd: { channelId: string };
  GroupPins: { channelId: string };
  GroupSearch: { channelId: string };
  /** Friends to write to, one or a group of them. */
  NewConversation: undefined;
};

export const dmPages: Page[] = [
  { name: 'Dm', component: DmScreen },
  { name: 'DmDetails', component: DmDetailsScreen },
  { name: 'DmPins', component: DmPinsScreen },
  { name: 'DmSearch', component: DmSearchScreen },
  { name: 'SafetyNumber', component: SafetyNumberScreen },
  { name: 'GroupDm', component: GroupDmScreen },
  { name: 'GroupDetails', component: GroupDetailsScreen },
  { name: 'GroupAdd', component: GroupAddScreen },
  { name: 'GroupPins', component: GroupPinsScreen },
  { name: 'GroupSearch', component: GroupSearchScreen },
  { name: 'NewConversation', component: NewConversationScreen },
];
