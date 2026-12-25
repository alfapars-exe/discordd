import type { Section } from '../ui/sections';
import { BlockedUsers } from './BlockedUsers';
import { Cosmetics } from './cosmetics/Cosmetics';
import { Encryption } from './Encryption';
import { Profile } from './profile/Profile';
import { Showcase } from './profile/Showcase';
import { AccountStatus } from './security/AccountStatus';
import { DataExport } from './security/DataExport';
import { Deletion } from './security/Deletion';
import { Email } from './security/Email';
import { EmailVerification } from './security/EmailVerification';
import { Lifecycle } from './security/Lifecycle';
import { Mfa } from './security/Mfa';
import { Password } from './security/Password';
import { Security } from './security/Security';
import { Sessions } from './security/Sessions';

const group = 'settings:accountGroup';

/** The account itself: profile, security, encryption, blocked people. */
export const accountSections: Section[] = [
  { id: 'profile', title: 'settings:profile', group, icon: 'person', component: Profile },
  { id: 'security', title: 'settings:security', group, icon: 'shield', component: Security },
  { id: 'encryption', title: 'settings:encryption', group, icon: 'lock', component: Encryption },
  {
    id: 'blocked-users',
    title: 'settings:blockedUsers',
    group,
    icon: 'speakerOff',
    component: BlockedUsers,
  },
  {
    id: 'cosmetics',
    title: 'settings:cosmetics',
    group: 'settings:experienceGroup',
    icon: 'smile',
    component: Cosmetics,
  },
];

/** What the web client shows below one another under "security" has a page each here. */
export const securityPages: Section[] = [
  { id: 'security-email', title: 'settings:emailSection', icon: 'inbox', component: Email },
  {
    id: 'security-email-verification',
    title: 'settings:verification.title',
    icon: 'check',
    component: EmailVerification,
  },
  { id: 'security-password', title: 'settings:changePassword', icon: 'lock', component: Password },
  { id: 'security-mfa', title: 'settings:mfa.title', icon: 'shield', component: Mfa },
  { id: 'security-sessions', title: 'settings:sessions.title', icon: 'phone', component: Sessions },
  {
    id: 'security-account-status',
    title: 'settings:accountStatus.title',
    icon: 'person',
    component: AccountStatus,
  },
  {
    id: 'security-export',
    title: 'settings:dataExport.title',
    icon: 'attach',
    component: DataExport,
  },
  {
    id: 'security-lifecycle',
    title: 'settings:lifecycle.title',
    icon: 'speakerOff',
    component: Lifecycle,
  },
  { id: 'security-deletion', title: 'settings:deletion.title', icon: 'trash', component: Deletion },
].map((page) => ({ ...page, group: 'settings:security' } as Section));

/** The profile's own second page. */
export const profilePages: Section[] = [
  {
    id: 'profile-showcase',
    title: 'settings:profileShowcase',
    group: 'settings:profile',
    icon: 'edit',
    component: Showcase,
  },
];

/** Pages with a long list of their own, which must not sit in another scroll view. */
export const ownScroll = new Set<string>(['blocked-users']);
