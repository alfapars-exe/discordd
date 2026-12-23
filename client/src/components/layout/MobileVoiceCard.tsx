import { useTranslation } from "react-i18next";
import { useVoiceStore } from "../../stores/voiceStore";
import { useChannelStore } from "../../stores/channelStore";
import { useServerStore } from "../../stores/serverStore";
import { useUIStore } from "../../stores/uiStore";

export type MobileVoiceCardProps = {
  onToggleMute: () => void;
  onDisconnect: () => void;
};

/**
 * Phone "voice connected" card above the tab bar (redesign only). While you are in a
 * server voice channel but looking at something else, it names the room and keeps
 * mute and leave within reach. Uses the same handlers as the user panel, so it adds
 * no new voice logic. Tapping the room name opens the room. Inside the room the full
 * controls are on screen, so the card steps aside.
 */
export default function MobileVoiceCard({ onToggleMute, onDisconnect }: MobileVoiceCardProps) {
  const { t } = useTranslation("voice");
  const channelId = useVoiceStore((s) => s.currentVoiceChannelId);
  const serverId = useVoiceStore((s) => s.currentVoiceServerId);
  const muted = useVoiceStore((s) => s.isMuted);
  const inRoom = useUIStore((s) => s.destination.type === "voice" && s.destination.channelId === channelId);
  const channelName = useChannelStore((s) => serverId
    ? s.categoriesByServer[serverId]?.flatMap((group) => group.channels).find((channel) => channel.id === channelId)?.name
    : undefined);
  const server = useServerStore((s) => s.servers.find((item) => item.id === serverId));

  if (!channelId || !serverId || inRoom) return null;

  const openRoom = () => useUIStore.getState().openTab(channelId, "voice", channelName ?? t("voiceConnected"), {
    serverId,
    serverName: server?.name ?? "",
    serverIconUrl: server?.icon_url ?? null,
  });

  return (
    <section className="mobile-voice-card" aria-label={t("voiceConnected")}>
      <svg className="mobile-voice-card-icon" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
        <path d="M2 12h3l3-8 4 16 3-8h7" />
      </svg>
      <button type="button" className="mobile-voice-card-info" onClick={openRoom}>
        <span className="mobile-voice-card-status">{t("voiceConnected")}</span>
        <span className="mobile-voice-card-room">{channelName ?? server?.name ?? ""}</span>
      </button>
      <button
        type="button"
        className="mobile-voice-card-btn"
        aria-pressed={muted}
        aria-label={muted ? t("unmute") : t("mute")}
        title={muted ? t("unmute") : t("mute")}
        onClick={onToggleMute}
      >
        <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" aria-hidden="true">
          <rect x="9" y="2" width="6" height="12" rx="3" /><path d="M5 10a7 7 0 0 0 14 0M12 17v4" />
          {muted && <path d="M3 3l18 18" />}
        </svg>
      </button>
      <button
        type="button"
        className="mobile-voice-card-btn mobile-voice-card-leave"
        aria-label={t("disconnect")}
        title={t("disconnect")}
        onClick={onDisconnect}
      >
        <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
          <path d="M3 3l18 18" /><path d="M10.7 13.3a10 10 0 0 1-2.2-3.1l1.8-1.8-2-5H5a2 2 0 0 0-2 2 17 17 0 0 0 4.5 10" />
        </svg>
      </button>
    </section>
  );
}
