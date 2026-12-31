import { useEffect } from 'react';
import { useGroupCallStore } from '../../../../client/src/stores/groupCallStore';
import { useCallAudio } from '../callAudio';
import { closePages } from '../calls/closePages';
import { GroupRoom } from './GroupRoom';

/** Holds a group call above the navigator, so that it outlives its page. */
export function GroupCallLayer() {
  const session = useGroupCallStore((s) => s.session);
  const credentials = session?.credentials;
  useCallAudio(!!credentials);
  useEffect(
    () =>
      useGroupCallStore.subscribe((now, before) => {
        if (before.session && !now.session) closePages('GroupCall');
      }),
    [],
  );
  // Signed out: nothing may go on without its account.
  useEffect(
    () => () => {
      const { session: last, leave } = useGroupCallStore.getState();
      if (last) leave(last.nonce);
    },
    [],
  );
  if (!session || !credentials) return null;
  return <GroupRoom key={session.nonce} session={session} credentials={credentials} />;
}
