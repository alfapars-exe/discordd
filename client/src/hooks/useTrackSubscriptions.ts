/**
 * useTrackSubscriptions — explicit per-track subscription policy.
 *
 * Background: LiveKit's autoSubscribe is set to false in VoiceProvider, so
 * nothing pulls from the SFU until we say so. This hook is the single place
 * that decides which remote tracks are actually subscribed and reconciles
 * that decision against three changing inputs.
 *
 * Subscription policy:
 *
 *   - Microphone: subscribed if NOT effectively deafened (local + server).
 *     We unsubscribe when deafened rather than just muting locally because
 *     LiveKit's webAudioMix has a ~1s window after attachment where the
 *     audio element plays at its native volume — long enough to hear
 *     someone before mute kicks in.
 *
 *   - ScreenShare / ScreenShareAudio: subscribed only when the local user
 *     has opted into watching that participant's share (via
 *     watchingScreenShares). Default is unsubscribed, so screen-share
 *     bandwidth costs nothing until someone actively wants to view.
 *
 * One room-scoped reconciler owns live subscriptions and binds watch intent
 * to a tagged logical broadcast. Video republishes keep that exact intent;
 * new captures, legacy unpublishes and room/key/account changes retire it.
 */

import { useEffect } from "react";
import {
  RoomEvent,
  Track,
  type RemoteParticipant,
  type RemoteTrack,
  type RemoteTrackPublication,
  type Room,
} from "livekit-client";

import { useVoiceStore } from "../stores/voiceStore";
import { resolveUserId } from "../utils/constants";
import { logToServer } from "../api/clientLog";
import { getAuthSessionSnapshot, subscribeAuthGenerationChanges, subscribeAuthOwnerChanges } from "../api/authSessionEvents";
import { screenShareSessionId, screenShareWatchScope } from "../webrtc/screenShareSession";

export function useTrackSubscriptions(room: Room): void {
  const channel = useVoiceStore(s => s.currentVoiceChannelId);
  const join = useVoiceStore(s => s._joinGeneration);
  const keyContext = useVoiceStore(s => s.e2eeKeyContext);
  const keyEpoch = useVoiceStore(s => s.e2eeKeyEpoch);
  const keyIndex = useVoiceStore(s => s.e2eeKeyIndex);

  useEffect(() => {
    const auth = getAuthSessionSnapshot();
    const scope = screenShareWatchScope(room, [channel, join, keyContext, keyEpoch, keyIndex, auth.ownerId, auth.generation]);
    const videos = new Map<string, RemoteTrackPublication>();
    const seenVideos = new WeakSet<RemoteTrackPublication>();
    let active = true;
    let reconciling = false;
    const current = () => {
      const state = useVoiceStore.getState(), now = getAuthSessionSnapshot();
      return active && state.currentVoiceChannelId === channel && state._joinGeneration === join
        && state.e2eeKeyContext === keyContext && state.e2eeKeyEpoch === keyEpoch && state.e2eeKeyIndex === keyIndex
        && now.ownerId === auth.ownerId && now.generation === auth.generation;
    };
    const belongs = (participant: RemoteParticipant, publication?: RemoteTrackPublication) =>
      room.remoteParticipants.get(participant.identity) === participant
      && (!publication || participant.trackPublications.get(publication.trackSid) === publication);
    const isScreen = (publication: RemoteTrackPublication) =>
      publication.source === Track.Source.ScreenShare || publication.source === Track.Source.ScreenShareAudio;
    const applyScreens = () => {
      if (reconciling || !active) return;
      reconciling = true;
      try {
        const valid = current();
        if (!valid && useVoiceStore.getState().screenShareWatchScope === scope) useVoiceStore.getState().setScreenShareWatchScope(null);
        // Bind the selected video first, even when audio was announced first.
        for (const [identity, publication] of videos) {
          const participant = room.remoteParticipants.get(identity);
          if (valid && participant && belongs(participant, publication)) {
            useVoiceStore.getState().bindScreenShareWatchSession(resolveUserId(identity), screenShareSessionId(publication.trackName));
          }
        }
        room.remoteParticipants.forEach(participant => participant.trackPublications.forEach(publication => {
          if (!isScreen(publication)) return;
          const state = useVoiceStore.getState(), userId = resolveUserId(participant.identity);
          const selected = state.watchingScreenShareSessions[userId];
          const session = screenShareSessionId(publication.trackName);
          const watching = valid && !!state.watchingScreenShares[userId];
          const selectedVideo = publication.source !== Track.Source.ScreenShare || videos.get(participant.identity) === publication;
          // Tagged audio cannot gain consent before its video, nor inherit a
          // previous capture's consent while a new publication is arriving.
          publication.setSubscribed(watching && selectedVideo && (session ? selected === session : !selected));
        }));
      } finally { reconciling = false; }
    };
    const applyOther = (publication: RemoteTrackPublication) => {
      if (!current()) return;
      if (publication.source === Track.Source.Camera) publication.setSubscribed(true);
      else if (publication.source === Track.Source.Microphone) {
        const state = useVoiceStore.getState();
        publication.setSubscribed(!(state.isDeafened || state.isServerDeafened));
      }
    };
    const rememberVideo = (participant: RemoteParticipant, publication: RemoteTrackPublication) => {
      const previous = videos.get(participant.identity);
      if (seenVideos.has(publication) && previous !== publication) return false;
      // Legacy publishers cannot prove that two SIDs belong to one capture,
      // including when the replacement arrives before the old unpublish.
      if (previous && previous !== publication && !screenShareSessionId(previous.trackName)) {
        useVoiceStore.getState().removeWatchScreenShare(resolveUserId(participant.identity));
      }
      seenVideos.add(publication); videos.set(participant.identity, publication);
      return true;
    };
    const published = (publication: RemoteTrackPublication, participant: RemoteParticipant) => {
      if (!current() || !belongs(participant, publication)) return;
      if (publication.source === Track.Source.ScreenShare && !rememberVideo(participant, publication)) return;
      if (isScreen(publication)) {
        logToServer("info", "screen_share_remote_track_published", {
          publisherIdentity: participant.identity, publisherUserId: resolveUserId(participant.identity),
          source: publication.source, trackSid: publication.trackSid ?? "",
          watching: !!useVoiceStore.getState().watchingScreenShares[resolveUserId(participant.identity)],
        });
        applyScreens();
      } else applyOther(publication);
    };
    const connected = (participant: RemoteParticipant) => {
      if (!current() || !belongs(participant)) return;
      participant.trackPublications.forEach(publication => {
        if (publication.source === Track.Source.ScreenShare) {
          rememberVideo(participant, publication);
        }
        else applyOther(publication);
      });
      applyScreens();
    };
    const unpublished = (publication: RemoteTrackPublication, participant: RemoteParticipant) => {
      if (!current() || publication.source !== Track.Source.ScreenShare || videos.get(participant.identity) !== publication) return;
      const state = useVoiceStore.getState(), userId = resolveUserId(participant.identity);
      const session = screenShareSessionId(publication.trackName);
      // Exact-session consent survives only a transport publication gap. The
      // server stop/leave/snapshot and a different session name retire it.
      if (!session || state.watchingScreenShareSessions[userId] !== session) {
        videos.delete(participant.identity);
        state.removeWatchScreenShare(userId);
      }
      state.clearScreenShareQualityGrade(userId);
    };
    const disconnected = (participant: RemoteParticipant) => {
      if (!current()) return;
      const replacement = room.remoteParticipants.get(participant.identity);
      if (replacement && replacement !== participant) return;
      videos.delete(participant.identity);
      const state = useVoiceStore.getState(), userId = resolveUserId(participant.identity);
      state.removeWatchScreenShare(userId);
      state.clearScreenShareQualityGrade(userId);
    };
    const changed = () => {
      applyScreens();
      if (current()) room.remoteParticipants.forEach(participant => participant.trackPublications.forEach(applyOther));
    };
    useVoiceStore.getState().setScreenShareWatchScope(scope);
    room.on(RoomEvent.TrackPublished, published).on(RoomEvent.ParticipantConnected, connected)
      .on(RoomEvent.TrackUnpublished, unpublished).on(RoomEvent.ParticipantDisconnected, disconnected);
    const offStore = useVoiceStore.subscribe((state, previous) => {
      if (state.watchingScreenShares !== previous.watchingScreenShares
        || state.watchingScreenShareSessions !== previous.watchingScreenShareSessions
        || state.isDeafened !== previous.isDeafened || state.isServerDeafened !== previous.isServerDeafened || !current()) changed();
    });
    const offOwner = subscribeAuthOwnerChanges(changed), offGeneration = subscribeAuthGenerationChanges(changed);
    room.remoteParticipants.forEach(connected);
    return () => {
      active = false; offStore(); offOwner(); offGeneration();
      room.off(RoomEvent.TrackPublished, published).off(RoomEvent.ParticipantConnected, connected)
        .off(RoomEvent.TrackUnpublished, unpublished).off(RoomEvent.ParticipantDisconnected, disconnected);
    };
  }, [room, channel, join, keyContext, keyEpoch, keyIndex]);

  // Effect 5 (diagnostic only): emit when ScreenShare tracks actually arrive
  // on this viewer's SFU connection. This is the final round-trip
  // confirmation: publisher published, SFU forwarded, viewer subscribed
  // AND the SDK has the live track in hand. Mismatch against the publisher's
  // own screen_share_publish_details row tells us which leg of the path
  // broke (publish vs. SFU vs. subscribe).
  useEffect(() => {
    function handleTrackSubscribed(
      track: RemoteTrack,
      publication: RemoteTrackPublication,
      participant: RemoteParticipant,
    ) {
      if (
        publication.source !== Track.Source.ScreenShare &&
        publication.source !== Track.Source.ScreenShareAudio
      ) {
        return;
      }
      // dimensions is on RemoteVideoTrack only — narrow via kind. Audio
      // tracks have no dimensions and return null here.
      const dims = track.kind === Track.Kind.Video
        ? (track as unknown as { dimensions?: { width: number; height: number } }).dimensions
        : undefined;
      logToServer("info", "screen_share_remote_track_subscribed", {
        publisherIdentity: participant.identity,
        publisherUserId: resolveUserId(participant.identity),
        source: publication.source,
        trackSid: publication.trackSid ?? "",
        width: dims?.width ?? 0,
        height: dims?.height ?? 0,
        muted: track.isMuted ?? null,
      });
    }

    function handleTrackUnsubscribed(
      _track: RemoteTrack,
      publication: RemoteTrackPublication,
      participant: RemoteParticipant,
    ) {
      if (
        publication.source !== Track.Source.ScreenShare &&
        publication.source !== Track.Source.ScreenShareAudio
      ) {
        return;
      }
      logToServer("info", "screen_share_remote_track_unsubscribed", {
        publisherIdentity: participant.identity,
        publisherUserId: resolveUserId(participant.identity),
        source: publication.source,
        trackSid: publication.trackSid ?? "",
      });
    }

    room.on(RoomEvent.TrackSubscribed, handleTrackSubscribed);
    room.on(RoomEvent.TrackUnsubscribed, handleTrackUnsubscribed);
    return () => {
      room.off(RoomEvent.TrackSubscribed, handleTrackSubscribed);
      room.off(RoomEvent.TrackUnsubscribed, handleTrackUnsubscribed);
    };
  }, [room]);
}
