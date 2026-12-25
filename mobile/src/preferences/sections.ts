// Without this the shared store can neither load nor save an account's choices.
import '../../../client/src/bootstrapPreferences';
import type { Section } from '../ui/sections';
import { Accessibility } from './Accessibility';
import { ActivityPrivacy } from './ActivityPrivacy';
import { Appearance } from './Appearance';
import { Applications } from './Applications';
import { Developer } from './Developer';
import { Games } from './Games';
import { Notifications } from './Notifications';
import { Privacy } from './Privacy';

/** How the app looks, sounds, notifies and shares; support and developer pages. */
export const preferenceSections: Section[] = [
  {
    id: 'privacy',
    title: 'settings:privacyControls.title',
    group: 'settings:accountGroup',
    icon: 'shield',
    component: Privacy,
  },
  {
    id: 'applications',
    title: 'settings:applications.title',
    group: 'settings:accountGroup',
    icon: 'servers',
    component: Applications,
  },
  {
    id: 'appearance',
    title: 'settings:appearance',
    group: 'settings:experienceGroup',
    icon: 'screen',
    component: Appearance,
  },
  {
    id: 'accessibility',
    title: 'settings:accessibility',
    group: 'settings:experienceGroup',
    icon: 'person',
    component: Accessibility,
  },
  {
    id: 'notifications',
    title: 'settings:notifications.title',
    group: 'settings:experienceGroup',
    icon: 'bell',
    component: Notifications,
  },
  {
    id: 'activity-privacy',
    title: 'settings:activityPrivacyTitle',
    group: 'settings:gamesGroup',
    icon: 'members',
    component: ActivityPrivacy,
  },
  {
    id: 'registered-games',
    title: 'settings:registeredGamesTitle',
    group: 'settings:gamesGroup',
    icon: 'screen',
    component: Games,
  },
  {
    id: 'developer',
    title: 'settings:developer.title',
    group: 'settings:supportGroup',
    icon: 'hash',
    component: Developer,
  },
];
