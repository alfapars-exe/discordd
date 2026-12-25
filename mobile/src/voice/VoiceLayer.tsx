import type { ReactNode } from 'react';

/** Holds the voice connection above the navigator, so that it outlives a page. */
export function VoiceLayer({ children }: { children: ReactNode }) {
  return <>{children}</>;
}

/** The strip above the tabs while in a voice channel or a call. */
export function VoiceBar() {
  return null;
}
