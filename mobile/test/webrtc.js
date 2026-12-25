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

module.exports = {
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
