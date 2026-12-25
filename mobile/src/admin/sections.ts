import type { Section } from '../ui/sections';
import { Badges } from './Badges';
import { Campaigns } from './Campaigns';
import { Delivery } from './Delivery';
import { Feedback } from './Feedback';
import { LiveKit } from './LiveKit';
import { Logs } from './Logs';
import { Quota } from './Quota';
import { Reports } from './Reports';
import { Servers } from './Servers';
import { Users } from './Users';

/** With an `id` a section shows that one entry in place of its list. */
export type AdminProps = { id?: string };

const group = 'settings:platformSettings';

export const adminSections: Section<AdminProps>[] = [
  {
    id: 'platform',
    title: 'settings:platformLiveKitInstances',
    group,
    icon: 'speaker',
    component: LiveKit,
  },
  {
    id: 'platform-quota',
    title: 'settings:platformLiveKitQuota',
    group,
    icon: 'headphones',
    component: Quota,
  },
  {
    id: 'platform-servers',
    title: 'settings:platformServersTab',
    group,
    icon: 'servers',
    component: Servers,
  },
  {
    id: 'platform-users',
    title: 'settings:platformUsersTab',
    group,
    icon: 'members',
    component: Users,
  },
  {
    id: 'platform-reports',
    title: 'settings:platformReportsTab',
    group,
    icon: 'shield',
    component: Reports,
  },
  {
    id: 'platform-feedback',
    title: 'settings:feedback',
    group,
    icon: 'message',
    component: Feedback,
  },
  {
    id: 'platform-logs',
    title: 'settings:platformLogsTab',
    group,
    icon: 'search',
    component: Logs,
  },
  {
    id: 'platform-delivery',
    title: 'phone:admin.delivery',
    group,
    icon: 'send',
    component: Delivery,
  },
  {
    id: 'platform-badges',
    title: 'phone:admin.badges',
    group,
    icon: 'bookmark',
    component: Badges,
  },
  {
    id: 'platform-campaigns',
    title: 'settings:platformEmailCampaigns',
    group,
    icon: 'inbox',
    component: Campaigns,
  },
];
