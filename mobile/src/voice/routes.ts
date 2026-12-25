import type { Page } from '../routes';
import { Soon } from '../ui/Soon';

export type VoiceRoutes = {
  Voice: { serverId?: string; channelId: string; name: string };
  /** A call between two people; `channelId` as in the shared `p2p` destination. */
  Call: { channelId: string; name: string };
};

export const voicePages: Page[] = [
  { name: 'Voice', component: Soon },
  { name: 'Call', component: Soon },
];
