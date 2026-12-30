import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { RoomEvent, type LocalTrackPublication, type Room } from "livekit-client";
import { useTranslation } from "react-i18next";
import { getAuthSessionSnapshot, subscribeAuthGenerationChanges, subscribeAuthOwnerChanges } from "../../api/authSessionEvents";
import { captureAdmissionCurrent, subscribeCaptureAdmission, type CaptureAdmissionClose } from "../../audio/microphoneAdmission";
import { PARKED_SCREEN_SHARE_TIMEOUT_MS } from "../../webrtc/parkedScreenShare";
import { useGroupDMStore } from "../../stores/groupDMStore";
import { useVoiceStore } from "../../stores/voiceStore";
import { useScreenSharePublishDefaults } from "../../hooks/useScreenSharePublishDefaults";
import { useDisplayInfo } from "../../hooks/useDisplayInfo";
import { GroupScreenShareSession,type GroupShareAudioStatus } from "./GroupScreenShareSession";
import PrivateScreenQualityControls from "../voice/PrivateScreenQualityControls";

/** Stays mounted while admission is closed, so a share interrupted only by an SDK
 * reconnect or key rotation on this Room keeps its captured source. */
export default function GroupScreenShareControl({ room, admitted, groupId, keyEpoch, isCurrentSession }: { room: Room; admitted: boolean; groupId: string; keyEpoch?: number; isCurrentSession?: () => boolean }) {
  const { t } = useTranslation("voice");
  const defaults = useScreenSharePublishDefaults(), display = useDisplayInfo();
  const latestDefaults = useRef(defaults); useLayoutEffect(() => { latestDefaults.current = defaults; }, [defaults]);
  const session = useRef<GroupScreenShareSession | null>(null), mounted = useRef(false);
  const[audioRequested,setAudioRequested]=useState(false),[audioStatus,setAudioStatus]=useState<GroupShareAudioStatus>("off");
  const [sharing, setSharing] = useState(false), [pending, setPending] = useState(false), [suspended, setSuspended] = useState(false), [error, setError] = useState(false);
  const [owner] = useState(getAuthSessionSnapshot);
  const latest = useRef(isCurrentSession); useLayoutEffect(() => { latest.current = isCurrentSession; }, [isCurrentSession]);
  const epoch = useRef(keyEpoch); useLayoutEffect(() => { epoch.current = keyEpoch; }, [keyEpoch]);
  const deadline = useRef<number | undefined>(undefined);
  /** `anyEpoch`: an established share outlives a key rotation; admission pauses its media meanwhile. */
  const current = (anyEpoch = false) => {
    const auth = getAuthSessionSnapshot(), groups = useGroupDMStore.getState();
    return mounted.current && !!owner.ownerId && auth.ownerId === owner.ownerId && auth.generation === owner.generation
      && groups.ownerId === owner.ownerId && groups.authGeneration === owner.generation
      && groups.groups.some(group => group.id === groupId && (anyEpoch || group.key_epoch === epoch.current)) && (!latest.current || latest.current());
  };
  const clearDeadline = () => { window.clearTimeout(deadline.current); deadline.current = undefined; };
  const stop = () => { const source = session.current; session.current = null; clearDeadline(); source?.dispose(); if (mounted.current) { setSharing(false); setPending(false); setSuspended(false); setAudioStatus("off"); } };
  const applyQuality = (source: GroupScreenShareSession, publish: typeof defaults.screenSharePublish) => {
    void source.update(useVoiceStore.getState(), publish).then(() => {
      if (session.current === source && current()) setError(false);
    }).catch(() => { if (session.current === source && current()) { if (!source.active) stop(); setError(true); } });
  };
  // eslint-disable-next-line react-hooks/exhaustive-deps
  useLayoutEffect(() => { if (isCurrentSession && !isCurrentSession()) stop(); }, [isCurrentSession]);
  useLayoutEffect(() => {
    mounted.current = true;
    const fence = () => {
      // Permissions are rechecked on resume; the SDK refreshes them while it reconnects.
      if (!current(session.current?.isEstablished) || (deadline.current === undefined && room.localParticipant.permissions?.canPublish !== true)) stop();
    };
    const close = () => stop();
    const admissionClosed = (reason: CaptureAdmissionClose) => {
      if (reason !== "suspend" || !current(true) || !session.current?.suspend()) { stop(); return; }
      setSuspended(true);
      deadline.current ??= window.setTimeout(stop, PARKED_SCREEN_SHARE_TIMEOUT_MS);
    };
    // A full SDK reconnect unpublishes and republishes the audio it keeps.
    const audioUnpublished=(pub:LocalTrackPublication)=>{const source=session.current;if(current()&&captureAdmissionCurrent(room.localParticipant)&&source?.ownsAudio(pub.track)){source.stopAudio();setAudioStatus("ended");}};
    room.on(RoomEvent.LocalTrackUnpublished,audioUnpublished);
    const unsubscribers = [useGroupDMStore.subscribe(fence), subscribeAuthGenerationChanges(fence), subscribeAuthOwnerChanges(fence), subscribeCaptureAdmission(room.localParticipant, admissionClosed)];
    room.on(RoomEvent.Disconnected, close); room.on(RoomEvent.ParticipantPermissionsChanged, fence);
    return () => { room.off(RoomEvent.LocalTrackUnpublished,audioUnpublished); mounted.current = false; stop(); unsubscribers.forEach(unsubscribe => unsubscribe()); room.off(RoomEvent.Disconnected, close); room.off(RoomEvent.ParticipantPermissionsChanged, fence); };
    // Each component is one Room/membership lease; refs provide the live callback and epoch.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [room, groupId, owner]);
  useEffect(() => {
    const source = session.current;
    // Still the render from before the suspension: wait for the re-admitted one.
    if (!source || !suspended || !admitted || !captureAdmissionCurrent(room.localParticipant)) return;
    if (!current() || !source.resume()) { stop(); return; }
    clearDeadline();
    setSuspended(false);
    // Quality changed while paused was not applied.
    applyQuality(source, latestDefaults.current.screenSharePublish);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [admitted, suspended, keyEpoch, room]);
  useEffect(() => {
    if (session.current) applyQuality(session.current, defaults.screenSharePublish);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [defaults.screenSharePublish, room, groupId]);
  const toggle = async () => {
    if (session.current) { stop(); return; }
    if (!current()) return;
    const source: GroupScreenShareSession = new GroupScreenShareSession(room, () => session.current === source && current(), display,status=>{if(session.current===source&&current())setAudioStatus(status);});
    session.current = source; setPending(true); setError(false);
    try {
      const started = await source.start(useVoiceStore.getState(), defaults.screenSharePublish, defaults.screenShareCapture.contentHint,audioRequested);
      if (session.current !== source || !current()) { source.dispose(); return; }
      if (!started) { stop(); setError(true); return; }
      source.onEnded(() => { if (session.current === source) stop(); });
      setSharing(true); setPending(false);
      // A preference changed while the picker was open must apply to this source too.
      await source.update(useVoiceStore.getState(), latestDefaults.current.screenSharePublish).catch(() => {
        if (session.current === source && current()) { if (!source.active) stop(); setError(true); }
      });
    } catch { if (session.current === source && current()) { stop(); setError(true); } }
  };
  // While paused the only control is stopping the share.
  if (!admitted) return suspended ? <button type="button" aria-pressed={sharing} onClick={stop}>{t("screenShare")}</button> : null;
  return <><button type="button" aria-pressed={sharing} onClick={() => void toggle()}>{t("screenShare")}{pending ? "\u2026" : ""}</button>
    <PrivateScreenQualityControls audio={{enabled:audioRequested,disabled:pending||sharing,onChange:setAudioRequested}} />
    {audioStatus==="shared"&&<><span role="status">{t("privateScreenAudioShared")}</span><button type="button" onClick={()=>{session.current?.stopAudio();setAudioRequested(false);setAudioStatus("off");}}>{t("privateScreenAudioStop")}</button></>}
    {audioStatus==="starting"&&<span role="status">{t("privateScreenAudioStarting")}</span>}
    {["unavailable","ended","not_returned"].includes(audioStatus)&&<span role={audioStatus==="not_returned"?"status":"alert"}>{t(audioStatus==="not_returned"?"privateScreenAudioNotReturned":"privateScreenAudioUnavailable")}</span>}{error && <span role="alert">{t("screenShareQualityFailed")}</span>}</>;
}
