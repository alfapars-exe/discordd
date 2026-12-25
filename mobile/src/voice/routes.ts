import type { Page } from '../routes';
import { CallScreen } from './calls/CallScreen';
import { GroupCallScreen } from './group/GroupCallScreen';
import { MusicScreen } from './MusicScreen';
import { VoiceScreen } from './VoiceScreen';

export type VoiceRoutes = {
  Voice: { serverId?: string; channelId: string; name: string };
  Music: { serverId: string; channelId: string };
  /** A call between two people; `channelId` as in the shared `p2p` destination. */
  Call: { channelId: string; name: string };
  GroupCall: { channelId: string; name: string };
};

export const voicePages: Page[] = [
  { name: 'Voice', component: VoiceScreen },
  { name: 'Music', component: MusicScreen },
  { name: 'Call', component: CallScreen },
  { name: 'GroupCall', component: GroupCallScreen },
];
