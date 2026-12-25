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
  allowed: { microphone: true, camera: true, screen: true },
  reset() {
    this.live.clear();
    this.asked.length = 0;
    this.allowed = { microphone: true, camera: true, screen: true };
  },
};
const mediaDevices = {
  async getUserMedia({ audio, video }) {
    media.asked.push(audio ? 'microphone' : 'camera');
    if (audio && !media.allowed.microphone) throw refused();
    if (video && !media.allowed.camera) throw refused();
    return new MediaStream([
      ...(audio ? [new MediaStreamTrack('audio')] : []),
      ...(video ? [new MediaStreamTrack('video')] : []),
    ]);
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
if (!global.MediaStream) {
  Object.assign(global, { MediaStream, MediaStreamTrack });
  Object.defineProperty(navigator, 'mediaDevices', { value: mediaDevices, configurable: true });
}

module.exports = {
  media,
  mediaDevices,
  MediaStream,
  MediaStreamTrack,
  RTCView: (props) =>
    require('react').createElement(require('react-native').View, {
      testID: `stream-${props.streamURL}`,
    }),
  permissions: {
    request: async ({ name }) => media.allowed[name],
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
