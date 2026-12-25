import { createContext, useContext } from 'react';
import { permissions } from '@livekit/react-native-webrtc';
import type { useVoice } from '../../../client/src/hooks/useVoice';

export type VoiceActions = ReturnType<typeof useVoice>;
export const VoiceActionsContext = createContext<VoiceActions | null>(null);

/** Joining, leaving, muting: what both the page and the strip above the tabs do. */
export function useVoiceActions(): VoiceActions {
  const actions = useContext(VoiceActionsContext);
  if (!actions) throw new Error('useVoiceActions outside of VoiceLayer');
  return actions;
}

/** Asks for the microphone or the camera, where that was not answered yet. */
export async function mayUse(name: 'microphone' | 'camera'): Promise<boolean> {
  return !!(await permissions.request({ name }));
}
