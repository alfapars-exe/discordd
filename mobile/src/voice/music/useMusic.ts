import { useCallback, useEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import {
  getMusicState,
  hasPendingMusicMutation,
  subscribeMusicRetries,
} from '../../../../client/src/api/music';
import { captureMusicScope } from '../../../../client/src/api/musicProtocol';
import { useToastStore } from '../../../../client/src/stores/toastStore';
import { useVoiceStore } from '../../../../client/src/stores/voiceStore';
import type { APIResponse } from '../../../../client/src/types';
import type { MusicBotChannelState } from '../../../../client/src/types/music';
import {
  advanceMusicTimeline,
  musicElapsedAt,
  musicTrackKey,
  type MusicTimeline,
} from '../../../../client/src/utils/musicPlaybackTime';
import { showMusicRequestError } from '../../../../client/src/utils/musicRequestError';

/** What a control was pressed for; a live event may have replaced it since. */
export const playingKey = (state: MusicBotChannelState | undefined) =>
  state &&
  JSON.stringify([
    state.server_id,
    state.session_id,
    state.current_track?.queue_item_id,
    musicTrackKey(state),
  ]);

export const latestMusic = (channelId: string) =>
  useVoiceStore.getState().musicBotStates[channelId];

/** The music of the voice channel this person is in, and one change to it at a time. */
export function useMusic(serverId: string, channelId: string) {
  const { t } = useTranslation('music');
  const here = useVoiceStore(
    (s) => s.currentVoiceServerId === serverId && s.currentVoiceChannelId === channelId,
  );
  const state = useVoiceStore((s) => s.musicBotStates[channelId]);
  const join = useVoiceStore((s) => s._joinGeneration);
  const reset = useVoiceStore((s) => s.musicBotResetRevision);
  const [failed, setFailed] = useState(false);
  const [unanswered, setUnanswered] = useState(false);
  const [busy, setBusy] = useState(false);
  const running = useRef<object>(undefined);
  const latest = useRef(0);

  const refresh = useCallback(async () => {
    const mine = ++latest.current;
    const scope = captureMusicScope(serverId, channelId);
    if (!scope.current()) return;
    const res = await getMusicState(serverId, channelId).catch(
      (): APIResponse<MusicBotChannelState> => ({ success: false }),
    );
    if (mine !== latest.current || !scope.current()) return;
    // A live event or another reader was faster.
    if (res.code === 'MUSIC_OBSOLETE') return setFailed(false);
    const { data } = res;
    const known = data?.channel_id === channelId && data.server_id === serverId;
    setFailed(!res.success || (!!data && !known));
    if (!res.success) return;
    if (!data) useVoiceStore.getState().clearMusicBotState(channelId);
    else if (known) useVoiceStore.getState().setMusicBotState(channelId, data, true);
  }, [serverId, channelId]);

  // Live events may be missed while the connection is away.
  useEffect(() => {
    if (!here) return;
    const asked = latest;
    void refresh();
    window.addEventListener('online', refresh);
    window.addEventListener('focus', refresh);
    const timer = setInterval(refresh, 30_000);
    return () => {
      asked.current++;
      clearInterval(timer);
      window.removeEventListener('online', refresh);
      window.removeEventListener('focus', refresh);
    };
  }, [here, join, refresh]);

  useEffect(() => {
    const look = () => setUnanswered(hasPendingMusicMutation(serverId, channelId));
    look();
    running.current = undefined;
    setBusy(false);
    return subscribeMusicRetries(look);
  }, [serverId, channelId, join, reset]);

  /** Runs one change and tells what went wrong; answers with the data if all went well. */
  const change = async <T>(
    action: (serverId: string, channelId: string) => Promise<APIResponse<T>>,
    kind: 'play' | 'control' = 'control',
  ): Promise<{ data?: T } | undefined> => {
    const scope = captureMusicScope(serverId, channelId);
    if (running.current || !scope.current()) return undefined;
    const mine = {};
    running.current = mine;
    setBusy(true);
    try {
      const res = await action(serverId, channelId);
      if (!scope.current()) return undefined;
      if (res.success) return { data: res.data };
      showMusicRequestError(res, kind);
    } catch {
      if (scope.current()) {
        const text = t(kind === 'play' ? 'playError' : 'controlError');
        useToastStore.getState().addToast('error', text);
      }
    } finally {
      if (running.current === mine) {
        running.current = undefined;
        setBusy(false);
      }
    }
    return undefined;
  };

  return { state: here ? state : undefined, here, failed, unanswered, busy, refresh, change };
}

/** Seconds into the track, counted on between the server's reports. */
export function useElapsed(state: MusicBotChannelState): number {
  const updatedAt = useVoiceStore((s) => s.musicBotUpdatedAt[state.channel_id]);
  const [timeline, setTimeline] = useState<MusicTimeline | null>(null);
  const [now, setNow] = useState(Date.now);
  useEffect(() => {
    setTimeline((before) => advanceMusicTimeline(before, state, updatedAt ?? Date.now()));
    setNow(Date.now());
    if (state.is_paused) return;
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, [state, updatedAt]);
  const total = state.current_track?.duration_seconds || Infinity;
  if (timeline?.key !== musicTrackKey(state)) return 0;
  return Math.min(total, Math.floor(musicElapsedAt(timeline, now)));
}

export const clock = (seconds: number) =>
  `${Math.floor(seconds / 60)}:${String(Math.floor(seconds % 60)).padStart(2, '0')}`;
