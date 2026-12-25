/**
 * Records the voice channel, only the people who agreed to it (the web's
 * ConsentClipRecorder). A phone has no MediaRecorder and nothing that mixes the
 * room, but @livekit/react-native can hand over the sound of a single track:
 * 10 ms of 16 bit samples at a time. They are added up here.
 */
import { DeviceEventEmitter, NativeModules } from 'react-native';
import { RoomEvent, Track, type Room } from 'livekit-client';
import { create } from 'zustand';
import {
  getClipConsent,
  startClipRecording,
  stopClipRecording,
} from '../../../client/src/api/clipRecording';
import i18n from '../../../client/src/i18n';
import { useToastStore } from '../../../client/src/stores/toastStore';
import { useVoiceStore } from '../../../client/src/stores/voiceStore';
import { fromBase64 } from '../client/bytes';

/** Samples per second; enough for voices, and half the memory of what arrives. */
const RATE = 24_000;
const PER_CHUNK = RATE / 100;
/** The clip is held in memory: 10 minutes are 29 MB. */
export const LONGEST = 10 * 60_000;
const ASK_EVERY = 2_000;
/** Without a newer answer nobody counts as agreeing any more. */
const CONSENT_LASTS = 6_000;

type ClipState = {
  /** While recording: how many people are left out. */
  leftOut?: number;
  /** The last recording, until this person leaves the channel. */
  clip?: File;
};
export const useClip = create<ClipState>(() => ({}));

/** The sound of several people on one time line, in blocks of a second. */
class Mix {
  private readonly startedAt = Date.now();
  private readonly blocks: Int16Array[] = [];

  duration = () => Date.now() - this.startedAt;
  now = () => Math.floor((this.duration() * RATE) / 1000);

  add(samples: Int16Array, at: number) {
    // 10 ms of one channel are at most 480 samples; more are two channels, taking turns.
    const channels = samples.length > 480 ? 2 : 1;
    const frames = samples.length / channels;
    for (let index = 0; index < PER_CHUNK; index++) {
      const from = Math.floor((index * frames) / PER_CHUNK);
      const to = Math.max(from + 1, Math.floor(((index + 1) * frames) / PER_CHUNK));
      let sum = 0;
      for (let frame = from; frame < to; frame++) sum += samples[frame * channels] ?? 0;
      const place = at + index;
      const block = (this.blocks[Math.floor(place / RATE)] ??= new Int16Array(RATE));
      const loud = block[place % RATE]! + sum / (to - from);
      block[place % RATE] = Math.max(-32768, Math.min(32767, loud));
    }
  }

  wav(): BlobPart[] {
    const length = this.now();
    const head = new DataView(new ArrayBuffer(44));
    const word = (at: number, text: string) =>
      [...text].forEach((letter, index) => head.setUint8(at + index, letter.charCodeAt(0)));
    word(0, 'RIFF');
    head.setUint32(4, 36 + length * 2, true);
    word(8, 'WAVEfmt ');
    head.setUint32(16, 16, true);
    head.setUint16(20, 1, true); // Plain samples,
    head.setUint16(22, 1, true); // one channel.
    head.setUint32(24, RATE, true);
    head.setUint32(28, RATE * 2, true);
    head.setUint16(32, 2, true);
    head.setUint16(34, 16, true);
    word(36, 'data');
    head.setUint32(40, length * 2, true);
    const parts: BlobPart[] = [head];
    for (let at = 0; at < length; at += RATE) {
      const block = this.blocks[at / RATE] ?? new Int16Array(RATE);
      parts.push(block.subarray(0, length - at) as Int16Array<ArrayBuffer>);
    }
    return parts;
  }
}

type Source = { trackId: string; connection: number; tag: string; next?: number };
type Place = { serverId: string; channelId: string };

const events = [
  RoomEvent.TrackSubscribed,
  RoomEvent.TrackUnsubscribed,
  RoomEvent.TrackMuted,
  RoomEvent.TrackUnmuted,
  RoomEvent.LocalTrackPublished,
  RoomEvent.LocalTrackUnpublished,
  RoomEvent.ParticipantDisconnected,
];

class Recording {
  readonly mix = new Mix();
  private sources: Source[] = [];
  private agreed = new Set<string>();
  private agreedAt = 0;
  private over = false;
  private readonly poll = setInterval(() => void this.ask(), ASK_EVERY);
  private readonly sound = DeviceEventEmitter.addListener('LK_AUDIO_DATA', (chunk) =>
    this.hear(chunk),
  );

  constructor(readonly room: Room, readonly place: Place, readonly id: string) {
    events.forEach((event) => room.on(event, this.connect));
  }

  /** Who may be recorded from now on. */
  allow(included: string[], excluded: string[]) {
    this.agreed = new Set(included);
    this.agreedAt = Date.now();
    useClip.setState({ leftOut: excluded.length });
    this.connect();
  }

  private async ask() {
    if (this.mix.duration() >= LONGEST) return void stopClip();
    const { serverId, channelId } = this.place;
    const answer = await getClipConsent(serverId, channelId).catch(() => undefined);
    if (this.over || !answer?.success || !answer.data) return;
    this.allow(answer.data.included_user_ids, answer.data.excluded_user_ids);
  }

  /** Listens to the microphones of those who agreed, and to no other track. */
  private connect = () => {
    const { localParticipant, remoteParticipants } = this.room;
    const tracks = [localParticipant, ...remoteParticipants.values()].flatMap((person) => {
      const microphone = person.getTrackPublication(Track.Source.Microphone);
      const track = microphone?.track?.mediaStreamTrack;
      if (!track || microphone!.isMuted || !this.agreed.has(person.identity)) return [];
      const { _peerConnectionId } = track as unknown as { _peerConnectionId?: number };
      return [{ trackId: track.id, connection: _peerConnectionId ?? -1 }];
    });
    this.sources = this.sources.filter((source) => {
      const wanted = tracks.some(({ trackId }) => trackId === source.trackId);
      if (!wanted) this.disconnect(source);
      return wanted;
    });
    for (const { trackId, connection } of tracks) {
      if (this.sources.some((source) => source.trackId === trackId)) continue;
      try {
        const { LivekitReactNativeModule: phone } = NativeModules;
        const tag = phone.createAudioSinkListener(connection, trackId) as string;
        this.sources.push({ trackId, connection, tag });
      } catch {
        // The track has just gone; an event says when there is another.
      }
    }
  };

  private disconnect({ tag, connection, trackId }: Source) {
    try {
      NativeModules.LivekitReactNativeModule.deleteAudioSinkListener(tag, connection, trackId);
    } catch {
      // Gone together with its track.
    }
  }

  private hear({ id, data }: { id: string; data: string }) {
    const source = this.sources.find(({ tag }) => tag === id);
    if (!source || Date.now() - this.agreedAt > CONSENT_LASTS) return;
    const now = this.mix.now();
    // One after the other as they were said, however unevenly they arrive.
    const at = source.next === undefined || Math.abs(now - source.next) > RATE ? now : source.next;
    source.next = at + PER_CHUNK;
    this.mix.add(new Int16Array(fromBase64(data).buffer), at);
  }

  end() {
    this.over = true;
    clearInterval(this.poll);
    this.sound.remove();
    events.forEach((event) => this.room.off(event, this.connect));
    this.sources.forEach((source) => this.disconnect(source));
    this.sources = [];
    const { serverId, channelId } = this.place;
    // The recording is over here whether or not the server hears of it.
    stopClipRecording(serverId, channelId, this.id, this.mix.duration()).catch(() => {});
  }
}

let current: Recording | undefined;
let starting = false;

export async function startClip(room: Room) {
  const { currentVoiceServerId: serverId, currentVoiceChannelId: channelId } =
    useVoiceStore.getState();
  if (current || starting || !serverId || !channelId) return;
  starting = true;
  const answer = await startClipRecording(serverId, channelId).catch(() => undefined);
  starting = false;
  const id = answer?.success && answer.data?.recording_id;
  if (!answer?.data || !id) {
    useToastStore.getState().addToast('error', i18n.t('voice:clipRecordingStartFailed'));
    return;
  }
  if (left.has(room)) {
    stopClipRecording(serverId, channelId, id, 0).catch(() => {});
    return;
  }
  useClip.setState({ clip: undefined });
  current = new Recording(room, { serverId, channelId }, id);
  current.allow(answer.data.included_user_ids, answer.data.excluded_user_ids);
}

export function stopClip() {
  if (!current) return;
  const { mix } = current;
  current.end();
  current = undefined;
  const clip = new File(mix.wav(), `hichat-clip-${Date.now()}.wav`, { type: 'audio/wav' });
  useClip.setState({ leftOut: undefined, clip });
}

const left = new WeakSet<Room>();

/** The connection is gone, perhaps to come back: what was recorded stays. */
export function leaveClip(room: Room) {
  left.add(room);
  stopClip();
}

// The channel was left: what was not saved is gone.
useVoiceStore.subscribe((now, before) => {
  if (now.currentVoiceChannelId === before.currentVoiceChannelId) return;
  current?.end();
  current = undefined;
  useClip.setState({ leftOut: undefined, clip: undefined });
});

/** Plays a clip and answers with the way to stop it. */
export function playClip(clip: File, ended: () => void) {
  const context = new AudioContext();
  let over = false;
  const stop = () => {
    if (over) return;
    over = true;
    void context.close();
    ended();
  };
  const play = async () => {
    const buffer = await context.decodeAudioData(await clip.arrayBuffer());
    if (over) return;
    const source = context.createBufferSource();
    source.buffer = buffer;
    source.connect(context.destination);
    source.onended = stop;
    source.start();
  };
  play().catch(() => {
    if (!over) useToastStore.getState().addToast('error', i18n.t('soundboard:playbackFailed'));
    stop();
  });
  return stop;
}
