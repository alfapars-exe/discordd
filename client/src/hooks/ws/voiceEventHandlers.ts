/**
 * Voice-domain WS event handlers.
 * Handles: voice state, screen share, force move/disconnect, AFK kick, voice replaced,
 * passphrase rotation, music bot state/errors.
 */

import { isMediaKeyVersion } from "../../audio/voiceEncryptionKeys";
import { useVoiceStore } from "../../stores/voiceStore";
import { useChannelStore } from "../../stores/channelStore";
import { useServerStore } from "../../stores/serverStore";
import { useAuthStore } from "../../stores/authStore";
import { useUIStore } from "../../stores/uiStore";
import { useToastStore } from "../../stores/toastStore";
import { playVoiceEventSound, playJoinSound, playLeaveSound, playWatchStartSound, playWatchStopSound } from "../../utils/sounds";
import i18n from "../../i18n";
import { isMusicBotErrorReason } from "../../types/music";
import type { WSMessage } from "../../types";
import type { WSHandlerContext } from "./types";
import { isVoiceRecoveryAllowed } from "../../stores/shared/voiceRecovery";
import { getAuthSessionSnapshot } from "../../api/authSessionEvents";

export async function handleVoiceEvent(
  msg: WSMessage,
  ctx: WSHandlerContext
): Promise<boolean> {
  switch (msg.op) {
    case "voice_state_update": {
      const voiceData = msg.d;
      const voiceState = useVoiceStore.getState();

      const prevStates = voiceState.voiceStates[voiceData.channel_id] ?? [];
      const previousParticipant = prevStates.find((s) => s.user_id === voiceData.user_id);
      const prevStreaming = previousParticipant?.is_streaming ?? false;
      const myUserId = useAuthStore.getState().user?.id;
      const applied = voiceState.handleVoiceStateUpdate(
        { ...voiceData, server_id: msg.server_id },
        msg.voice_epoch,
        msg.voice_revision,
      );
      if (!applied) return true;

      const isMe = voiceData.user_id === myUserId;
      const myChannelId = voiceState.currentVoiceChannelId;
      const isSameChannel = myChannelId && myChannelId === voiceData.channel_id;

      // Local transition owners emit self cues after teardown/token commit.
      // Fanout may arrive on either side of force_move, so it never owns them.
      if (isSameChannel && !isMe) {
        if (voiceData.action === "join") playJoinSound();
        else if (voiceData.action === "leave") playLeaveSound();
      }

      if (isSameChannel && !isMe && previousParticipant && voiceData.action === "update") {
        if (!prevStreaming && voiceData.is_streaming) playVoiceEventSound("streamStart");
        else if (prevStreaming && !voiceData.is_streaming) playVoiceEventSound("streamStop");
      }

      // Stream-stop cleanup — fires for ANY user in the same channel
      // (including local self-stop). Belt-and-suspenders with the LiveKit
      // event-driven cleanup in useTrackSubscriptions, which can miss when
      // we never managed to subscribe before the share ended (race) or
      // for iOS native "_ss" sub-participants whose lifecycle is separate.
      // Without this, watchingScreenShares retains the stale entry and
      // VoiceParticipantGrid stays stuck in compact-strip mode.
      //
      // Immediate on purpose: the server delays the is_streaming=false it
      // derives from a dropped WS by a reconnect grace, so this signal is a
      // real stop. Transient LiveKit-only drops are deferred in
      // useTrackSubscriptions instead.
      if (
        isSameChannel &&
        ((voiceData.action === "update" && prevStreaming && !voiceData.is_streaming) ||
          voiceData.action === "leave")
      ) {
        voiceState.removeWatchScreenShare(voiceData.user_id);
        voiceState.clearScreenShareQualityGrade(voiceData.user_id);
      }

      // Enforce server mute/deafen on self — update store so VoiceStateManager syncs to LiveKit.
      // Applies on "join" as well as "update": a cross-channel switch runs
      // leaveVoiceChannel() (zeroes isServerMuted/isServerDeafened) followed
      // by joinVoiceChannel() for the new channel, and the server carries
      // the server-mute/deafen flags forward across that switch (Discord-
      // like — a moderator's mute survives the muted user changing
      // channels). This "join" broadcast for ourselves is what restores the
      // flags; without it, switching channels would silently and
      // permanently clear a moderator's server-mute on the client (the
      // per-participant list stays correct via handleVoiceStateUpdate
      // above, but the enforcement path — useMicSync via this store field —
      // would not).
      if (isMe && (voiceData.action === "update" || voiceData.action === "join")) {
        useVoiceStore.setState({
          isServerMuted: voiceData.is_server_muted,
          isServerDeafened: voiceData.is_server_deafened,
        });
      }
      return true;
    }

    case "screen_share_viewer_update": {
      const viewerData = msg.d;
      const applied = useVoiceStore.getState().handleScreenShareViewerUpdate(
        viewerData,
        msg.voice_epoch,
        msg.voice_revision,
      );
      if (!applied) return true;

      const myId = useAuthStore.getState().user?.id;
      if (myId === viewerData.streamer_user_id) {
        if (viewerData.action === "join") playWatchStartSound();
        else if (viewerData.action === "leave") playWatchStopSound();
      }
      return true;
    }

    case "voice_states_sync": {
      const syncData = msg.d;
      const vs = useVoiceStore.getState();
      const syncApplied = vs.handleVoiceStatesSync(syncData.states, syncData.voice_epoch, syncData.voice_revision);
      if (!syncApplied) return true;

      const myId = useAuthStore.getState().user?.id;
      if (!myId) return true;

      const myVoiceChannel = vs.currentVoiceChannelId;
      const selfEntry = Object.values(useVoiceStore.getState().voiceStates)
        .flat()
        .find((s) => s.user_id === myId);
      const liveKitStillConnected = !!vs.livekitToken;

      console.warn("[ws] voice_states_sync handler", {
        timestamp: new Date().toISOString(),
        myVoiceChannel,
        selfEntryChannel: selfEntry?.channel_id,
        liveKitStillConnected,
        willReassert: !!(myVoiceChannel && selfEntry?.channel_id !== myVoiceChannel),
        willRecover: !myVoiceChannel && !!selfEntry,
      });

      if (myVoiceChannel) {
        // Client thinks it's in voice — re-assert if server doesn't agree.
        // Server's JoinChannel has a same-channel rejoin path that silently
        // refreshes state (no broadcast, no leave/join sounds). Always safe
        // to re-assert regardless of LiveKit connection state.
        const matches = selfEntry?.channel_id === myVoiceChannel;
        if (!matches) {
          console.warn("[ws] voice_states_sync RE-ASSERT sendVoiceJoin", { channel: myVoiceChannel, liveKitStillConnected });
          ctx.sendVoiceJoin(myVoiceChannel);
        } else if (vs.isStreaming && selfEntry && !selfEntry.is_streaming) {
          // WS reconnected within the orphan grace; the server's
          // onUserFullyDisconnected callback cleared our is_streaming flag
          // (because the publisher tab usually goes with the WS). But we're
          // still locally streaming — LiveKit publish survived. Re-assert
          // so the server broadcasts is_streaming=true again and viewers
          // get the indicator back.
          console.warn("[ws] voice_states_sync RE-ASSERT is_streaming", { channel: myVoiceChannel });
          vs._wsSend?.("voice_state_update_request", { is_streaming: true });
        }
      } else if (selfEntry) {
        // F5 recovery: backend still has us in voice (within the 35s orphan
        // grace) but our in-memory state was wiped by the reload. Re-acquire
        // a LiveKit token and resume — other users never saw us leave.
        // Tab-scoped flag check: only the ORIGINAL tab that joined voice should
        // auto-recover. A fresh tab/window must never claim voice just because
        // the backend still remembers the user being in voice from another tab.
        const recoveryAllowed = isVoiceRecoveryAllowed(selfEntry.channel_id);
        if (!recoveryAllowed) {
          console.warn("[ws] voice_states_sync F5 RECOVERY skipped — not the owning tab", { channel: selfEntry.channel_id });
          return true;
        }
        console.warn("[ws] voice_states_sync F5 RECOVERY path", { channel: selfEntry.channel_id });
        void (async () => {
          // joinVoiceChannel scopes the token request to activeServerId;
          // jump to the correct server first if different.
          if (selfEntry.server_id) {
            const srvStore = useServerStore.getState();
            if (srvStore.activeServerId !== selfEntry.server_id) {
              srvStore.setActiveServer(selfEntry.server_id);
            }
          }
          const tokenResp = await vs.joinVoiceChannel(selfEntry.channel_id, { kind: "rejoin" });
          if (tokenResp) {
            ctx.sendVoiceJoin(selfEntry.channel_id);
          }
        })();
      }
      return true;
    }

    case "voice_force_move": {
      const forceMoveData = msg.d;
      const voiceStore = useVoiceStore.getState();
      const ownedChannelId = voiceStore.pendingVoiceChannelId ?? voiceStore.currentVoiceChannelId;
      // The server delivers this event to every session of the user. Only
      // the one that owns voice may act on it: an idle tab or device running
      // leave + join would fight the real session over the same LiveKit
      // identity, and its failed join would send voice_leave and remove the
      // real session from voice.
      if (!ownedChannelId) return true;
      if (ownedChannelId === forceMoveData.channel_id) return true;
      const auth = getAuthSessionSnapshot();
      // The join must be scoped to the server that owns the voice session,
      // not the one being viewed — a moved user browsing another server
      // would otherwise be refused and dropped from voice. Read it here:
      // leaveVoiceChannel() below clears currentVoiceServerId. No
      // setActiveServer: the move must not change what the user is looking at.
      const voiceServerId = forceMoveData.server_id || voiceStore.currentVoiceServerId;

      // Preserve user's mute/deafen state across the move
      const prevMuted = voiceStore.isMuted;
      const prevDeafened = voiceStore.isDeafened;
      // Preserve server-mute/deafen too — same Discord-like "survives a
      // channel change" contract as the self-initiated switch path in
      // useVoice.ts. A moderator force-moving a server-muted user must not
      // accidentally unmute them; restoring right after leaveVoiceChannel()
      // (before joinVoiceChannel() / LiveKit even starts) closes the same
      // useInitialRoomSync race described there.
      const prevServerMuted = voiceStore.isServerMuted;
      const prevServerDeafened = voiceStore.isServerDeafened;

      voiceStore.leaveVoiceChannel();
      useVoiceStore.setState({
        isMuted: prevMuted,
        isDeafened: prevDeafened,
        isServerMuted: prevServerMuted,
        isServerDeafened: prevServerDeafened,
      });
      // Credentials embedded in the event save the token round trip. The
      // store verifies they are for this channel and this account and falls
      // back to the HTTP request otherwise.
      const request = voiceStore.joinVoiceChannel(forceMoveData.channel_id, {
        serverId: voiceServerId,
        credentials: forceMoveData.voice,
        kind: "move",
      });
      const generation = useVoiceStore.getState()._joinGeneration;
      void request.then((tokenResp) => {
        const current = useVoiceStore.getState();
        const currentAuth = getAuthSessionSnapshot();
        if (current._joinGeneration !== generation
          || currentAuth.ownerId !== auth.ownerId || currentAuth.generation !== auth.generation) return;
        if (!tokenResp) {
          useVoiceStore.getState()._wsSend?.("voice_leave", {});
          return;
        }
        if (current.currentVoiceChannelId !== forceMoveData.channel_id) return;
        ctx.sendVoiceJoin(forceMoveData.channel_id);
        playJoinSound();

        const srvState = useServerStore.getState();
        // Opening the tab navigates to it. When the voice session belongs to
        // a server other than the one in view that would pull the user out
        // of what they are browsing (and label the tab with the wrong
        // server), so the move then completes in the background.
        if (current.currentVoiceServerId && srvState.activeServerId
          && current.currentVoiceServerId !== srvState.activeServerId) return;

        const channelName = forceMoveData.channel_name
          ?? useChannelStore.getState().categories
            .flatMap((cg) => cg.channels)
            .find((ch) => ch.id === forceMoveData.channel_id)?.name
          ?? "";
        const activeSrv = srvState.activeServer
          ?? srvState.servers.find((s) => s.id === srvState.activeServerId);
        const serverInfo = activeSrv
          ? { serverId: activeSrv.id, serverName: activeSrv.name, serverIconUrl: activeSrv.icon_url }
          : undefined;
        useUIStore.getState().openTab(forceMoveData.channel_id, "voice", channelName, serverInfo);
      });
      return true;
    }

    case "voice_force_disconnect": {
      console.warn("[ws] voice_force_disconnect RECEIVED", { timestamp: new Date().toISOString() });
      const wasConnected = !!useVoiceStore.getState().currentVoiceChannelId;
      useVoiceStore.getState().handleForceDisconnect();
      if (wasConnected) playLeaveSound();
      return true;
    }

    case "voice_afk_kick": {
      console.warn("[ws] voice_afk_kick RECEIVED", { timestamp: new Date().toISOString() });
      const afkData = msg.d;
      const wasConnected = !!useVoiceStore.getState().currentVoiceChannelId;
      useVoiceStore.getState().handleAFKKick(afkData.channel_name, afkData.server_name);
      if (wasConnected) playLeaveSound();
      return true;
    }

    case "voice_replaced":
      console.warn("[ws] voice_replaced RECEIVED", { timestamp: new Date().toISOString() });
      useVoiceStore.getState().handleVoiceReplaced();
      return true;

    case "voice_passphrase_rotated": {
      // Server rotated the SFrame E2EE passphrase (typically because a
      // member was kicked/banned/moved out of the channel). We update the
      // store so subsequent LiveKit (re)connects use the new key, then
      // emit a re-key request. The just-departed user does NOT receive
      // this event — they're already off the recipient list server-side.
      const data = msg.d;
      const vs = useVoiceStore.getState();
      if (vs.currentVoiceChannelId !== data.channel_id) {
        // Stale event for a channel we're no longer in — ignore.
        return true;
      }
      if (!data.key_context || data.key_context !== vs.e2eeKeyContext) return true;
      if (!data.passphrase || !isMediaKeyVersion(data.key_index, data.key_epoch)) {
        useVoiceStore.setState({ e2eePassphrase: null, e2eeKeyIndex: null, e2eeKeyEpoch: null, e2eeKeyContext: null });
        return true;
      }
      if (vs.e2eeKeyEpoch !== null && data.key_epoch! < vs.e2eeKeyEpoch) return true;
      if (vs.e2eeKeyEpoch === data.key_epoch && vs.e2eePassphrase !== data.passphrase) {
        useVoiceStore.setState({ e2eePassphrase: null, e2eeKeyIndex: null, e2eeKeyEpoch: null, e2eeKeyContext: null }); return true;
      }
      useVoiceStore.setState({ e2eePassphrase: data.passphrase, e2eeKeyIndex: data.key_index, e2eeKeyEpoch: data.key_epoch!, e2eeKeyContext: data.key_context });
      // Admission pauses current media, installs this authoritative epoch,
      // and waits for the current owner's worker ACK before resuming.
      console.warn("[ws] voice_passphrase_rotated APPLIED", {
        channel: data.channel_id,
        timestamp: new Date().toISOString(),
      });
      return true;
    }

    case "music_bot_state": {
      // Backend pushes the full per-channel state on every queue/track/pause
      // change. We just overwrite our cache; the panel re-renders.
      const data = msg.d;
      if (data?.channel_id && data.state) {
        useVoiceStore.getState().setMusicBotState(data.channel_id, data.state);
      }
      return true;
    }

    case "music_bot_error": {
      // The server sends one event per failed track (fatal=false) and, when
      // its consecutive-failure cap trips, one more with fatal=true right
      // before the bot leaves. `reason` is a classified code, never raw
      // server error text (that stays in the server log); the reason the
      // user sees comes only from our own `music:reason_<code>` keys.
      //
      // The event is broadcast to the whole server, so only listeners in the
      // bot's voice channel get a toast — everyone else would be told about
      // a queue they never heard.
      const data = msg.d;
      if (!data?.channel_id || data.channel_id !== useVoiceStore.getState().currentVoiceChannelId) {
        return true;
      }
      console.warn("[music] playback error from server:", data);
      const addToast = useToastStore.getState().addToast;
      const rawTitle = typeof data.track_title === "string" ? data.track_title.trim() : "";
      const title = rawTitle || i18n.t("music:unknownTrack");
      // Whitelist before building the key: an unknown, missing or crafted
      // code falls back to "unknown" instead of a server-chosen i18n key.
      const code = isMusicBotErrorReason(data.reason) ? data.reason : "unknown";
      const reasonText = i18n.t(`music:reason_${code}`);
      addToast("error", i18n.t("music:playbackFailedWithReason", { title, reason: reasonText }), 8000);
      // The fatal toast is shown IN ADDITION to the per-track one: the
      // server sends the cap-tripping track's own non-fatal event right
      // before the fatal one, so this toast only adds the "bot gave up"
      // signal.
      if (data.fatal === true) {
        addToast("error", i18n.t("music:botStoppedAfterFailures", { count: data.failures }), 10000);
      }
      return true;
    }

    default:
      return false;
  }
}
