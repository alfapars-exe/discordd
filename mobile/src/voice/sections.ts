import type { Section } from '../ui/sections';
import { VoiceSettings } from './settings/VoiceSettings';

/** What of voice belongs in the settings of the app. */
export const voiceSections: Section[] = [
  {
    id: 'voice',
    title: 'settings:voiceSettings',
    group: 'settings:experienceGroup',
    icon: 'mic',
    component: VoiceSettings,
  },
];
