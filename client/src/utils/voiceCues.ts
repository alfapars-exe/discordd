/** The recorded voice cues. The phone app has its own version of this file. */
import joinUrl from "../assets/voice-sounds/join.m4a?url&no-inline";
import leaveUrl from "../assets/voice-sounds/leave.m4a?url&no-inline";
import streamStartUrl from "../assets/voice-sounds/streamStart.m4a?url&no-inline";
import streamStopUrl from "../assets/voice-sounds/streamStop.m4a?url&no-inline";
import watchStartUrl from "../assets/voice-sounds/watchStart.m4a?url&no-inline";

export const VOICE_SOUND_ASSETS = { join: joinUrl, leave: leaveUrl, streamStart: streamStartUrl, streamStop: streamStopUrl, watchStart: watchStartUrl } as const;

export async function loadVoiceCue(context: AudioContext, url: string): Promise<AudioBuffer> {
  const response = await fetch(url, { signal: AbortSignal.timeout(10000) });
  if (!response.ok) throw new Error("Voice cue unavailable");
  return context.decodeAudioData(await response.arrayBuffer());
}
