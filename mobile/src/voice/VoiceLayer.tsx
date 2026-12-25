import { useEffect, type ReactNode } from 'react';
import { useVoice } from '../../../client/src/hooks/useVoice';
import { useVoiceActivityReporter } from '../../../client/src/hooks/useVoiceActivityReporter';
import { useVoiceStore } from '../../../client/src/stores/voiceStore';
import { useSocket } from '../Session';
import { VoiceActionsContext } from './actions';
import { CallLayer } from './calls/CallLayer';
import { GroupCallLayer } from './group/GroupCallLayer';
import { AfkNotice } from './Notice';
import { VoiceRoom } from './VoiceRoom';
// Without it the entrance sounds of others stay silent.
import './soundboard/audioElement';

export { VoiceBar } from './VoiceBar';

/** Holds the voice connection above the navigator, so that it outlives a page. */
export function VoiceLayer({ children }: { children: ReactNode }) {
  const actions = useVoice(useSocket());
  const { leaveVoice } = actions;
  useVoiceActivityReporter(useSocket());
  useEffect(() => {
    useVoiceStore.getState().registerOnLeave(leaveVoice);
    return () => useVoiceStore.getState().registerOnLeave(null);
  }, [leaveVoice]);
  // Signed out: nothing may go on without its account.
  useEffect(() => () => useVoiceStore.getState().leaveVoiceChannel(), []);
  return (
    <VoiceActionsContext.Provider value={actions}>
      <VoiceRoom />
      {children}
      <CallLayer />
      <GroupCallLayer />
      <AfkNotice />
    </VoiceActionsContext.Provider>
  );
}
