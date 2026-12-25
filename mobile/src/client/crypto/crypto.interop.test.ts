/**
 * Two devices, one with the web client's TypeScript and one with the phone's
 * Rust, talk to each other through what they would send over the network.
 */
import 'fake-indexeddb/auto';
import { publishAuthOwnerChange } from '../../../../client/src/api/authSessionEvents';
import currentBackup from '../../../../client/src/crypto/fixtures/key-backup-v1-current.json';
import legacyBackup from '../../../../client/src/crypto/fixtures/key-backup-v1-legacy.json';
import { captureScope } from '../../../../client/src/crypto/backupAuthScope';
import { collectBackupContents } from '../../../../client/src/crypto/backupStorage';
import * as webBackup from '../../../../client/src/crypto/keyBackup';
import * as webStorage from '../../../../client/src/crypto/keyStorage';
import * as webSenderKeys from '../../../../client/src/crypto/senderKeyProtocol';
import * as webSignal from '../../../../client/src/crypto/signalProtocol';
import type { SenderKeyMessage, SignalWireMessage } from '../../../../client/src/crypto/types';
import * as phoneBackup from './keyBackup';
import * as phoneStorage from './keyStorage';
import * as phoneSenderKeys from './senderKeyProtocol';
import * as phoneSignal from './signalProtocol';

// The replacements must fit where the client's own functions are used.
const signalOf: { web: Pick<typeof webSignal, keyof typeof phoneSignal>; phone: typeof webSignal } =
  { web: webSignal, phone: phoneSignal as typeof webSignal };
const senderKeysOf: Record<Side, Pick<typeof webSenderKeys, keyof typeof phoneSenderKeys>> = {
  web: webSenderKeys,
  phone: phoneSenderKeys,
};

type Side = 'web' | 'phone';
type Keys = Awaited<ReturnType<typeof webSignal.generateAllKeys>>;
const text = (side: Side, n: number) => `${side} ${n}: şifreli “mesaj” 🔐`;

let run = 0;
function as(side: Side) {
  publishAuthOwnerChange(`${side}-${run}`);
  return signalOf[side];
}
const group = (side: Side) => {
  as(side);
  return senderKeysOf[side];
};
/** As it arrives: through JSON, twice. */
const sent = <T>(value: T): T => JSON.parse(JSON.stringify(value));

async function newDevice(side: Side): Promise<Keys> {
  return sent(await as(side).generateAllKeys());
}

function bundle(keys: Keys, oneTime: boolean) {
  const [first] = keys.oneTimePreKeys;
  return {
    identityKey: keys.identityPublicKey,
    signingKey: keys.signingPublicKey,
    signedPrekeyId: keys.signedPreKey.id,
    signedPrekey: keys.signedPreKey.publicKey,
    signedPrekeySignature: keys.signedPreKey.signature,
    oneTimePrekeyId: oneTime ? first.id : undefined,
    oneTimePrekey: oneTime ? first.publicKey : undefined,
    registrationId: keys.registrationId,
  };
}

const encrypt = async (from: Side, to: Side, n: number) =>
  sent(await as(from).encryptMessage(to, 'device', text(from, n)));
const decrypt = (at: Side, from: Side, wire: SignalWireMessage) =>
  as(at).decryptMessage(from, 'device', wire);

function changed(wire: SignalWireMessage): SignalWireMessage {
  const first = wire.ciphertext[0] === 'A' ? 'B' : 'A';
  return { ...wire, ciphertext: first + wire.ciphertext.slice(1) };
}

beforeEach(() => void run++);

const pairs: Array<[Side, Side]> = [
  ['web', 'phone'],
  ['phone', 'web'],
];

describe.each(pairs)('%s writes first to %s', (a, b) => {
  test.each([true, false])('a conversation (one-time prekey: %s)', async (oneTime) => {
    await newDevice(a);
    const keys = await newDevice(b);
    await as(a).processPreKeyBundle(b, 'device', bundle(keys, oneTime));

    const first = await encrypt(a, b, 1);
    expect(first.type).toBe(3);
    expect(first.preKeyInfo?.oneTimePrekeyId).toBe(oneTime ? 1 : undefined);
    const second = await encrypt(a, b, 2);
    expect(second.type).toBe(2);

    await expect(decrypt(b, a, changed(first))).rejects.toThrow();
    expect(await decrypt(b, a, first)).toBe(text(a, 1));
    expect(await decrypt(b, a, second)).toBe(text(a, 2));

    // Turns, each with messages that arrive in another order.
    for (let turn = 1; turn <= 3; turn++) {
      for (const [from, to] of [
        [b, a],
        [a, b],
      ] as const) {
        const wires = [];
        for (let n = 0; n < 5; n++) wires.push(await encrypt(from, to, turn * 10 + n));
        for (const n of [3, 0, 4, 2]) {
          await expect(decrypt(to, from, changed(wires[n]))).rejects.toThrow();
          expect(await decrypt(to, from, wires[n])).toBe(text(from, turn * 10 + n));
          await expect(decrypt(to, from, wires[n])).rejects.toThrow();
        }
        // The one left over is read after the ratchet has moved on.
        const [next] = [await encrypt(from, to, 99)];
        expect(await decrypt(to, from, next)).toBe(text(from, 99));
        expect(await decrypt(to, from, wires[1])).toBe(text(from, turn * 10 + 1));
      }
    }
  });

  test('a bundle with a forged signature is refused', async () => {
    await newDevice(a);
    const keys = await newDevice(b);
    const other = await newDevice(b);
    const forged = {
      ...bundle(keys, true),
      signedPrekeySignature: other.signedPreKey.signature,
    };
    await expect(as(a).processPreKeyBundle(b, 'device', forged)).rejects.toThrow();
    expect(await as(a).hasSessionFor(b, 'device')).toBe(false);
  });

  test('later prekeys work', async () => {
    await newDevice(a);
    const keys = await newDevice(b);
    keys.signedPreKey = sent(await as(b).rotateSignedPreKey(2));
    keys.oneTimePreKeys = sent(await as(b).generateMorePreKeys(101, 3));
    expect(keys.oneTimePreKeys.map((key) => key.id)).toEqual([101, 102, 103]);
    await as(a).processPreKeyBundle(b, 'device', bundle(keys, true));
    expect(await decrypt(b, a, await encrypt(a, b, 1))).toBe(text(a, 1));
  });

  test('a changed identity is reported once and loses its verification', async () => {
    const storage = a === 'web' ? webStorage : phoneStorage;
    await newDevice(a);
    const before = await newDevice(b);
    await as(a).processPreKeyBundle(b, 'device', bundle(before, true));
    expect(await storage.setTrustedIdentityVerified(b, 'device', true)).toBe(true);
    await as(a).processPreKeyBundle(b, 'device', bundle(before, false));
    expect((await storage.getTrustedIdentity(b, 'device'))?.verified).toBe(true);
    expect(as(a).drainIdentityKeyChanges()).toEqual([]);

    const after = await newDevice(b);
    await as(a).processPreKeyBundle(b, 'device', bundle(after, true));
    expect(as(a).drainIdentityKeyChanges()).toMatchObject([
      {
        userId: b,
        deviceId: 'device',
        previousKey: before.identityPublicKey,
        newKey: after.identityPublicKey,
      },
    ]);
    expect((await storage.getTrustedIdentity(b, 'device'))?.verified).toBe(false);
  });

  test('a channel', async () => {
    const made = sent(await group(a).createDistribution('channel', a, 'device', 'roster'));
    await group(b).processDistribution('channel', a, 'device', made);
    expect(await group(a).needsSenderKeyRotation('channel', a, 'device')).toBe(false);
    expect(await group(b).needsSenderKeyRotation('channel', b, 'device')).toBe(true);

    const wires: SenderKeyMessage[] = [];
    for (let n = 0; n < 6; n++) {
      wires.push(sent(await group(a).encryptGroupMessage('channel', a, 'device', text(a, n))));
    }
    const read = (n: number) => group(b).decryptGroupMessage('channel', a, 'device', wires[n]);
    const again = (n: number) => group(b).decryptGroupHistory('channel', a, 'device', wires[n]);

    for (const n of [2, 0, 5, 1]) {
      expect(await read(n)).toBe(text(a, n));
      await expect(read(n)).rejects.toThrow();
      expect(await again(n)).toBe(text(a, n));
    }
    // History does not use a message up.
    expect(await again(3)).toBe(text(a, 3));
    expect(await read(3)).toBe(text(a, 3));
    // The same distribution once more does not make old messages new.
    await group(b).processDistribution('channel', a, 'device', made);
    await expect(read(2)).rejects.toThrow();
    // The sender reads its own.
    expect(await group(a).decryptGroupHistory('channel', a, 'device', wires[4])).toBe(text(a, 4));
    // Another sender's key does not open them.
    const other = sent(await group(a).createDistribution('other', a, 'device'));
    await group(b).processDistribution('other', a, 'device', other);
    await expect(group(b).decryptGroupMessage('other', a, 'device', wires[4])).rejects.toThrow();
  });
});

test('a sender key is replaced after 100 messages', async () => {
  await group('phone').createDistribution('channel', 'me', 'device');
  for (let n = 0; n < 100; n++) {
    await group('phone').encryptGroupMessage('channel', 'me', 'device', 'x');
  }
  expect(await group('phone').needsSenderKeyRotation('channel', 'me', 'device')).toBe(true);
  await expect(
    group('phone').encryptGroupMessage('channel', 'me', 'device', 'x'),
  ).rejects.toThrow();
});

test('the recipient fingerprint is the same text', async () => {
  const devices = ['b:2', 'a:10', 'a:2', 'Z:1', 'ç:1'].map((id) => {
    const [userId, deviceId] = id.split(':');
    return { userId, deviceId };
  });
  expect(await phoneSenderKeys.computeRecipientFingerprint(devices)).toBe(
    await webSenderKeys.computeRecipientFingerprint(devices),
  );
});

/** The same steps on both storages have the same results. */
test('storage', async () => {
  const steps = async (side: Side, storage: typeof webStorage) => {
    as(side);
    const now = () => true;
    const message = {
      messageId: 'm1',
      channelId: 'c',
      dmChannelId: null,
      content: 'merhaba',
      timestamp: 5,
    };
    const direct = { ...message, messageId: 'm2', channelId: '', dmChannelId: 'd' };
    await storage.cacheDecryptedMessages([message, direct]);
    const seen: unknown[] = [
      await storage.hasLocalKeys(),
      await storage.getIdentityKeyPair(),
      await storage.getSenderKey('c', 'u', 'd'),
      await storage.getMetadata('nothing'),
      await storage.getCachedDecryptedMessage('m1'),
      await storage.deleteCachedDMMessage('m1', 'd', now),
      await storage.deleteCachedChannelMessage('m2', '', now),
      await storage.deleteCachedDMMessage('m2', 'd', () => false),
      await storage.deleteCachedDMMessage('m2', 'd', now),
      await storage.getCachedDecryptedMessage('m2'),
      await storage.setTrustedIdentityVerified('u', 'd', true),
    ];

    const record = (writeToken: string) => ({
      writeToken,
      files: [{ iv: [1, 2], ciphertext: new Uint8Array([0, 255, 7]).buffer }],
    });
    const at = ['me', 'phone', 'g', 'r'] as const;
    const key = await storage.getOrCreatePendingGroupSendKey('me', 'phone', now);
    seen.push(key.extractable, key.type, key.usages.length);
    await storage.putPendingGroupSendRecord(...at, record('one'), now);
    seen.push(
      await storage.putPendingGroupSendRecord(...at, record('two'), now).catch(String),
      await storage.replacePendingGroupSendRecord(...at, 'wrong', record('two'), now),
      await storage.replacePendingGroupSendRecord(...at, 'one', record('two'), now),
    );
    const [listed] = await storage.listPendingGroupSendRecords('me', 'phone');
    const value = listed.value as ReturnType<typeof record>;
    seen.push(listed.groupId, listed.requestId, value.writeToken);
    seen.push([...new Uint8Array(value.files[0].ciphertext)]);
    seen.push((await storage.listPendingGroupSendRecords('me', 'phon')).length);
    await storage.deletePendingGroupSendRecord(...at);
    seen.push(await storage.getPendingGroupSendRecord(...at));

    const registration = { registrationId: 7, deviceId: 'x', userId: 'me', createdAt: 1 };
    await storage.saveRegistrationData(registration);
    seen.push(await storage.getRegistrationData(), await storage.hasLocalKeys());
    await as(side).generateAllKeys();
    seen.push(await storage.hasLocalKeys());
    seen.push((await storage.getAllSignedPreKeys()).map((signed) => signed.id));
    await storage.clearAllE2EEData({ resetSelfFanout: true });
    seen.push(
      await storage.hasLocalKeys(),
      await storage.getRegistrationData(),
      await storage.getCachedDecryptedMessage('m1'),
      await storage.getMetadata('self_fanout_reset'),
    );
    return seen;
  };
  const web = await steps('web', webStorage);
  expect(await steps('phone', phoneStorage as unknown as typeof webStorage)).toEqual(web);
});

describe('a key backup', () => {
  const password = 'parola “şifre” 🔐';

  /** One account on the web and on a phone, and someone it writes with. */
  async function account() {
    run += 1;
    const me = `mover-${run}`;
    const mine = () => publishAuthOwnerChange(me);
    const peer = await newDevice('web');
    mine();
    const keys = sent(await webSignal.generateAllKeys());
    await webStorage.saveRegistrationData({
      registrationId: keys.registrationId,
      deviceId: 'device',
      userId: me,
      createdAt: 1,
    });
    await webStorage.setMetadata('nextPrekeyId', 101);
    await webSignal.processPreKeyBundle('web', 'device', bundle(peer, true));
    const first = sent(await webSignal.encryptMessage('web', 'device', 'bir'));
    as('web');
    expect(await webSignal.decryptMessage(me, 'device', first)).toBe('bir');
    return { me, mine };
  }

  test('goes from the web to a phone and back without a loss', async () => {
    const { me, mine } = await account();
    const channel = await group('web').createDistribution('c', 'web', 'device');
    const send = async (n: number): Promise<SenderKeyMessage> =>
      sent(await group('web').encryptGroupMessage('c', 'web', 'device', text('web', n)));
    const [heard, missed] = [await send(1), await send(2)];
    mine();
    await webSenderKeys.processDistribution('c', 'web', 'device', sent(channel));
    await webSenderKeys.createDistribution('c', me, 'device');
    await webSenderKeys.decryptGroupMessage('c', 'web', 'device', heard);
    const message = { channelId: 'c', dmChannelId: null, content: 'merhaba', timestamp: 5 };
    await webStorage.cacheDecryptedMessages([{ ...message, messageId: 'm1' }]);

    // The first restore tidies up what the web client tidies up itself.
    expect(
      await webBackup.restoreFromBackup(await webBackup.createBackup(password), password),
    ).toBe(true);
    const contents = async () => {
      const all = await collectBackupContents(captureScope());
      return { ...all, sessions: all.sessions.map(({ state }) => state) };
    };
    const before = await contents();
    expect(before.preKeys.length).toBeGreaterThan(90);

    const made = sent(await webBackup.createBackup(password));
    await phoneStorage.cacheDecryptedMessages([{ ...message, messageId: 'm2' }]);
    expect(await phoneBackup.restoreFromBackup(made, 'yanlış')).toBe(false);
    expect(await phoneStorage.hasLocalKeys()).toBe(false);
    expect(await phoneBackup.restoreFromBackup(made, password)).toBe(true);
    expect(await phoneStorage.getMetadata('deviceId')).toBe('device');
    expect((await phoneStorage.getCachedDecryptedMessage('m1'))?.content).toBe('merhaba');
    expect((await phoneStorage.getCachedDecryptedMessage('m2'))?.content).toBe('merhaba');
    expect(await phoneSenderKeys.needsSenderKeyRotation('c', me, 'device')).toBe(true);
    await phoneStorage.deleteCachedChannelMessage('m2', 'c', () => true);

    const back = sent(await phoneBackup.createBackup(password));
    await webStorage.clearAllE2EEData();
    expect(await webBackup.restoreFromBackup(back, password)).toBe(true);
    expect(await contents()).toEqual(before);

    // The conversations go on, and what was heard is not heard again.
    const reply = sent(await phoneSignal.encryptMessage('web', 'device', 'iki'));
    const read = (wire: SenderKeyMessage) =>
      phoneSenderKeys.decryptGroupMessage('c', 'web', 'device', wire);
    await expect(read(heard)).rejects.toThrow();
    expect(await read(missed)).toBe(text('web', 2));
    as('web');
    expect(await webSignal.decryptMessage(me, 'device', reply)).toBe('iki');
  }, 120_000);

  test.each([currentBackup, legacyBackup])(
    'from an earlier version',
    async (fixture) => {
      publishAuthOwnerChange('someone-else');
      expect(await phoneBackup.restoreFromBackup(fixture.backup, fixture.recoveryPassword)).toBe(
        false,
      );
      expect(await phoneStorage.hasLocalKeys()).toBe(false);
      publishAuthOwnerChange(fixture.ownerId);
      expect(await phoneBackup.restoreFromBackup(fixture.backup, fixture.recoveryPassword)).toBe(
        true,
      );
      expect(await phoneStorage.getMetadata('nextPrekeyId')).toBe(256);
      const [trust] = await phoneStorage.getAllTrustedIdentities();
      expect([trust.deviceId, trust.verified]).toEqual(['fixture-peer-device', true]);
    },
    60_000,
  );

  test('names no weak or endless derivation', async () => {
    publishAuthOwnerChange(currentBackup.ownerId);
    for (const algorithm of ['aes-256-gcm+pbkdf2-1000', 'aes-256-gcm+pbkdf2-99999999', 'other']) {
      const backup = { ...currentBackup.backup, algorithm };
      expect(await phoneBackup.restoreFromBackup(backup, currentBackup.recoveryPassword)).toBe(
        false,
      );
    }
  });
});
