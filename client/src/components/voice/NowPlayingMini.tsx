/**
 * NowPlayingMini — compact "now playing" row at the top of the user panel
 * in the redesigned shell.
 *
 * Reads the music bot state the full MusicBotPanel already keeps in the voice
 * store for the call you are in; it renders nothing when no track is playing
 * there. Pause/resume use the same endpoints and the same stale-click guard
 * as the full panel; the track title opens the voice room where that panel
 * lives.
 */

import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { useVoiceStore } from "../../stores/voiceStore";
import { useServerStore } from "../../stores/serverStore";
import { useChannelStore } from "../../stores/channelStore";
import { useUIStore } from "../../stores/uiStore";
import { useToastStore } from "../../stores/toastStore";
import { pauseMusic, resumeMusic } from "../../api/music";
import { captureMusicScope } from "../../api/musicProtocol";
import { showMusicRequestError } from "../../utils/musicRequestError";
import { advanceMusicTimeline, musicElapsedAt, musicTrackKey, type MusicTimeline } from "../../utils/musicPlaybackTime";
import type { MusicBotChannelState } from "../../types";

function controlKey(state: MusicBotChannelState): string {
  return JSON.stringify([state.server_id, state.channel_id, state.session_id, state.current_track?.queue_item_id, musicTrackKey(state), state.is_paused]);
}

type NowPlayingMiniProps = {
  /** "dock": top row of the user panel. "strip": phone strip above the tab bar. */
  variant?: "dock" | "strip";
};

export default function NowPlayingMini({ variant = "dock" }: NowPlayingMiniProps) {
  const { t } = useTranslation("music");
  const channelId = useVoiceStore((s) => s.currentVoiceChannelId);
  const serverId = useVoiceStore((s) => s.currentVoiceServerId);
  const state = useVoiceStore((s) => (s.currentVoiceChannelId ? s.musicBotStates[s.currentVoiceChannelId] : undefined));
  const updatedAt = useVoiceStore((s) => (s.currentVoiceChannelId ? s.musicBotUpdatedAt[s.currentVoiceChannelId] : undefined));
  const server = useServerStore((s) => s.servers.find((item) => item.id === serverId));
  const channelName = useChannelStore((s) => serverId && channelId
    ? s.categoriesByServer[serverId]?.flatMap((group) => group.channels).find((channel) => channel.id === channelId)?.name
    : undefined);
  // The phone strip steps aside inside the voice room, where the full panel is.
  const inRoom = useUIStore((s) => s.destination.type === "voice" && s.destination.channelId === channelId);
  const [timeline, setTimeline] = useState<MusicTimeline | null>(null);
  const [now, setNow] = useState(Date.now);
  const [pending, setPending] = useState(false);
  const busy = useRef(false);

  useEffect(() => {
    let cancelled = false;
    queueMicrotask(() => {
      if (cancelled) return;
      setTimeline((previous) => (state ? advanceMusicTimeline(previous, state, updatedAt ?? Date.now()) : null));
      setNow(Date.now());
    });
    const timer = state?.current_track && !state.is_paused ? window.setInterval(() => setNow(Date.now()), 1000) : null;
    return () => { cancelled = true; if (timer !== null) window.clearInterval(timer); };
  }, [state, updatedAt]);

  if (variant === "strip" && inRoom) return null;
  if (!channelId || !serverId || !state?.is_active || !state.current_track || state.server_id !== serverId) return null;

  const track = state.current_track;
  const paused = state.is_paused;
  const total = track.duration_seconds || 0;
  const position = timeline?.key === musicTrackKey(state) ? Math.floor(musicElapsedAt(timeline, now)) : 0;
  const elapsed = total > 0 ? Math.min(total, position) : position;
  const pct = total > 0 ? Math.min(100, (elapsed / total) * 100) : 0;
  const key = controlKey(state);
  const statusLabel = t(paused ? "paused" : "nowPlaying");

  async function toggle() {
    const latest = useVoiceStore.getState().musicBotStates[channelId!];
    // A newer update may have replaced the track or flipped pause already.
    if (busy.current || !latest || controlKey(latest) !== key) return;
    const scope = captureMusicScope(serverId!, channelId!);
    busy.current = true;
    setPending(true);
    try {
      const response = await (paused ? resumeMusic : pauseMusic)(serverId!, channelId!);
      if (scope.current() && !response.success) showMusicRequestError(response, "control");
    } catch {
      if (scope.current()) useToastStore.getState().addToast("error", t("controlError"));
    } finally {
      busy.current = false;
      setPending(false);
    }
  }

  function openRoom() {
    if (!server) return;
    useUIStore.getState().openTab(channelId!, "voice", channelName ?? track.title, {
      serverId: server.id, serverName: server.name, serverIconUrl: server.icon_url,
    });
  }

  return (
    <section className={`now-playing-mini${variant === "strip" ? " now-playing-mini--strip" : ""}${paused ? " paused" : ""}`} aria-label={statusLabel}>
      <span className="now-playing-mini-art" aria-hidden="true">
        {track.thumbnail
          ? <img src={track.thumbnail} alt="" />
          : <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2"><path d="M9 18V5l12-2v13" /><circle cx="6" cy="18" r="3" /><circle cx="18" cy="16" r="3" /></svg>}
      </span>
      <button type="button" className="now-playing-mini-info" onClick={openRoom} disabled={!server} title={track.artist ? `${track.title} · ${track.artist}` : track.title}>
        <span className="now-playing-mini-title">{track.title}</span>
        <span className="now-playing-mini-track" role="progressbar" aria-label={statusLabel}
          aria-valuemin={0} aria-valuemax={total || undefined} aria-valuenow={total ? elapsed : undefined}>
          <span className="now-playing-mini-fill" style={{ width: `${pct}%` }} />
        </span>
      </button>
      <button type="button" className="now-playing-mini-toggle" onClick={() => void toggle()} disabled={pending}
        aria-label={t(paused ? "resume" : "pause")} title={t(paused ? "resume" : "pause")}>
        {paused
          ? <svg width="18" height="18" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true"><path d="M7 4.5v15l12-7.5z" /></svg>
          : <svg width="18" height="18" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true"><rect x="6" y="5" width="4" height="14" rx="1" /><rect x="14" y="5" width="4" height="14" rx="1" /></svg>}
      </button>
    </section>
  );
}
