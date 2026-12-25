/**
 * A pretend LiveKit room, in place of the class of that name:
 *
 *   jest.mock('livekit-client', () => require('../../test/room').livekit());
 *
 * Everything around it is real: the admission, the keys, the encryption and the
 * tracks. Like the real one it makes a sender before it publishes.
 */
import { EventEmitter } from 'events';
import type { BaseE2EEManager } from 'livekit-client';

const actual = jest.requireActual('livekit-client') as typeof import('livekit-client');
const { ConnectionState, LocalVideoTrack, ParticipantEvent, RoomEvent, Track, TrackEvent } = actual;
type TrackLike = {
  sid?: string;
  source: string;
  kind: string;
  mediaStreamTrack: MediaStreamTrack;
  sender?: unknown;
  stop: () => void;
};
let made = 0;

class Participant extends EventEmitter {
  trackPublications = new Map<string, any>();
  isE2EEEnabled = false;
  name = '';
  volumes: Record<string, number> = {};
  constructor(readonly room: FakeRoom, public identity = '') {
    super();
    this.setMaxListeners(50);
  }
  getTrackPublication = (source: string) =>
    [...this.trackPublications.values()].find((one) => one.source === source);
  getTrackPublications = () => [...this.trackPublications.values()];
  setVolume(volume: number, source = Track.Source.Microphone as string) {
    this.volumes[source] = volume;
  }
}

class LocalParticipant extends Participant {
  async createTracks(options: { video?: unknown }) {
    const stream = await navigator.mediaDevices.getUserMedia(options as MediaStreamConstraints);
    return stream.getVideoTracks().map((track) => new LocalVideoTrack(track));
  }
  async createScreenTracks(options: object) {
    const stream = await navigator.mediaDevices.getDisplayMedia(options);
    return stream.getVideoTracks().map((media) => {
      const track = new LocalVideoTrack(media);
      track.source = Track.Source.ScreenShare;
      return track;
    });
  }
  async publishTrack(track: TrackLike, options: { source?: string } = {}) {
    if (options.source) track.source = options.source;
    track.sender = { id: `sender${++made}` };
    this.emit(ParticipantEvent.LocalSenderCreated, track.sender, track);
    await null;
    const publication = Object.assign(new EventEmitter(), {
      track,
      trackSid: `sid${made}`,
      source: track.source,
      kind: track.kind,
      options,
      isMuted: false,
    });
    Object.defineProperty(publication, 'isMuted', {
      get: () => (track as unknown as { isMuted: boolean }).isMuted,
    });
    track.sid = publication.trackSid;
    this.trackPublications.set(publication.trackSid, publication);
    this.room.published.push(track.source);
    this.room.emit(RoomEvent.LocalTrackPublished, publication, this);
    for (const event of [RoomEvent.TrackMuted, RoomEvent.TrackUnmuted]) {
      const own = event === RoomEvent.TrackMuted ? TrackEvent.Muted : TrackEvent.Unmuted;
      (track as unknown as EventEmitter).on(own, () => this.room.emit(event, publication, this));
    }
    track.mediaStreamTrack.addEventListener('ended', () => void this.unpublishTrack(track));
    return publication;
  }
  async unpublishTrack(track: TrackLike, stop = true) {
    const publication = this.getTrackPublications().find((one) => one.track === track);
    if (!publication) return undefined;
    this.trackPublications.delete(publication.trackSid);
    track.sender = undefined;
    if (stop) track.stop();
    this.emit(ParticipantEvent.LocalTrackUnpublished, publication);
    this.room.emit(RoomEvent.LocalTrackUnpublished, publication, this);
    return publication;
  }
  async setScreenShareEnabled(on: boolean, capture?: object, publish?: object) {
    const known = this.getTrackPublication(Track.Source.ScreenShare);
    if (!on) return known && this.unpublishTrack(known.track);
    if (known) return known;
    const [track] = await this.createScreenTracks(capture ?? {});
    return this.publishTrack(track as never, publish as never);
  }
}

export class FakeRoom extends EventEmitter {
  static last: FakeRoom;
  /** Answers the next connections, in place of a connection. */
  static refuse?: Error;
  static all: FakeRoom[] = [];
  state: string = ConnectionState.Disconnected;
  /** The sources in the order they were published. */
  published: string[] = [];
  localParticipant: LocalParticipant;
  remoteParticipants = new Map<string, Participant>();
  connections: { url: string; token: string; options: object }[] = [];
  constructor(readonly options: { e2ee: { e2eeManager: BaseE2EEManager } } & Record<string, any>) {
    super();
    this.localParticipant = new LocalParticipant(this);
    const { e2eeManager } = options.e2ee;
    e2eeManager.setup(this as never);
    (e2eeManager as unknown as EventEmitter).on(
      actual.EncryptionEvent.EncryptionError,
      (error: Error) => this.emit(RoomEvent.EncryptionError, error, this.localParticipant),
    );
    FakeRoom.last = this;
    FakeRoom.all.push(this);
  }
  async setE2EEEnabled(on: boolean) {
    this.localParticipant.isE2EEEnabled = on;
  }
  getParticipantByIdentity(identity: string) {
    return identity === this.localParticipant.identity
      ? this.localParticipant
      : this.remoteParticipants.get(identity);
  }
  async connect(url: string, token: string, options: object) {
    this.connections.push({ url, token, options });
    if (FakeRoom.refuse) throw FakeRoom.refuse;
    this.localParticipant.identity = JSON.parse(atob(token.split('.')[1]!)).sub;
    this.emit(RoomEvent.SignalConnected);
    await null;
    this.setState(ConnectionState.Connected);
    this.emit(RoomEvent.Connected);
  }
  async disconnect() {
    this.drop(actual.DisconnectReason.CLIENT_INITIATED);
  }
  /** The connection ends, for a reason of LiveKit's. */
  drop(reason: number) {
    if (this.state === ConnectionState.Disconnected) return;
    this.localParticipant.getTrackPublications().forEach(({ track }) => track.stop());
    this.setState(ConnectionState.Disconnected);
    this.emit(RoomEvent.Disconnected, reason);
  }
  setState(state: string) {
    this.state = state;
    this.emit(RoomEvent.ConnectionStateChanged, state);
  }
  /** Somebody else in the room, sending from the given sources. */
  enter(identity: string, ...sources: string[]) {
    const person = new Participant(this, identity);
    this.remoteParticipants.set(identity, person);
    for (const source of sources) {
      const kind = source === 'microphone' || source === 'screen_share_audio' ? 'audio' : 'video';
      const publication: any = {
        trackSid: `${identity}-${source}`,
        source,
        kind,
        isMuted: false,
        isEncrypted: true,
        track: undefined,
        subscribed: undefined,
        setSubscribed: (on: boolean) => {
          if (publication.subscribed === on) return;
          publication.subscribed = on;
          publication.track = on
            ? { kind, source, receiver: { id: publication.trackSid } }
            : undefined;
          this.emit(
            on ? RoomEvent.TrackSubscribed : RoomEvent.TrackUnsubscribed,
            publication.track ?? { kind, source },
            publication,
            person,
          );
        },
      };
      person.trackPublications.set(publication.trackSid, publication);
    }
    this.emit(RoomEvent.ParticipantConnected, person);
    sources.forEach((source) =>
      this.emit(RoomEvent.TrackPublished, person.getTrackPublication(source), person),
    );
    return person;
  }
  static reset() {
    FakeRoom.refuse = undefined;
    FakeRoom.all.length = 0;
    FakeRoom.last = undefined as never;
  }
}

export const livekit = () => ({ ...actual, Room: FakeRoom });
