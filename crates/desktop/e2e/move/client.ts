/** Real client code for move.mjs: makes keys and messages before the move,
 * and uses them after it. */
import { publishAuthGenerationChange, publishAuthOwnerChange } from "../../../../client/src/api/authSessionEvents";
import * as storage from "../../../../client/src/crypto/keyStorage";
import { loadPendingGroupSends, savePendingGroupSend } from "../../../../client/src/crypto/pendingGroupSendStorage";
import * as signal from "../../../../client/src/crypto/signalProtocol";
import type { CachedDecryptedMessage as Cached, SignalWireMessage } from "../../../../client/src/crypto/types";

let generation = Date.now();
async function as(owner: string) {
  await storage.closeDB();
  publishAuthOwnerChange(owner);
  publishAuthGenerationChange(++generation);
}

const REQUEST = "request-00000001";
const plain = (length: number) => Uint8Array.from({ length }, (_, at) => (at * 31) % 251);

export async function fill() {
  await as("bob");
  const bob = await signal.generateAllKeys();
  await as("alice");
  await signal.generateAllKeys();
  await signal.processPreKeyBundle("bob", "bob-pc", {
    identityKey: bob.identityPublicKey, signingKey: bob.signingPublicKey, registrationId: bob.registrationId,
    signedPrekeyId: bob.signedPreKey.id, signedPrekey: bob.signedPreKey.publicKey, signedPrekeySignature: bob.signedPreKey.signature,
    oneTimePrekeyId: bob.oneTimePreKeys[0].id, oneTimePrekey: bob.oneTimePreKeys[0].publicKey,
  });
  const first = await signal.encryptMessage("bob", "bob-pc", "first");
  const waiting = await signal.encryptMessage("bob", "bob-pc", "on its way during the move");
  await storage.setMetadata("big", plain(3_000_000));
  for (let at = 0; at < 250; at++) {
    await storage.cacheDecryptedMessage({ messageId: `m-${at}`, dmChannelId: "dm-1", content: `eski mesaj ${at}`, timestamp: at } as Cached);
  }
  await savePendingGroupSend({
    accountId: "alice", deviceId: "alice-pc", groupId: "group", id: REQUEST, createdAt: 1, content: "not sent yet",
    payload: { client_request_id: REQUEST, ciphertext: "x", sender_device_id: "alice-pc", e2ee_metadata: "{}", key_epoch: 1 },
    files: [new File(["file bytes"], "a.txt", { type: "text/plain", lastModified: 1234 })],
    encryptedFiles: [new File([new Uint8Array([7, 8, 9])], "e.bin", { lastModified: 4321 })],
    fileKeys: [{ key: btoa("k".repeat(32)), iv: btoa("i".repeat(12)), filename: "a.txt", mimeType: "text/plain", originalSize: 10, digest: "a".repeat(64) }],
  }, () => true);
  await as("bob");
  const opened = await signal.decryptMessage("alice", "alice-pc", first);
  const reply = await signal.encryptMessage("alice", "alice-pc", "reply");
  await storage.closeDB();
  return { opened, waiting, reply };
}

export async function use({ waiting, reply }: { waiting: SignalWireMessage; reply: SignalWireMessage }) {
  await as("bob");
  const late = await signal.decryptMessage("alice", "alice-pc", waiting);
  const bobKeys = (await storage.getAllPreKeys()).length;
  await as("alice");
  const answered = await signal.decryptMessage("bob", "bob-pc", reply);
  const next = await signal.encryptMessage("bob", "bob-pc", "after the move");
  const { sends, failed } = await loadPendingGroupSends("alice", "alice-pc", () => true);
  const key = await storage.getPendingGroupSendKey("alice", "alice-pc");
  const cached = await storage.getAllCachedMessages();
  const found = await storage.searchCachedDMMessages("dm-1", "mesaj 249");
  await as("bob");
  const received = await signal.decryptMessage("alice", "alice-pc", next);
  await storage.closeDB();
  return {
    late, answered, received, bobKeys, cached: cached.length, found: JSON.stringify(found).includes("eski mesaj 249"), failed,
    pending: await Promise.all(sends.map(async send => ({ content: send.content, file: await send.files[0].text(), name: send.files[0].name }))),
    hidden: key?.extractable === false,
  };
}
