import { VOICE_PEER_VOLUME_RANGE, voicePeerVolume } from "../../stores/voicePreferenceMaps";
/**
 * MusicBotPanel — Per-channel music bot UI tile.
 *
 * Shows now-playing artwork + title + artist, progress bar, the next 3
 * queued tracks, and play/pause/skip/stop controls. Renders only when
 * the channel actually has an active bot (musicBotStates[channelId]
 * exists with is_active=true and a current track).
 *
 * State source: voiceStore.musicBotStates (kept in sync by the
 * `music_bot_state` WebSocket handler in voiceEventHandlers.ts).
 *
 * Permissions are enforced server-side. We render all buttons regardless;
 * the API call returns 403 → toast → no-op. Mirrors how mic mute / channel
 * mute already behave.
 */

import { useCallback, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { useRoomContext } from "@livekit/components-react";
import { RoomEvent } from "livekit-client";
import { useVoiceStore } from "../../stores/voiceStore";
import { useToastStore } from "../../stores/toastStore";
import { showMusicRequestError } from "../../utils/musicRequestError";
import { advanceMusicTimeline, musicElapsedAt, musicTrackKey, type MusicTimeline } from "../../utils/musicPlaybackTime";
import { skipMusic, pauseMusic, resumeMusic, stopMusic, getMusicState, playMusic, searchMusic, removeMusicQueueItem, reorderMusicQueue, shuffleMusicQueue, setMusicRepeatMode, restoreMusicSession, seekMusic } from "../../api/music";
import { captureMusicScope } from "../../api/musicProtocol";
import { retryMusicMutation, hasPendingMusicMutation, subscribeMusicRetries } from "../../api/music";
import type { APIResponse, MusicTrack, MusicBotChannelState } from "../../types";
import { SHELL_REDESIGN } from "../../utils/uiRedesign";

/** Line icons for the redesigned shell; shipping builds keep the glyphs. */
const ICON_PATHS = {
  shuffle: <><path d="M16 3h5v5" /><path d="M4 20 21 3" /><path d="M21 16v5h-5" /><path d="m15 15 6 6" /><path d="M4 4l5 5" /></>,
  repeat: <><path d="m17 2 4 4-4 4" /><path d="M3 11v-1a4 4 0 0 1 4-4h14" /><path d="m7 22-4-4 4-4" /><path d="M21 13v1a4 4 0 0 1-4 4H3" /></>,
  repeatOne: <><path d="m17 2 4 4-4 4" /><path d="M3 11v-1a4 4 0 0 1 4-4h14" /><path d="m7 22-4-4 4-4" /><path d="M21 13v1a4 4 0 0 1-4 4H3" /><path d="M11 10h1v4" /></>,
  play: <path d="M7 4.5v15l12-7.5z" fill="currentColor" />,
  pause: <><rect x="6" y="5" width="4" height="14" rx="1" fill="currentColor" stroke="none" /><rect x="14" y="5" width="4" height="14" rx="1" fill="currentColor" stroke="none" /></>,
  skip: <><path d="M5 4.5v15l10-7.5z" fill="currentColor" /><path d="M19 5v14" /></>,
  stop: <rect x="6" y="6" width="12" height="12" rx="2" fill="currentColor" stroke="none" />,
  up: <path d="m6 15 6-6 6 6" />,
  down: <path d="m6 9 6 6 6-6" />,
  remove: <path d="M18 6 6 18M6 6l12 12" />,
  note: <><path d="M9 18V5l12-2v13" /><circle cx="6" cy="18" r="3" /><circle cx="18" cy="16" r="3" /></>,
};
function glyph(name: keyof typeof ICON_PATHS, fallback: string) {
  if (!SHELL_REDESIGN) return fallback;
  return <svg className="music-bot-icon" viewBox="0 0 24 24" width="18" height="18" fill="none" stroke="currentColor" strokeWidth={2} strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">{ICON_PATHS[name]}</svg>;
}

type MusicBotPanelProps = {
  channelId: string;
};

function seekTrackKey(state: MusicBotChannelState): string {
  return JSON.stringify([state.server_id, state.channel_id, state.session_id, state.current_track?.queue_item_id, musicTrackKey(state)]);
}

function formatDuration(seconds: number): string {
  if (seconds <= 0) return "0:00";
  const m = Math.floor(seconds / 60);
  const s = Math.floor(seconds % 60);
  return `${m}:${s.toString().padStart(2, "0")}`;
}

function MusicBotPanel({ channelId }: MusicBotPanelProps) {
  const { t } = useTranslation("music");
  const state = useVoiceStore((s) => s.musicBotStates[channelId]);
  const updatedAt = useVoiceStore((s) => s.musicBotUpdatedAt[channelId]);
  const serverId = useVoiceStore((s) => s.currentVoiceChannelId === channelId ? s.currentVoiceServerId : null);
  const callGeneration=useVoiceStore(s=>s._joinGeneration);
  const cacheGeneration=useVoiceStore(s=>s.musicBotResetRevision);
  const room = useRoomContext();
  const musicBotIdentity = `__music_bot__:${channelId}`;
  const musicVolume = useVoiceStore((s) => voicePeerVolume(s.userVolumes, musicBotIdentity));
  const setUserVolume = useVoiceStore((s) => s.setUserVolume);

  const [timeline, setTimeline] = useState<MusicTimeline | null>(null);
  const [now, setNow] = useState(Date.now);
  const [loadStatus, setLoadStatus] = useState<"loading" | "ready" | "error">("loading");
  const [pending, setPending] = useState(false);
  const [retryAvailable, setRetryAvailable] = useState(false);
  const [query, setQuery] = useState("");
  const [searching, setSearching] = useState(false);
  const [results, setResults] = useState<MusicTrack[]>([]);
  const [seekDraft, setSeekDraft] = useState<{ key: string; value: number } | null>(null);
  const seekScope = useRef<{ key: string; current: () => boolean } | null>(null);
  const dragItem = useRef<{ id: string; revision: number; session?: string; current: () => boolean } | null>(null);
  const actionGeneration = useRef(0);
  const searchGeneration = useRef(0);
  const searchPending = useRef(false);
  const actionPending = useRef(false);
  const refreshRef = useRef<(() => void) | null>(null);

  const invalidateActions = useCallback(() => {
    ++actionGeneration.current;
    actionPending.current = false;
    ++searchGeneration.current;
    searchPending.current = false;
  }, []);

  useEffect(()=>{
    invalidateActions();
    let cancelled=false;
    queueMicrotask(()=>{if(!cancelled){setResults([]);setSearching(false);setRetryAvailable(false);setPending(false);}});
    return ()=>{cancelled=true;};
  },[cacheGeneration,callGeneration,invalidateActions]);

  useEffect(()=>{
    if(!serverId)return;
    const scope=captureMusicScope(serverId,channelId);
    return subscribeMusicRetries(()=>{if(scope.current())setRetryAvailable(hasPendingMusicMutation(serverId,channelId));});
  },[serverId,channelId,callGeneration,cacheGeneration]);

  // REST repairs missed WS updates on reconnect/focus and periodically. A REST
  // response may not overwrite a more recent WS snapshot (including a stop).
  useEffect(() => {
    if (!serverId || !channelId) return;
    let cancelled = false;
    const scope=captureMusicScope(serverId,channelId);
    let request = 0;
    const ownsSession = () => {
      const voice = useVoiceStore.getState();
      return !cancelled && scope.current() && voice.currentVoiceChannelId === channelId && voice.currentVoiceServerId === serverId;
    };
    async function refresh() {
      if(!ownsSession())return;
      const sequence = ++request;
      const before = useVoiceStore.getState();
      const revision = before.musicBotRevisions[channelId] ?? 0;
      const resetRevision = before.musicBotResetRevision;
      try {
        const res = await getMusicState(serverId!, channelId);
        if (!ownsSession() || sequence !== request) return;
        const voice = useVoiceStore.getState();
        if (voice.musicBotResetRevision !== resetRevision || (voice.musicBotRevisions[channelId] ?? 0) !== revision) {
          setLoadStatus("ready");
          return;
        }
        if (!res.success || (res.data && (res.data.channel_id !== channelId || res.data.server_id !== serverId))) {
          setLoadStatus("error");
          return;
        }
        if (res.data) voice.setMusicBotState(channelId, res.data,true);
        else voice.clearMusicBotState(channelId);
        setLoadStatus("ready");
      } catch {
        if (ownsSession() && sequence === request) setLoadStatus("error");
      }
    }
    refreshRef.current = refresh;
    queueMicrotask(() => {
      if (ownsSession()) { setPending(false); setResults([]); setSearching(false); setRetryAvailable(hasPendingMusicMutation(serverId,channelId)); setLoadStatus("loading"); }
    });
    void refresh();
    room.on(RoomEvent.Reconnected, refresh);
    window.addEventListener("online", refresh);
    window.addEventListener("focus", refresh);
    const timer = window.setInterval(refresh, 30_000);
    return () => {
      cancelled = true;
      invalidateActions();
      refreshRef.current = null;
      window.clearInterval(timer);
      room.off(RoomEvent.Reconnected, refresh);
      window.removeEventListener("online", refresh);
      window.removeEventListener("focus", refresh);
    };
  }, [serverId, channelId, room, invalidateActions,callGeneration]);

  // elapsed_seconds is the authoritative server playback clock, excluding
  // pause time. Retain compatibility with older started_at-only servers.
  useEffect(() => {
    let cancelled = false;
    queueMicrotask(() => {
      if (cancelled) return;
      setTimeline((previous) => state ? advanceMusicTimeline(previous, state, updatedAt ?? Date.now()) : null);
      setNow(Date.now());
    });
    const timer = state?.current_track && !state.is_paused ? window.setInterval(() => setNow(Date.now()), 1000) : null;
    return () => { cancelled = true; if (timer !== null) window.clearInterval(timer); };
  }, [state, updatedAt]);

  function retry() {
    setLoadStatus("loading");
    refreshRef.current?.();
  }

  async function runSearch(event: React.FormEvent) {
    event.preventDefault();
    const value = query.trim();
    if (!serverId || !value || value.length > 100 || searchPending.current) return;
    const scope=captureMusicScope(serverId,channelId);
    if (!scope.current()) return;
    const generation = ++searchGeneration.current;
    const current = () => generation === searchGeneration.current && scope.current();
    searchPending.current = true;
    setSearching(true);
    try {
      const response = await searchMusic(serverId, channelId, value);
      if (!current()) return;
      if (!response.success || !response.data) {
        showMusicRequestError(response, "play");
        return;
      }
      setResults(response.data.results ?? []);
    } catch {
      if(current())useToastStore.getState().addToast("error", t("searchError"));
    } finally {
      if(generation === searchGeneration.current) {
        searchPending.current = false;
        if(current())setSearching(false);
      }
    }
  }

  async function addResult(track: MusicTrack) {
    if(!serverId)return;
    await mutateQueue(()=>playMusic(serverId,channelId,track.url),response=>{
      const data=response.data as {added_tracks?:MusicTrack[];may_have_skipped_tracks?:boolean}|undefined;
      useToastStore.getState().addToast("success",t("addedToQueue",{count:data?.added_tracks?.length??1}));
      if(data?.may_have_skipped_tracks)useToastStore.getState().addToast("info",t("playlistItemsUnavailable"));
      setResults(items=>items.filter(item=>item.video_id!==track.video_id));
    });
  }

  async function mutateQueue(action: () => Promise<APIResponse<unknown>>,onSuccess?: (response:APIResponse<unknown>)=>void,errorKey="queueMutationError") {
    if(!serverId||actionPending.current)return;
    const scope=captureMusicScope(serverId,channelId);
    if(!scope.current())return;
    actionPending.current=true;
    const generation=++actionGeneration.current;
    const current=()=>scope.current()&&generation===actionGeneration.current;
    setPending(true);
    try {
      const response=await action();
      if(!current())return;
      setRetryAvailable(hasPendingMusicMutation(serverId,channelId));
      if(!response.success)showMusicRequestError(response,"control");
      else {onSuccess?.(response);refreshRef.current?.();}
    } catch {if(current())useToastStore.getState().addToast("error",t(errorKey));}
    finally {if(generation===actionGeneration.current){actionPending.current=false;setPending(false);}}
  }

  function dropQueueItem(targetID: string) {
    const drag = dragItem.current;
    dragItem.current = null;
    const latest = useVoiceStore.getState().musicBotStates[channelId];
    if (!drag?.current() || !latest || latest.revision !== drag.revision || latest.session_id !== drag.session) return;
    const sourceID = drag.id;
    if (sourceID === targetID || !serverId || state?.revision !== drag.revision || state.session_id !== drag.session) return;
    const ids = (state.queue ?? []).map((item) => item.queue_item_id).filter((id): id is string => !!id);
    if (ids.length !== state.queue.length) return;
    const from = ids.indexOf(sourceID), to = ids.indexOf(targetID);
    if (from < 0 || to < 0) return;
    ids.splice(to, 0, ids.splice(from, 1)[0]!);
    void mutateQueue(() => reorderMusicQueue(serverId, channelId, ids, state.revision!));
  }

  function moveQueueItem(itemID: string, delta: -1 | 1) {
    if (!serverId || state?.revision === undefined) return;
    const ids = state.queue.map((item) => item.queue_item_id).filter((id): id is string => !!id);
    if (ids.length !== state.queue.length) return;
    const from = ids.indexOf(itemID), to = from + delta;
    if (from < 0 || to < 0 || to >= ids.length) return;
    [ids[from], ids[to]] = [ids[to]!, ids[from]!];
    void mutateQueue(() => reorderMusicQueue(serverId, channelId, ids, state.revision!));
  }

  function controlRestored(action: typeof stopMusic) {
    const latest = useVoiceStore.getState().musicBotStates[channelId];
    if (!serverId || !state || !latest || latest.is_active || !latest.is_paused || latest.queue.length === 0
      || latest.session_id !== state.session_id || latest.revision !== state.revision) return;
    void mutateQueue(() => action(serverId, channelId));
  }

  const searchBox = <div className="music-bot-search">
    {retryAvailable&&serverId&&<div role="status"><span>{t("retryOriginalHint")}</span><button disabled={pending} onClick={()=>void mutateQueue(()=>retryMusicMutation(serverId,channelId),response=>{if((response.data as {may_have_skipped_tracks?:boolean}|undefined)?.may_have_skipped_tracks)useToastStore.getState().addToast("info",t("playlistItemsUnavailable"));})}>{t("retryOriginal")}</button></div>}
    <form onSubmit={(event) => void runSearch(event)}>
      <input value={query} maxLength={100} onChange={(event) => {
        // Results belong to the exact submitted query, not merely the voice room.
        ++searchGeneration.current;
        searchPending.current = false;
        setSearching(false);
        setResults([]);
        setQuery(event.target.value);
      }} placeholder={t("searchPlaceholder")} aria-label={t("searchPlaceholder")} />
      <button type="submit" className="music-bot-btn" disabled={searching || !query.trim()}>{searching ? t("searching") : t("search")}</button>
    </form>
    {results.length > 0 && <ul className="music-bot-search-results">
      {results.map((result) => <li key={result.video_id}>
        <span><strong>{result.title}</strong>{result.artist && <small>{result.artist}</small>}</span>
        <button className="music-bot-btn" disabled={pending} onClick={() => void addResult(result)}>{t("add")}</button>
      </li>)}
    </ul>}
  </div>;

  if (!serverId) return null;
  const queueView = <>
      {state && state.queue.length > 0 && (
        <div className="music-bot-queue">
          <div className="music-bot-queue-label">
            {t("upNext", { count: state.queue.length })}
          </div>
          <ul className="music-bot-queue-list">
            {state.queue.map((q, i) => (
              <li key={q.queue_item_id ?? `${q.video_id}-${i}`} className="music-bot-queue-item"
                draggable={!!q.queue_item_id && state.revision !== undefined && !pending}
                onDragStart={() => {
                  dragItem.current = q.queue_item_id && state.revision !== undefined
                    ? { id: q.queue_item_id, revision: state.revision, session: state.session_id, current: captureMusicScope(serverId, channelId).current }
                    : null;
                }}
                onDragEnd={() => { dragItem.current = null; }}
                onDragOver={(event) => event.preventDefault()}
                onDrop={() => q.queue_item_id && dropQueueItem(q.queue_item_id)}>
                <span className="music-bot-queue-pos">{i + 1}.</span>
                <span className="music-bot-queue-title" title={q.title}>{q.title}</span>
                <span className="music-bot-queue-dur">{formatDuration(q.duration_seconds)}</span>
                {q.queue_item_id && state.revision !== undefined && <>
                  <button className="music-bot-btn" disabled={pending || i === 0} aria-label={t("moveTrackUp", { title: q.title, position: i + 1, count: state.queue.length })} onClick={() => moveQueueItem(q.queue_item_id!, -1)}>{glyph("up", "↑")}</button>
                  <button className="music-bot-btn" disabled={pending || i === state.queue.length - 1} aria-label={t("moveTrackDown", { title: q.title, position: i + 1, count: state.queue.length })} onClick={() => moveQueueItem(q.queue_item_id!, 1)}>{glyph("down", "↓")}</button>
                </>}
                {q.queue_item_id && state.revision !== undefined && <button className="music-bot-btn" disabled={pending}
                  aria-label={t("removeTrack", { title: q.title, position: i + 1, count: state.queue.length })}
                  onClick={() => void mutateQueue(() => removeMusicQueueItem(serverId, channelId, q.queue_item_id!, state.revision!))}>{glyph("remove", "×")}</button>}
              </li>
            ))}
          </ul>
        </div>
      )}
  </>;
  const statusMessage = loadStatus === "error" ? <div role="status" className="music-bot-status">
    <span>{t("stateError")}</span><button className="music-bot-btn" onClick={retry}>{t("retry")}</button>
  </div> : null;
  if (state && !state.is_active && state.is_paused && state.server_id === serverId && state.queue.length > 0) {
    return <div className="music-bot-panel music-bot-restored" role="status">
      {searchBox}{statusMessage}
      <strong>{t("restoredTitle")}</strong>
      <p>{t("restoredDescription", { count: state.queue.length })}</p>
      {queueView}
      <button className="music-bot-btn" disabled={pending} onClick={() => controlRestored(restoreMusicSession)} aria-label={t("restorePlayback")}>{glyph("play", "▶")}</button>
      <button className="music-bot-btn music-bot-btn-danger" disabled={pending} onClick={() => controlRestored(stopMusic)} aria-label={t("stop")}>{glyph("stop", "⏹")}</button>
    </div>;
  }
  if (!state?.is_active || !state.current_track || state.server_id !== serverId) {
    return <div className="music-bot-panel">{searchBox}{statusMessage}</div>;
  }
  const { current_track: track, queue, is_paused } = state;
  const total = track.duration_seconds || 0;
  const position = timeline?.key === musicTrackKey(state) ? Math.floor(musicElapsedAt(timeline, now)) : 0;
  const elapsed = total > 0 ? Math.min(total, position) : position;
  const trackKey = seekTrackKey(state);
  const displayedElapsed = seekDraft?.key === trackKey ? seekDraft.value : elapsed;
  const pct = total > 0 ? Math.min(100, (displayedElapsed / total) * 100) : 0;
  const repeatMode = state.repeat_mode || "off";
  const nextRepeatMode = repeatMode === "off" ? "one" : repeatMode === "one" ? "all" : "off";

  async function control(fn: typeof pauseMusic) {
    const latest = useVoiceStore.getState().musicBotStates[channelId];
    // A WS update may precede React's next render. Do not reinterpret a click
    // on the old track/control as authorization to control its replacement.
    if (!latest || seekTrackKey(latest) !== trackKey || latest.is_paused !== is_paused) return;
    if(serverId)await mutateQueue(()=>fn(serverId,channelId),undefined,"controlError");
  }

  function commitSeek(target: number) {
    const interaction = seekScope.current;
    seekScope.current = null;
    setSeekDraft(null);
    const latest = useVoiceStore.getState().musicBotStates[channelId];
    if (!interaction?.current() || !latest || interaction.key !== seekTrackKey(latest)) return;
    void mutateQueue(() => seekMusic(serverId!, channelId, target));
  }

  return (
    <div className="music-bot-panel">
      {searchBox}
      {statusMessage}
      <div className="music-bot-now">
        {track.thumbnail ? (
          <img src={track.thumbnail} alt="" className="music-bot-thumb" loading="lazy" />
        ) : SHELL_REDESIGN && <span className="music-bot-thumb music-bot-thumb-icon" aria-hidden="true">{glyph("note", "")}</span>}
        <div className="music-bot-now-meta">
          <div className="music-bot-now-label">{t(is_paused ? "paused" : state.started_at ? "nowPlaying" : "buffering")}</div>
          <div className="music-bot-title" title={track.title}>{track.title}</div>
          {track.artist && <div className="music-bot-artist">{track.artist}</div>}
          {total > 0 ? <input
            className="music-bot-progress music-bot-seek"
            style={SHELL_REDESIGN ? { "--music-pct": `${pct}%` } as React.CSSProperties : undefined}
            type="range"
            min={0}
            max={Math.max(0, total - 1)}
            step={1}
            value={displayedElapsed}
            disabled={pending}
            aria-label={t("seek")}
            aria-valuetext={`${formatDuration(displayedElapsed)} / ${formatDuration(total)}`}
            onPointerDown={() => {
              const scope = captureMusicScope(serverId, channelId);
              seekScope.current = { key: trackKey, current: scope.current };
            }}
            onChange={(event) => {
              const scope = captureMusicScope(serverId, channelId);
              const latest = useVoiceStore.getState().musicBotStates[channelId];
              if (seekScope.current && (seekScope.current.key !== trackKey || !seekScope.current.current())) return;
              if (!scope.current() || !latest || seekTrackKey(latest) !== trackKey) return;
              seekScope.current = { key: trackKey, current: scope.current };
              setSeekDraft({ key: trackKey, value: Number(event.currentTarget.value) });
            }}
            onPointerCancel={() => { seekScope.current = null; setSeekDraft(null); }}
            onBlur={() => { seekScope.current = null; setSeekDraft(null); }}
            onPointerUp={(event) => {
              const target = Number(event.currentTarget.value);
              commitSeek(target);
            }}
            onKeyUp={(event) => {
              if (!["ArrowLeft", "ArrowRight", "Home", "End", "PageUp", "PageDown"].includes(event.key)) return;
              const target = Number(event.currentTarget.value);
              commitSeek(target);
            }}
          /> : <div className="music-bot-progress" aria-label={t("seekUnavailable")}>
            <div className="music-bot-progress-fill" style={{ width: `${pct}%` }} />
          </div>}
          <div className="music-bot-times">
            <span>{formatDuration(displayedElapsed)}</span>
            <span>{formatDuration(total)}</span>
          </div>
        </div>
        <div className="music-bot-controls">
          <button
            className="music-bot-btn"
            onClick={() => void mutateQueue(() => shuffleMusicQueue(serverId, channelId, state.revision ?? 0))}
            disabled={pending || queue.length < 2 || state.revision === undefined}
            title={t("shuffle")}
            aria-label={t("shuffle")}
          >
            {glyph("shuffle", "🔀")}
          </button>
          <button
            className={SHELL_REDESIGN && repeatMode !== "off" ? "music-bot-btn is-on" : "music-bot-btn"}
            onClick={() => void mutateQueue(() => setMusicRepeatMode(serverId, channelId, nextRepeatMode))}
            disabled={pending}
            title={t(`repeat_${repeatMode}`)}
            aria-label={t(`repeat_${repeatMode}`)}
          >
            {repeatMode === "one" ? glyph("repeatOne", "🔂") : glyph("repeat", "🔁")}
          </button>
          <button
            className={SHELL_REDESIGN ? "music-bot-btn music-bot-btn-primary" : "music-bot-btn"}
            onClick={() => void control(is_paused ? resumeMusic : pauseMusic)}
            disabled={pending}
            title={is_paused ? t("resume") : t("pause")}
            aria-label={is_paused ? t("resume") : t("pause")}
          >
            {is_paused ? glyph("play", "▶") : glyph("pause", "⏸")}
          </button>
          <button
            className="music-bot-btn"
            onClick={() => void control(skipMusic)}
            disabled={pending}
            title={t("skip")}
            aria-label={t("skip")}
          >
            {glyph("skip", "⏭")}
          </button>
          <button
            className="music-bot-btn music-bot-btn-danger"
            onClick={() => void control(stopMusic)}
            disabled={pending}
            title={t("stop")}
            aria-label={t("stop")}
          >
            {glyph("stop", "⏹")}
          </button>
        </div>
      </div>

      <label className="music-bot-volume">
        <span>{t("personalVolume")}</span>
        <input
          type="range"
          min={VOICE_PEER_VOLUME_RANGE[0]}
          max={VOICE_PEER_VOLUME_RANGE[1]}
          step={5}
          value={musicVolume}
          aria-label={t("personalVolume")}
          aria-valuetext={`${musicVolume}%`}
          onChange={(event) => setUserVolume(musicBotIdentity, Number(event.target.value))}
        />
        <span>{musicVolume}%</span>
      </label>

      {queueView}
    </div>
  );
}

export default MusicBotPanel;
