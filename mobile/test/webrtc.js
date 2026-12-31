/** Remembers what @livekit/react-native-webrtc was asked to do, in order. */
const log = [];
let made = 0;

class RTCKeyProvider {
  id = `keys${++made}`;
  async setSharedKey(key, index) {
    log.push(`${this.id} key ${index} ${key}`);
    return true;
  }
  async setSifTrailer() {}
  async dispose() {
    log.push(`${this.id} gone`);
  }
}

class RTCFrameCryptor {
  enabled = false;
  index = 0;
  listeners = [];
  constructor(name) {
    this.name = name;
  }
  addEventListener(_type, listener) {
    this.listeners.push(listener);
  }
  async setKeyIndex(index) {
    log.push(`${this.name} index ${index}`);
    this.index = index;
    return true;
  }
  async setEnabled(enabled) {
    log.push(`${this.name} ${enabled ? 'on' : 'off'}`);
    this.enabled = enabled && !module.exports.broken;
    return this.enabled;
  }
  getEnabled = async () => this.enabled;
  getKeyIndex = async () => this.index;
  async dispose() {
    log.push(`${this.name} gone`);
  }
}

const cryptors = {};
const create = (kind) => (participant, transport) => {
  const name = `${kind} ${participant} ${transport.id}`;
  return (cryptors[name] = new RTCFrameCryptor(name));
};

/** A track of a microphone, a camera or the screen; `live` lists those not stopped. */
class MediaStreamTrack extends EventTarget {
  id = `track${++made}`;
  enabled = true;
  muted = false;
  readyState = 'live';
  settings = {};
  constructor(kind) {
    super();
    this.kind = kind;
    media.live.add(this);
  }
  stop() {
    this.readyState = 'ended';
    media.live.delete(this);
  }
  /** As when the phone takes the device away. */
  end() {
    this.stop();
    this.dispatchEvent(new Event('ended'));
  }
  getSettings() {
    return this.settings;
  }
  getConstraints() {
    return {};
  }
  async applyConstraints(constraints) {
    Object.assign(this.settings, constraints);
  }
  clone() {
    return new MediaStreamTrack(this.kind);
  }
  _setVolume(volume) {
    this.volume = volume;
  }
}
class MediaStream {
  id = `stream${++made}`;
  constructor(tracks = []) {
    this.tracks = [...(tracks.getTracks?.() ?? tracks)];
  }
  getTracks = () => [...this.tracks];
  getAudioTracks = () => this.tracks.filter((track) => track.kind === 'audio');
  getVideoTracks = () => this.tracks.filter((track) => track.kind === 'video');
  addTrack = (track) => void this.tracks.push(track);
  removeTrack = (track) => void (this.tracks = this.tracks.filter((other) => other !== track));
  toURL = () => this.id;
}
const refused = () => Object.assign(new Error('refused'), { name: 'NotAllowedError' });

/** The phone's devices: which it lets us use, and what is running. */
const media = {
  live: new Set(),
  asked: [],
  /** What the person was asked to allow; `answer` holds the answer back. */
  questions: [],
  answer: undefined,
  allowed: { microphone: true, camera: true, screen: true },
  reset() {
    this.live.clear();
    this.asked.length = 0;
    this.questions = [];
    this.answer = undefined;
    this.allowed = { microphone: true, camera: true, screen: true };
  },
};
const mediaDevices = {
  async getUserMedia({ audio, video }) {
    if (audio) media.asked.push('microphone');
    if (video) media.asked.push('camera');
    // As the package does it: what is refused is only missing, unless nothing is left.
    const kinds = [
      ...(audio && media.allowed.microphone ? ['audio'] : []),
      ...(video && media.allowed.camera ? ['video'] : []),
    ];
    if (!kinds.length) throw refused();
    return new MediaStream(kinds.map((kind) => new MediaStreamTrack(kind)));
  },
  async getDisplayMedia() {
    media.asked.push('screen');
    if (!media.allowed.screen) throw refused();
    return new MediaStream([new MediaStreamTrack('video')]);
  },
  enumerateDevices: async () => [],
  addEventListener() {},
  removeEventListener() {},
};

/** The connection of a call between two people; `last` is the newest one. */
class RTCPeerConnection extends EventTarget {
  static last;
  transceivers = [];
  candidates = [];
  signalingState = 'stable';
  connectionState = 'new';
  localDescription = null;
  remoteDescription = null;
  constructor() {
    super();
    RTCPeerConnection.last = this;
  }
  addTransceiver(what, _options, offered = false) {
    const track = typeof what === 'string' ? null : what;
    const kind = track?.kind ?? what;
    const sender = {
      track,
      parameters: { encodings: [{}] },
      getParameters: () => sender.parameters,
      setParameters: async (parameters) => void (sender.parameters = parameters),
      replaceTrack: async (next) => void (sender.track = next),
      getStats: async () => new Map(),
    };
    const one = {
      kind,
      mid: String(this.transceivers.length),
      sender,
      receiver: { track: new MediaStreamTrack(kind), getStats: async () => new Map() },
      direction: 'sendrecv',
      currentDirection: null,
      setCodecPreferences() {},
    };
    media.live.delete(one.receiver.track);
    this.transceivers.push(one);
    // One that answers an offer needs no offer of its own.
    if (!offered) queueMicrotask(() => this.onnegotiationneeded?.());
    return one;
  }
  addTrack(track) {
    const free = this.transceivers.find((one) => one.kind === track.kind && !one.sender.track);
    if (free) free.sender.track = track;
    if (free) queueMicrotask(() => this.onnegotiationneeded?.());
    return (free ?? this.addTransceiver(track)).sender;
  }
  getTransceivers = () => this.transceivers;
  getSenders = () => this.transceivers.map((one) => one.sender);
  getReceivers = () => this.transceivers.map((one) => one.receiver);
  describe(type) {
    const lines = this.transceivers.flatMap(({ kind, mid }) => [
      `m=${kind} 9 UDP/TLS/RTP/SAVPF 96`,
      `a=mid:${mid}`,
      'a=sendrecv',
    ]);
    return { type, sdp: ['v=0', ...lines, ''].join('\r\n') };
  }
  createOffer = async () => this.describe('offer');
  createAnswer = async () => this.describe('answer');
  settle(type, offered) {
    this.signalingState = type === 'offer' ? offered : 'stable';
    if (type === 'answer') for (const one of this.transceivers) one.currentDirection = 'sendrecv';
    this.dispatchEvent(new Event('signalingstatechange'));
  }
  async setLocalDescription(description) {
    this.localDescription = description;
    this.settle(description.type, 'have-local-offer');
  }
  async setRemoteDescription(description) {
    this.remoteDescription = description;
    this.settle(description.type, 'have-remote-offer');
    const kinds = [...description.sdp.matchAll(/^m=(\w+)/gm)].map((match) => match[1]);
    kinds.forEach((kind, index) => {
      const one = this.transceivers[index] ?? this.addTransceiver(kind, {}, true);
      if (one.heard) return;
      one.heard = true;
      this.ontrack?.({ track: one.receiver.track, transceiver: one, streams: [] });
    });
  }
  addIceCandidate = async (candidate) => void this.candidates.push(candidate);
  getStats = async () => new Map();
  change(state) {
    this.connectionState = state;
    this.onconnectionstatechange?.();
  }
  close() {
    this.signalingState = this.connectionState = 'closed';
  }
}

if (!global.MediaStream) {
  Object.assign(global, { MediaStream, MediaStreamTrack, RTCPeerConnection });
  Object.defineProperty(navigator, 'mediaDevices', { value: mediaDevices, configurable: true });
}

module.exports = {
  media,
  mediaDevices,
  MediaStream,
  MediaStreamTrack,
  RTCPeerConnection,
  RTCView: (props) =>
    require('react').createElement(require('react-native').View, {
      testID: `stream-${props.streamURL}`,
    }),
  permissions: {
    request: async ({ name }) => {
      media.questions.push(name);
      await media.answer;
      return media.allowed[name];
    },
    query: async ({ name }) => (media.allowed[name] ? 'granted' : 'denied'),
  },
  broken: false,
  log,
  cryptors,
  RTCFrameCryptorAlgorithm: { kAesGcm: 0 },
  RTCFrameCryptorState: {
    FrameCryptorStateEncryptionFailed: 2,
    FrameCryptorStateMissingKey: 4,
  },
  RTCFrameCryptorFactory: {
    options: undefined,
    createDefaultKeyProvider(options) {
      this.options = options;
      return new RTCKeyProvider();
    },
    createFrameCryptorForRtpSender: create('send'),
    createFrameCryptorForRtpReceiver: create('receive'),
  },
};
