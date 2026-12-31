import { describe, it, expect, beforeEach, vi } from "vitest";
import type { IdentityKeyChange } from "../crypto/signalProtocol";

/**
 * The signalProtocol doubles live in vi.hoisted() rather than inline in the
 * vi.mock factory so their identity survives vi.resetModules(): the
 * identity-key ingestion test re-imports the store to replay module load, and
 * a factory-local vi.fn() would be rebuilt there, throwing away the queued
 * return value the test just staged.
 */
const signalMocks = vi.hoisted(() => ({
  drainIdentityKeyChanges: vi.fn(() => [] as IdentityKeyChange[]),
  onIdentityKeyChange: vi.fn(() => () => {}),
}));

const historyMocks = vi.hoisted(() => ({
  invalidate: vi.fn(), invalidateDM: vi.fn(), fetch: vi.fn(async () => {}), selectedChannelId: null as string | null, encryptedDM: false,
}));

// Mock all external crypto/api dependencies before importing the store
vi.mock("../crypto/deviceManager", () => ({
  getLocalDeviceId: vi.fn(),
  registerNewDevice: vi.fn(),
  registerRestoredDevice: vi.fn(),
  refreshPreKeys: vi.fn(),
  reRegisterDevice: vi.fn(),
}));
vi.mock("../crypto/keyBackup", () => ({
  createBackup: vi.fn(),
  restoreFromBackup: vi.fn(),
}));
vi.mock("../crypto/legacyKeyArchive", () => ({
  inspectLegacyKeyArchive: vi.fn(async () => ({ status: "none" })),
  importLegacyKeyArchive: vi.fn(async () => ({ success: false, code: "not-eligible" })),
}));
vi.mock("../crypto/keyStorage", () => ({
  hasLocalKeys: vi.fn(),
  getRegistrationData: vi.fn(),
  getIdentityKeyPair: vi.fn(),
  clearAllE2EEData: vi.fn(),
  setMetadata: vi.fn(),
  getMetadata: vi.fn(),
}));
vi.mock("../crypto/signalProtocol", () => ({
  toBase64: (bytes: Uint8Array) => btoa(String.fromCharCode(...bytes)),
  drainIdentityKeyChanges: signalMocks.drainIdentityKeyChanges,
  onIdentityKeyChange: signalMocks.onIdentityKeyChange,
}));
vi.mock("../api/e2ee", () => ({
  listMyDevices: vi.fn(),
  removeDevice: vi.fn(),
  uploadKeyBackup: vi.fn(),
  downloadKeyBackup: vi.fn(),
}));
vi.mock("./messageStore", () => ({
  useMessageStore: { getState: () => ({ invalidateFetchCache: historyMocks.invalidate, fetchMessages: historyMocks.fetch }) },
}));
vi.mock("./dmStore", () => ({
  useDMStore: { getState: () => ({ invalidateFetchCache: historyMocks.invalidateDM, channels: historyMocks.encryptedDM ? [{ e2ee_enabled: true }] : [] }) },
}));
vi.mock("./channelStore", () => ({
  useChannelStore: { getState: () => ({ selectedChannelId: historyMocks.selectedChannelId }) },
}));

import * as keyStorage from "../crypto/keyStorage";
import * as keyBackup from "../crypto/keyBackup";
import * as deviceManager from "../crypto/deviceManager";
import * as e2eeApi from "../api/e2ee";
import { inspectLegacyKeyArchive, importLegacyKeyArchive } from "../crypto/legacyKeyArchive";
import { getAuthSessionSnapshot, publishAuthOwnerChange, publishAuthGenerationChange } from "../api/authSessionEvents";
import { WeakRecoveryPassphraseError } from "../crypto/recoveryPassphrase";
import { useE2EEStore } from "./e2eeStore";
import type { DecryptionError, PeerTrustAlert } from "./e2eeStore";

function resetStore() {
  useE2EEStore.setState({
    initStatus: "uninitialized",
    legacyArchive: null,
    localDeviceId: null,
    devices: [],
    hasRecoveryBackup: false,
    recoveryBackupChecked: false,
    showRecoveryPrompt: false,
    recoveryPromptDismissed: false,
    decryptionErrors: [],
    isGeneratingKeys: false,
    initError: null,
    peerTrustAlerts: {},
  });
}

describe("e2eeStore", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    historyMocks.selectedChannelId = null;
    historyMocks.encryptedDM = false;
    publishAuthOwnerChange("userA");
    resetStore();
    vi.mocked(inspectLegacyKeyArchive).mockResolvedValue({ status: "none" });
  });

  describe("new-device backup recovery offer", () => {
    it.each(["backup", "absent", "error", "uploaded", "owner", "generation"] as const)("does not interpret pending backup lookup as absence: %s", async mode => {
      historyMocks.encryptedDM = true;
      vi.mocked(keyStorage.hasLocalKeys).mockResolvedValue(true);
      vi.mocked(keyStorage.getRegistrationData).mockResolvedValue({ registrationId: 1, deviceId: "verified-device", userId: "userA", createdAt: 0 });
      vi.mocked(deviceManager.getLocalDeviceId).mockResolvedValue("verified-device");
      vi.mocked(e2eeApi.listMyDevices).mockResolvedValue({ success: true, data: [] });
      let finish!: (value: Awaited<ReturnType<typeof e2eeApi.downloadKeyBackup>>) => void;
      vi.mocked(e2eeApi.downloadKeyBackup).mockReturnValueOnce(new Promise(resolve => { finish = resolve; }));
      useE2EEStore.setState({ showRecoveryPrompt: false, recoveryPromptDismissed: false });
      await useE2EEStore.getState().initialize("userA");
      expect(useE2EEStore.getState().initStatus).toBe("ready");
      useE2EEStore.getState().checkAndPromptRecovery();
      const shownWhilePending = useE2EEStore.getState().showRecoveryPrompt;
      if (mode === "uploaded") { stageSuccessfulBackup(); await useE2EEStore.getState().setRecoveryPassword(STRONG_PASSPHRASE); }
      if (mode === "owner") publishAuthOwnerChange("recovery-status-replacement");
      if (mode === "generation") publishAuthGenerationChange(getAuthSessionSnapshot().generation + 1);
      finish(mode === "error" ? { success: false, error: "timeout" } : { success: true, data: mode === "backup" || mode === "owner" || mode === "generation" ? {
        id: "backup", user_id: "userA", version: 1, created_at: "", updated_at: "", encrypted_data: "cipher", nonce: "nonce", salt: "salt", algorithm: "test",
      } : null });
      await Promise.resolve(); await Promise.resolve();
      useE2EEStore.getState().checkAndPromptRecovery();
      expect(shownWhilePending).toBe(false);
      expect(useE2EEStore.getState().showRecoveryPrompt).toBe(mode === "absent");
      expect(useE2EEStore.getState().hasRecoveryBackup).toBe(mode === "backup" || mode === "uploaded");
      expect(useE2EEStore.getState().recoveryBackupChecked).toBe(!["error", "owner", "generation"].includes(mode));
    });
    it("does not offer restoration when fresh-device registration fails", async () => {
      vi.mocked(keyStorage.hasLocalKeys).mockResolvedValueOnce(false);
      vi.mocked(keyStorage.getMetadata).mockResolvedValue(null);
      vi.mocked(deviceManager.registerNewDevice).mockRejectedValueOnce(new Error("registration unavailable"));
      vi.mocked(e2eeApi.downloadKeyBackup).mockResolvedValueOnce({
        success: true, data: { id: "backup", user_id: "userA", version: 1, created_at: "2026-11-14T00:00:00Z", updated_at: "2026-11-14T00:00:00Z", encrypted_data: "ciphertext", nonce: "nonce", salt: "salt", algorithm: "test" },
      });
      useE2EEStore.setState({ showRecoveryPrompt: false, recoveryPromptDismissed: false });
      await useE2EEStore.getState().initialize("userA");
      expect(useE2EEStore.getState().initStatus).not.toBe("ready");
      expect(useE2EEStore.getState().showRecoveryPrompt).toBe(false);
    });

    it.each([true, false])("offers recovery on a fresh device only when backup exists: %s", async (hasBackup) => {
      vi.mocked(keyStorage.hasLocalKeys).mockResolvedValue(false);
      vi.mocked(keyStorage.getMetadata).mockResolvedValue(null);
      vi.mocked(deviceManager.registerNewDevice).mockResolvedValue("fresh-device");
      vi.mocked(e2eeApi.listMyDevices).mockResolvedValue({ success: true, data: [] });
      vi.mocked(e2eeApi.downloadKeyBackup).mockResolvedValue({
        success: true, data: hasBackup ? { id: "backup", user_id: "userA", version: 1, created_at: "2026-11-14T00:00:00Z", updated_at: "2026-11-14T00:00:00Z", encrypted_data: "ciphertext", nonce: "nonce", salt: "salt", algorithm: "test" } : undefined,
      });
      useE2EEStore.setState({ showRecoveryPrompt: false, recoveryPromptDismissed: false });
      await useE2EEStore.getState().initialize("userA");
      expect(useE2EEStore.getState().initStatus).toBe("ready");
      expect(useE2EEStore.getState().hasRecoveryBackup).toBe(hasBackup);
      expect(useE2EEStore.getState().showRecoveryPrompt).toBe(hasBackup);
      expect(keyBackup.restoreFromBackup).not.toHaveBeenCalled();
    });
  });

  // ─── Decryption Error Management ───

  describe("addDecryptionError", () => {
    it("should add a decryption error", () => {
      const error: DecryptionError = {
        messageId: "m1",
        channelId: "ch1",
        error: "Missing session key",
        timestamp: Date.now(),
      };
      useE2EEStore.getState().addDecryptionError(error);
      expect(useE2EEStore.getState().decryptionErrors).toHaveLength(1);
      expect(useE2EEStore.getState().decryptionErrors[0].messageId).toBe("m1");
    });

    it("should cap errors at 500 entries", () => {
      const store = useE2EEStore.getState();
      // Pre-fill with 500 errors
      const existing: DecryptionError[] = Array.from({ length: 500 }, (_, i) => ({
        messageId: `m${i}`,
        channelId: "ch1",
        error: "test",
        timestamp: i,
      }));
      useE2EEStore.setState({ decryptionErrors: existing });

      // Add one more — should trim to last 500
      store.addDecryptionError({
        messageId: "m_new",
        channelId: "ch1",
        error: "test",
        timestamp: 999,
      });

      const errors = useE2EEStore.getState().decryptionErrors;
      expect(errors).toHaveLength(500);
      expect(errors[errors.length - 1].messageId).toBe("m_new");
      // First entry (m0) should have been dropped
      expect(errors[0].messageId).toBe("m1");
    });
  });

  describe("clearDecryptionErrors", () => {
    it("should clear errors for a specific channel", () => {
      useE2EEStore.setState({
        decryptionErrors: [
          { messageId: "m1", channelId: "ch1", error: "err", timestamp: 1 },
          { messageId: "m2", channelId: "ch2", error: "err", timestamp: 2 },
          { messageId: "m3", channelId: "ch1", error: "err", timestamp: 3 },
        ],
      });
      useE2EEStore.getState().clearDecryptionErrors("ch1");
      const errors = useE2EEStore.getState().decryptionErrors;
      expect(errors).toHaveLength(1);
      expect(errors[0].channelId).toBe("ch2");
    });
  });

  // ─── Peer Trust Alerts ───

  describe("markPeerTrustAlert", () => {
    it("should add an alert to state", () => {
      const alert: PeerTrustAlert = {
        userId: "u1",
        deviceId: "d1",
        kind: "new_device",
        detectedAt: 1,
      };
      useE2EEStore.getState().markPeerTrustAlert(alert);
      expect(useE2EEStore.getState().peerTrustAlerts["u1:d1"]).toEqual(alert);
    });

    it("should refresh metadata when the same alert kind changes", () => {
      const alert: PeerTrustAlert = {
        userId: "u1",
        deviceId: "d1",
        kind: "new_device",
        detectedAt: 1,
      };
      useE2EEStore.getState().markPeerTrustAlert(alert);
      const before = useE2EEStore.getState().peerTrustAlerts;
      useE2EEStore.getState().markPeerTrustAlert({ ...alert, detectedAt: 2 });
      const after = useE2EEStore.getState().peerTrustAlerts;
      expect(after).not.toBe(before);
      expect(after["u1:d1"].detectedAt).toBe(2);
    });

    it("should let identity_changed overwrite an existing new_device alert", () => {
      useE2EEStore.getState().markPeerTrustAlert({
        userId: "u1",
        deviceId: "d1",
        kind: "new_device",
        detectedAt: 1,
      });
      useE2EEStore.getState().markPeerTrustAlert({
        userId: "u1",
        deviceId: "d1",
        kind: "identity_changed",
        previousKey: "prevKey",
        newKey: "nextKey",
        detectedAt: 2,
      });
      const alert = useE2EEStore.getState().peerTrustAlerts["u1:d1"];
      expect(alert.kind).toBe("identity_changed");
      expect(alert.previousKey).toBe("prevKey");
    });

    it("should commit state before persisting (persist runs outside the set updater)", () => {
      // A persist launched from inside the set() updater observes pre-commit
      // state, which is the tell for the impure-updater shape: two marks in
      // one tick would then race two full-map writes with no ordering
      // guarantee, and the lost write drops an unacknowledged alert.
      const persisted: Record<string, PeerTrustAlert>[] = [];
      vi.mocked(keyStorage.setMetadata).mockImplementationOnce(async () => {
        persisted.push(useE2EEStore.getState().peerTrustAlerts);
      });

      useE2EEStore.getState().markPeerTrustAlert({
        userId: "u1",
        deviceId: "d1",
        kind: "new_device",
        detectedAt: 1,
      });

      expect(persisted).toHaveLength(1);
      expect(persisted[0]["u1:d1"]).toBeDefined();
    });

    it("should cap alerts at 200 and evict the oldest new_device first", () => {
      // Exactly at the limit: one severe alert (also the OLDEST by detectedAt,
      // so pure FIFO would pick it) plus 199 pieces of new-device noise.
      const seeded: Record<string, PeerTrustAlert> = {
        "victim:mitm": {
          userId: "victim",
          deviceId: "mitm",
          kind: "identity_changed",
          previousKey: "prevKey",
          newKey: "nextKey",
          detectedAt: 0,
        },
      };
      for (let i = 0; i < 199; i++) {
        seeded[`flood:d${i}`] = {
          userId: "flood",
          deviceId: `d${i}`,
          kind: "new_device",
          detectedAt: i + 1,
        };
      }
      useE2EEStore.setState({ peerTrustAlerts: seeded });

      useE2EEStore.getState().markPeerTrustAlert({
        userId: "flood",
        deviceId: "d199",
        kind: "new_device",
        detectedAt: 1000,
      });

      const alerts = useE2EEStore.getState().peerTrustAlerts;
      expect(Object.keys(alerts)).toHaveLength(200);
      expect(alerts["flood:d199"]).toBeDefined();
      // Oldest noise entry evicted, severe entry untouched.
      expect(alerts["flood:d0"]).toBeUndefined();
      expect(alerts["victim:mitm"]).toBeDefined();
    });

    it("should survive a new_device flood without losing the identity_changed alert", () => {
      // The attacker-controlled shape: a hostile server drives hundreds of
      // new-device alerts to push the possible-MITM warning out of the map.
      useE2EEStore.getState().markPeerTrustAlert({
        userId: "victim",
        deviceId: "mitm",
        kind: "identity_changed",
        previousKey: "prevKey",
        newKey: "nextKey",
        detectedAt: 0,
      });

      for (let i = 0; i < 500; i++) {
        useE2EEStore.getState().markPeerTrustAlert({
          userId: "flood",
          deviceId: `d${i}`,
          kind: "new_device",
          detectedAt: i + 1,
        });
      }

      const alerts = useE2EEStore.getState().peerTrustAlerts;
      expect(Object.keys(alerts)).toHaveLength(200);
      expect(alerts["victim:mitm"]?.kind).toBe("identity_changed");
    });

    // ── Device injected into the user's OWN account ──
    //
    // own_new_device means the server listed a device under this user's own
    // account that was never pinned: the self-fanout loop encrypts a copy of
    // every outgoing DM for it, so it reads everything the user sends, in
    // every conversation. It is not peer noise and must not be treated as
    // such by either the eviction or the overwrite rule.

    it("should survive a new_device flood without losing the own_new_device alert", () => {
      // Deliberately the OLDEST entry (detectedAt 0), so plain FIFO eviction
      // would drop it first — exactly what a hostile server would drive by
      // flooding cheap peer-device sightings after injecting its own device.
      useE2EEStore.getState().markPeerTrustAlert({
        userId: "me",
        deviceId: "injected",
        kind: "own_new_device",
        detectedAt: 0,
      });

      for (let i = 0; i < 500; i++) {
        useE2EEStore.getState().markPeerTrustAlert({
          userId: "flood",
          deviceId: `d${i}`,
          kind: "new_device",
          detectedAt: i + 1,
        });
      }

      const alerts = useE2EEStore.getState().peerTrustAlerts;
      expect(Object.keys(alerts)).toHaveLength(200);
      expect(alerts["me:injected"]?.kind).toBe("own_new_device");
      // The flood itself is still subject to the cap: only the newest noise
      // survives, so the protection is not simply "nothing is ever evicted".
      expect(alerts["flood:d0"]).toBeUndefined();
      expect(alerts["flood:d499"]).toBeDefined();
    });

    it("should keep own_new_device and identity_changed together under the cap", () => {
      // Both protected kinds present at once: neither may be sacrificed to
      // make room for the other while evictable noise remains.
      useE2EEStore.getState().markPeerTrustAlert({
        userId: "me",
        deviceId: "injected",
        kind: "own_new_device",
        detectedAt: 0,
      });
      useE2EEStore.getState().markPeerTrustAlert({
        userId: "victim",
        deviceId: "mitm",
        kind: "identity_changed",
        previousKey: "prevKey",
        newKey: "nextKey",
        detectedAt: 1,
      });

      for (let i = 0; i < 400; i++) {
        useE2EEStore.getState().markPeerTrustAlert({
          userId: "flood",
          deviceId: `d${i}`,
          kind: "new_device",
          detectedAt: i + 2,
        });
      }

      const alerts = useE2EEStore.getState().peerTrustAlerts;
      expect(Object.keys(alerts)).toHaveLength(200);
      expect(alerts["me:injected"]?.kind).toBe("own_new_device");
      expect(alerts["victim:mitm"]?.kind).toBe("identity_changed");
    });

    it("should not let new_device overwrite an existing own_new_device alert", () => {
      // Same key space: an own_new_device alert is keyed by the user's OWN
      // id, and a self-DM (note to self) would produce a new_device sighting
      // under that very key on the receive side.
      useE2EEStore.getState().markPeerTrustAlert({
        userId: "me",
        deviceId: "injected",
        kind: "own_new_device",
        detectedAt: 1,
      });
      useE2EEStore.getState().markPeerTrustAlert({
        userId: "me",
        deviceId: "injected",
        kind: "new_device",
        detectedAt: 2,
      });
      expect(useE2EEStore.getState().peerTrustAlerts["me:injected"].kind).toBe(
        "own_new_device"
      );
    });

    it("should let identity_changed overwrite an existing own_new_device alert", () => {
      // Severity order is total: a key change on an already-suspect device is
      // strictly more informative than "we had not seen this device before".
      useE2EEStore.getState().markPeerTrustAlert({
        userId: "me",
        deviceId: "injected",
        kind: "own_new_device",
        detectedAt: 1,
      });
      useE2EEStore.getState().markPeerTrustAlert({
        userId: "me",
        deviceId: "injected",
        kind: "identity_changed",
        previousKey: "prevKey",
        newKey: "nextKey",
        detectedAt: 2,
      });
      expect(useE2EEStore.getState().peerTrustAlerts["me:injected"].kind).toBe(
        "identity_changed"
      );
    });

    it("should not let new_device overwrite an existing identity_changed alert", () => {
      useE2EEStore.getState().markPeerTrustAlert({
        userId: "u1",
        deviceId: "d1",
        kind: "identity_changed",
        previousKey: "prevKey",
        newKey: "nextKey",
        detectedAt: 1,
      });
      useE2EEStore.getState().markPeerTrustAlert({
        userId: "u1",
        deviceId: "d1",
        kind: "new_device",
        detectedAt: 2,
      });
      const alert = useE2EEStore.getState().peerTrustAlerts["u1:d1"];
      expect(alert.kind).toBe("identity_changed");
    });
  });

  describe("clearPeerTrustAlert", () => {
    it("should remove the alert from state and persist the change", () => {
      useE2EEStore.getState().markPeerTrustAlert({
        userId: "u1",
        deviceId: "d1",
        kind: "new_device",
        detectedAt: 1,
      });

      useE2EEStore.getState().clearPeerTrustAlert("u1", "d1");

      expect(useE2EEStore.getState().peerTrustAlerts["u1:d1"]).toBeUndefined();
      expect(keyStorage.setMetadata).toHaveBeenCalledWith("peer_trust_alerts", {});
    });
  });

  describe("loadPeerTrustAlerts", () => {
    it("should populate state from persisted metadata", async () => {
      const stored: Record<string, PeerTrustAlert> = {
        "u2:d2": { userId: "u2", deviceId: "d2", kind: "new_device", detectedAt: 5 },
      };
      vi.mocked(keyStorage.getMetadata).mockResolvedValueOnce(stored);

      await useE2EEStore.getState().loadPeerTrustAlerts();

      expect(useE2EEStore.getState().peerTrustAlerts).toEqual(stored);
    });
  });

  // ─── Account Switch ───
  describe("legacy archive recovery", () => {
    const eligible = { status: "eligible" as const, deviceId: "legacy-device", identityFingerprint: "public-fingerprint" };
    beforeEach(() => {
      vi.mocked(keyStorage.hasLocalKeys).mockResolvedValue(false);
      vi.mocked(keyStorage.getMetadata).mockResolvedValue(undefined);
      vi.mocked(e2eeApi.downloadKeyBackup).mockResolvedValue({ success: false });
      vi.mocked(deviceManager.registerNewDevice).mockResolvedValue("new-device");
      vi.mocked(inspectLegacyKeyArchive).mockResolvedValue(eligible);
    });
    it("requires an explicit choice without deleting or registering anything", async () => {
      await useE2EEStore.getState().initialize("userA");
      expect(useE2EEStore.getState().initStatus).toBe("legacy-recovery");
      expect(useE2EEStore.getState().legacyArchive).toEqual(eligible);
      expect(deviceManager.registerNewDevice).not.toHaveBeenCalled();
      expect(keyStorage.clearAllE2EEData).not.toHaveBeenCalled();
      expect(importLegacyKeyArchive).not.toHaveBeenCalled();
    });
    it("keeps unverified archives blocked and refuses import without identity proof", async () => {
      vi.mocked(inspectLegacyKeyArchive).mockResolvedValue({ status: "unverified", reason: "server-unavailable" });
      await useE2EEStore.getState().initialize("userA");
      expect(await useE2EEStore.getState().resolveLegacyArchive("import")).toBe(false);
      expect(importLegacyKeyArchive).not.toHaveBeenCalled();
      expect(useE2EEStore.getState().initStatus).toBe("legacy-recovery");
    });
    it("preserves the prompt and archive after import failure", async () => {
      await useE2EEStore.getState().initialize("userA");
      vi.mocked(importLegacyKeyArchive).mockResolvedValue({ success: false, code: "import-failed" });
      expect(await useE2EEStore.getState().resolveLegacyArchive("import")).toBe(false);
      expect(useE2EEStore.getState().initStatus).toBe("legacy-recovery");
      expect(useE2EEStore.getState().legacyArchive).toEqual(eligible);
    });
    it("initializes imported keys without generating or deleting an identity", async () => {
      await useE2EEStore.getState().initialize("userA");
      vi.mocked(importLegacyKeyArchive).mockResolvedValue({ success: true, status: "imported", deviceId: "legacy-device", identityFingerprint: "public-fingerprint" });
      vi.mocked(keyStorage.hasLocalKeys).mockResolvedValue(true);
      vi.mocked(keyStorage.getRegistrationData).mockResolvedValue({ userId: "userA", deviceId: "legacy-device", registrationId: 1, createdAt: 0 });
      vi.mocked(deviceManager.getLocalDeviceId).mockResolvedValue("legacy-device");
      vi.mocked(e2eeApi.listMyDevices).mockResolvedValue({ success: true, data: [] });
      expect(await useE2EEStore.getState().resolveLegacyArchive("import")).toBe(true);
      expect(importLegacyKeyArchive).toHaveBeenCalledWith(true);
      expect(deviceManager.registerNewDevice).not.toHaveBeenCalled();
      expect(keyStorage.clearAllE2EEData).not.toHaveBeenCalled();
      expect(useE2EEStore.getState().localDeviceId).toBe("legacy-device");
    });
    it("creates fresh keys only after an explicit choice while retaining the old archive", async () => {
      await useE2EEStore.getState().initialize("userA");
      vi.mocked(keyStorage.getMetadata).mockResolvedValue("fresh");
      expect(await useE2EEStore.getState().resolveLegacyArchive("fresh")).toBe(true);
      expect(deviceManager.registerNewDevice).toHaveBeenCalledWith("userA", undefined);
      expect(keyStorage.clearAllE2EEData).not.toHaveBeenCalled();
      expect(importLegacyKeyArchive).not.toHaveBeenCalled();
    });
    it("restores the recovery prompt when explicit fresh-key setup fails", async () => {
      await useE2EEStore.getState().initialize("userA");
      vi.mocked(keyStorage.getMetadata).mockResolvedValue("fresh");
      vi.mocked(deviceManager.registerNewDevice).mockRejectedValue(new Error("offline"));
      expect(await useE2EEStore.getState().resolveLegacyArchive("fresh")).toBe(false);
      expect(useE2EEStore.getState().initStatus).toBe("legacy-recovery");
      expect(useE2EEStore.getState().legacyArchive).toEqual(eligible);
    });
    it("does not commit a pending inspection into a different login generation", async () => {
      let complete!: (value: typeof eligible) => void;
      vi.mocked(inspectLegacyKeyArchive).mockReturnValue(new Promise((resolve) => { complete = resolve; }));
      const pending = useE2EEStore.getState().initialize("userA");
      await vi.waitFor(() => expect(inspectLegacyKeyArchive).toHaveBeenCalled());
      publishAuthGenerationChange(42);
      complete(eligible);
      await pending;
      expect(useE2EEStore.getState().initStatus).toBe("uninitialized");
      expect(useE2EEStore.getState().legacyArchive).toBeNull();
    });
  });
  //
  // Trust alerts name the previous account's contacts and carry their identity
  // keys. Loading them concurrently with the different-user wipe lets the read
  // win the race and strand user A's alerts inside user B's session — where
  // the next mark persists them straight back into B's cleared metadata store.

  describe("initialize (different user)", () => {
    it("rejects a foreign registration in the scoped database without deleting keys", async () => {
      publishAuthOwnerChange("userB");
      useE2EEStore.setState({
        peerTrustAlerts: {
          "userA-contact:d1": {
            userId: "userA-contact",
            deviceId: "d1",
            kind: "identity_changed",
            previousKey: "prevKey",
            newKey: "nextKey",
            detectedAt: 1,
          },
        },
      });
      vi.mocked(keyStorage.hasLocalKeys).mockResolvedValue(true);
      vi.mocked(keyStorage.getRegistrationData).mockResolvedValue({
        registrationId: 1,
        deviceId: "devA",
        userId: "userA",
        createdAt: 0,
      });
      vi.mocked(keyStorage.clearAllE2EEData).mockResolvedValue(undefined);
      vi.mocked(e2eeApi.downloadKeyBackup).mockResolvedValue({ success: false });
      vi.mocked(e2eeApi.listMyDevices).mockResolvedValue({ success: true, data: [] });
      vi.mocked(deviceManager.registerNewDevice).mockResolvedValue("devB");

      await useE2EEStore.getState().initialize("userB");

      expect(keyStorage.clearAllE2EEData).not.toHaveBeenCalled();
      expect(useE2EEStore.getState().initStatus).toBe("error");
      expect(useE2EEStore.getState().peerTrustAlerts).toEqual({});
    });

    it("does not load private alerts or create a new device from a foreign scoped registration", async () => {
      publishAuthOwnerChange("userB");
      vi.mocked(keyStorage.hasLocalKeys).mockResolvedValue(true);
      vi.mocked(keyStorage.getRegistrationData).mockResolvedValue({
        registrationId: 1,
        deviceId: "devA",
        userId: "userA",
        createdAt: 0,
      });
      vi.mocked(keyStorage.clearAllE2EEData).mockResolvedValue(undefined);
      vi.mocked(e2eeApi.downloadKeyBackup).mockResolvedValue({ success: false });
      vi.mocked(e2eeApi.listMyDevices).mockResolvedValue({ success: true, data: [] });
      vi.mocked(deviceManager.registerNewDevice).mockResolvedValue("devB");

      await useE2EEStore.getState().initialize("userB");

      expect(keyStorage.clearAllE2EEData).not.toHaveBeenCalled();
      expect(keyStorage.getMetadata).not.toHaveBeenCalled();
      expect(deviceManager.registerNewDevice).not.toHaveBeenCalled();
    });
  });

  // ─── Lost device id recovery (security scan 2026-07-31, N-22) ───
  //
  // hasLocalKeys() looks at identity+registration; getLocalDeviceId() looks
  // ONLY at metadata["deviceId"]. An aborted backup restore could clear the
  // second without the first, and the resulting state is silent and terminal:
  // initStatus "ready" with localDeviceId null, every DM decrypt bailing on
  // that null, handlePrekeyLow returning early, no path back. registration
  // still holds the same device id, so init repairs it instead.

  describe("initialize (keys present, metadata deviceId missing)", () => {
    beforeEach(() => {
      vi.mocked(keyStorage.hasLocalKeys).mockResolvedValue(true);
      vi.mocked(keyStorage.getRegistrationData).mockResolvedValue({
        registrationId: 1,
        deviceId: "dev-recovered",
        userId: "userA",
        createdAt: 0,
      });
      vi.mocked(e2eeApi.downloadKeyBackup).mockResolvedValue({ success: false });
      vi.mocked(e2eeApi.listMyDevices).mockResolvedValue({ success: true, data: [] });
    });

    it("should rewrite deviceId from registration and keep the device usable", async () => {
      vi.mocked(deviceManager.getLocalDeviceId).mockResolvedValue(null);

      await useE2EEStore.getState().initialize("userA");

      // Repaired in IndexedDB, not just in memory — otherwise the next reload
      // (and every direct keyStorage consumer) is back in the broken state.
      expect(keyStorage.setMetadata).toHaveBeenCalledWith(
        "deviceId",
        "dev-recovered"
      );
      expect(useE2EEStore.getState().localDeviceId).toBe("dev-recovered");
      expect(useE2EEStore.getState().initStatus).toBe("ready");
    });

    it("should run the existing re-register path for the recovered id", async () => {
      // listMyDevices returns an empty list: the recovered device is unknown
      // to the server, which is precisely the state an interrupted restore
      // leaves behind. Recovery is worthless if the id never reaches the
      // server, so the repaired id must flow into the existing branch.
      vi.mocked(deviceManager.getLocalDeviceId).mockResolvedValue(null);

      await useE2EEStore.getState().initialize("userA");

      expect(deviceManager.reRegisterDevice).toHaveBeenCalledWith("dev-recovered");
    });

    it("REGRESSION: should not touch metadata when the deviceId is present", async () => {
      vi.mocked(deviceManager.getLocalDeviceId).mockResolvedValue("dev-normal");

      await useE2EEStore.getState().initialize("userA");

      expect(useE2EEStore.getState().localDeviceId).toBe("dev-normal");
      expect(useE2EEStore.getState().initStatus).toBe("ready");
      expect(keyStorage.setMetadata).not.toHaveBeenCalledWith(
        "deviceId",
        expect.anything()
      );
      expect(deviceManager.reRegisterDevice).toHaveBeenCalledWith("dev-normal");
    });
  });

  // ─── Reset ───

  describe("registered identity verification", () => {
    beforeEach(() => {
      vi.mocked(keyStorage.hasLocalKeys).mockResolvedValue(true);
      vi.mocked(keyStorage.getRegistrationData).mockResolvedValue({ registrationId: 1, deviceId: "verified-device", userId: "userA", createdAt: 0 });
      vi.mocked(deviceManager.getLocalDeviceId).mockResolvedValue("verified-device");
      vi.mocked(keyStorage.getIdentityKeyPair).mockResolvedValue({ publicKey: new Uint8Array(32), privateKey: new Uint8Array(32) });
      vi.mocked(e2eeApi.downloadKeyBackup).mockResolvedValue({ success: false });
    });

    it.each(["existing", "new", "restore"] as const)("does not refresh another session after ready replaces auth generation: %s", async mode => {
      historyMocks.selectedChannelId = "old-session-channel";
      vi.mocked(e2eeApi.listMyDevices).mockResolvedValue({ success: true, data: [] });
      let replaced = false;
      const unsubscribe = useE2EEStore.subscribe(state => {
        if (state.initStatus === "ready" && !replaced) {
          replaced = true;
          publishAuthGenerationChange(getAuthSessionSnapshot().generation + 1);
        }
      });
      try {
        if (mode === "existing") await useE2EEStore.getState().initialize("userA");
        else if (mode === "new") {
          vi.mocked(deviceManager.registerNewDevice).mockResolvedValueOnce("new-device");
          await useE2EEStore.getState().setupNewDevice("userA");
        } else {
          vi.mocked(e2eeApi.downloadKeyBackup).mockResolvedValueOnce({ success: true, data: {
            id: "backup", user_id: "userA", version: 1, created_at: "", updated_at: "",
            encrypted_data: "cipher", nonce: "nonce", salt: "salt", algorithm: "test",
          } });
          vi.mocked(keyBackup.restoreFromBackup).mockResolvedValueOnce(true);
          vi.mocked(deviceManager.registerRestoredDevice).mockResolvedValueOnce("restored-device");
          expect(await useE2EEStore.getState().restoreFromRecovery("fixture-password")).toBe(false);
        }
      } finally { unsubscribe(); }
      expect(replaced).toBe(true);
      expect(historyMocks.invalidate).not.toHaveBeenCalled();
      expect(historyMocks.invalidateDM).not.toHaveBeenCalled();
      expect(historyMocks.fetch).not.toHaveBeenCalled();
    });

    it("stops before clearing DM history if channel invalidation replaces the session", async () => {
      historyMocks.selectedChannelId = "previous-session-channel";
      vi.mocked(e2eeApi.listMyDevices).mockResolvedValue({ success: true, data: [] });
      historyMocks.invalidate.mockImplementationOnce(() => publishAuthGenerationChange(getAuthSessionSnapshot().generation + 1));
      await useE2EEStore.getState().initialize("userA");
      expect(historyMocks.invalidate).toHaveBeenCalledOnce();
      expect(historyMocks.invalidateDM).not.toHaveBeenCalled();
      expect(historyMocks.fetch).not.toHaveBeenCalled();
    });

    it("refetches the visible history after existing keys become ready on reload", async () => {
      historyMocks.selectedChannelId = "early-channel";
      vi.mocked(e2eeApi.listMyDevices).mockResolvedValue({ success: true, data: [] });
      historyMocks.fetch.mockImplementationOnce(async () => {
        expect(useE2EEStore.getState().initStatus).toBe("ready");
      });
      await useE2EEStore.getState().initialize("userA");
      expect(historyMocks.invalidate).toHaveBeenCalledOnce();
      expect(historyMocks.invalidateDM).toHaveBeenCalledOnce();
      expect(historyMocks.invalidateDM).toHaveBeenCalledWith({ preserveChannelList: true });
      expect(historyMocks.fetch).toHaveBeenCalledWith("early-channel");
    });

    it.each(["different-key", "foreign-owner", "matching"])("checks server identity: %s", async (scenario) => {
      vi.mocked(e2eeApi.listMyDevices).mockResolvedValue({ success: true, data: [{
        id: "row", user_id: scenario === "foreign-owner" ? "userB" : "userA", device_id: "verified-device", display_name: "Test",
        identity_key: scenario === "different-key" ? "wrong" : btoa("\0".repeat(32)), signed_prekey: "", signed_prekey_id: 0,
        signed_prekey_signature: "", registration_id: 1, last_seen_at: "", created_at: "",
      }] });
      await useE2EEStore.getState().initialize("userA");
      expect(useE2EEStore.getState().initStatus).toBe(scenario === "matching" ? "ready" : "error");
      if (scenario !== "matching") {
        expect(historyMocks.invalidate).not.toHaveBeenCalled();
        expect(historyMocks.fetch).not.toHaveBeenCalled();
      }
      expect(deviceManager.reRegisterDevice).not.toHaveBeenCalled();
      expect(keyStorage.clearAllE2EEData).not.toHaveBeenCalled();
    });

    it("preserves local decryption without re-registering when device lookup is offline", async () => {
      vi.mocked(e2eeApi.listMyDevices).mockRejectedValue(new Error("offline"));
      await useE2EEStore.getState().initialize("userA");
      expect(useE2EEStore.getState().initStatus).toBe("ready");
      expect(deviceManager.reRegisterDevice).not.toHaveBeenCalled();
      expect(keyStorage.clearAllE2EEData).not.toHaveBeenCalled();
    });
  });

  describe("reset", () => {
    it("should reset all state to defaults", async () => {
      useE2EEStore.setState({
        initStatus: "ready",
        localDeviceId: "dev1",
        devices: [{
          id: "1", user_id: "u1", device_id: "dev1", display_name: "Test",
          identity_key: "", signed_prekey: "", signed_prekey_id: 0,
          signed_prekey_signature: "", registration_id: 0,
          last_seen_at: "", created_at: "",
        }],
        hasRecoveryBackup: true,
        decryptionErrors: [{ messageId: "m1", channelId: "ch1", error: "err", timestamp: 1 }],
        isGeneratingKeys: true,
        initError: "old error",
      });

      await useE2EEStore.getState().reset();
      const state = useE2EEStore.getState();

      expect(state.initStatus).toBe("uninitialized");
      expect(state.localDeviceId).toBeNull();
      expect(state.devices).toHaveLength(0);
      expect(state.hasRecoveryBackup).toBe(false);
      expect(state.decryptionErrors).toHaveLength(0);
      expect(state.isGeneratingKeys).toBe(false);
      expect(state.initError).toBeNull();
    });
  });

  // ─── Recovery passphrase policy (pentest 2026-07-26, finding H-10) ───
  //
  // The backup blob holds private keys AND the plaintext message cache, and
  // the server can attack it offline. Before H-10 a one-character passphrase
  // was accepted. Enforcement lives in setRecoveryPassword because BOTH entry
  // points funnel through it; a component-level check would have left
  // completeRecoverySetup open.

  const STRONG_PASSPHRASE = "Correct-Horse-Battery9";

  /** Mock a successful backup + upload. Returns the fake backup payload. */
  function stageSuccessfulBackup() {
    const backup = {
      version: 1,
      algorithm: "aes-256-gcm+pbkdf2-2000000",
      encryptedData: "ZW5j",
      nonce: "bm9u",
      salt: "c2Fs",
    };
    vi.mocked(keyBackup.createBackup).mockResolvedValue(backup);
    vi.mocked(e2eeApi.uploadKeyBackup).mockResolvedValue({ success: true, data: null });
    return backup;
  }

  describe("setRecoveryPassword", () => {
    it("should reject a one-character passphrase without creating a backup", async () => {
      stageSuccessfulBackup();

      await expect(
        useE2EEStore.getState().setRecoveryPassword("a"),
      ).rejects.toBeInstanceOf(WeakRecoveryPassphraseError);

      // Sequence proof: the rejection must happen BEFORE any key material is
      // collected and BEFORE anything is handed to the server. Asserting only
      // on the throw would pass even if the weak-passphrase blob had already
      // been uploaded.
      expect(keyBackup.createBackup).not.toHaveBeenCalled();
      expect(e2eeApi.uploadKeyBackup).not.toHaveBeenCalled();
      expect(useE2EEStore.getState().hasRecoveryBackup).toBe(false);
    });

    it("should reject the other weak shapes the policy names", async () => {
      stageSuccessfulBackup();

      for (const weak of ["short", "aaaaaaaaaaaa", "918273645500", "abcdefghijkl", "password1234"]) {
        await expect(
          useE2EEStore.getState().setRecoveryPassword(weak),
        ).rejects.toBeInstanceOf(WeakRecoveryPassphraseError);
      }

      expect(keyBackup.createBackup).not.toHaveBeenCalled();
      expect(e2eeApi.uploadKeyBackup).not.toHaveBeenCalled();
    });

    it("should carry a translatable reason on the thrown error", async () => {
      stageSuccessfulBackup();

      await expect(
        useE2EEStore.getState().setRecoveryPassword("a"),
      ).rejects.toMatchObject({
        reason: "tooShort",
        i18nKey: "recoveryPasswordTooShort",
      });
    });

    it("should still create and upload a backup for a strong passphrase", async () => {
      // The positive case: a policy that rejected everything would satisfy all
      // of the tests above while breaking the feature outright.
      const backup = stageSuccessfulBackup();

      await useE2EEStore.getState().setRecoveryPassword(STRONG_PASSPHRASE);

      expect(keyBackup.createBackup).toHaveBeenCalledWith(STRONG_PASSPHRASE);
      expect(e2eeApi.uploadKeyBackup).toHaveBeenCalledWith({
        version: backup.version,
        algorithm: backup.algorithm,
        encrypted_data: backup.encryptedData,
        nonce: backup.nonce,
        salt: backup.salt,
      });
      expect(useE2EEStore.getState().hasRecoveryBackup).toBe(true);
    });
  });

  describe("completeRecoverySetup", () => {
    it("should apply the same policy as the settings path", async () => {
      // Second entry point (RecoveryPasswordPrompt). It delegates to
      // setRecoveryPassword, so it must inherit the gate rather than needing
      // its own copy of the rules.
      stageSuccessfulBackup();
      useE2EEStore.setState({ showRecoveryPrompt: true });

      await expect(
        useE2EEStore.getState().completeRecoverySetup("a"),
      ).rejects.toBeInstanceOf(WeakRecoveryPassphraseError);

      expect(keyBackup.createBackup).not.toHaveBeenCalled();
      expect(e2eeApi.uploadKeyBackup).not.toHaveBeenCalled();
      // The prompt stays open — dismissing it here would look like success.
      expect(useE2EEStore.getState().showRecoveryPrompt).toBe(true);
    });

    it("should complete and close the prompt for a strong passphrase", async () => {
      stageSuccessfulBackup();
      useE2EEStore.setState({ showRecoveryPrompt: true });

      await useE2EEStore.getState().completeRecoverySetup(STRONG_PASSPHRASE);

      expect(keyBackup.createBackup).toHaveBeenCalledWith(STRONG_PASSPHRASE);
      expect(useE2EEStore.getState().showRecoveryPrompt).toBe(false);
      expect(useE2EEStore.getState().hasRecoveryBackup).toBe(true);
    });
  });

  describe("restoreFromRecovery (backward compatibility)", () => {
    it("should restore a backup made under a weak legacy passphrase", async () => {
      // The policy is SET-TIME ONLY. Backups created before H-10 was fixed
      // are protected by whatever the user typed then, often a single
      // character. Gating the restore path on the new rules would lock those
      // users out of their own identity keys and message history — the policy
      // would then cause exactly the loss it exists to prevent.
      const legacyWeakPassphrase = "a";

      vi.mocked(e2eeApi.downloadKeyBackup).mockResolvedValue({
        success: true,
        data: {
          id: "b1",
          user_id: "u1",
          version: 1,
          algorithm: "aes-256-gcm",
          encrypted_data: "ZW5j",
          nonce: "bm9u",
          salt: "c2Fs",
          created_at: "2026-01-01T00:00:00Z",
          updated_at: "2026-01-01T00:00:00Z",
        },
      });
      vi.mocked(keyBackup.restoreFromBackup).mockResolvedValue(true);
      vi.mocked(deviceManager.registerRestoredDevice).mockResolvedValue("devRestored");
      vi.mocked(deviceManager.refreshPreKeys).mockResolvedValue(undefined);
      vi.mocked(e2eeApi.listMyDevices).mockResolvedValue({ success: true, data: [] });

      const restored = await useE2EEStore.getState().restoreFromRecovery(legacyWeakPassphrase);

      expect(restored).toBe(true);
      expect(keyBackup.restoreFromBackup).toHaveBeenCalledWith(
        expect.objectContaining({ algorithm: "aes-256-gcm" }),
        legacyWeakPassphrase,
      );
      expect(useE2EEStore.getState().initStatus).toBe("ready");
      expect(useE2EEStore.getState().localDeviceId).toBe("devRestored");
    });
  });

  // ─── Initial State ───

  describe("initial state", () => {
    it("should start uninitialized with no device", () => {
      const state = useE2EEStore.getState();
      expect(state.initStatus).toBe("uninitialized");
      expect(state.localDeviceId).toBeNull();
      expect(state.devices).toHaveLength(0);
      expect(state.hasRecoveryBackup).toBe(false);
      expect(state.isGeneratingKeys).toBe(false);
    });
  });
});

// ──────────────────────────────────
// Identity Key Change Ingestion
// ──────────────────────────────────
//
// signalProtocol queues identity-key changes and the store drains them on
// module load. Exercising that wiring with an EMPTY queue proves nothing: the
// original H-02 regression was "queue produced, nobody consumes it", and an
// always-empty drain mock passes both with and without the consumer. So this
// test stages a real change and replays module load.
//
// It lives outside the main describe because vi.resetModules() builds a second
// store instance; assertions target that fresh module, not the shared import.

describe("e2eeStore — identity key change ingestion", () => {
  it("should surface a queued identity change as an identity_changed alert", async () => {
    const change: IdentityKeyChange = {
      userId: "u9",
      deviceId: "d9",
      previousKey: "prevKey",
      newKey: "nextKey",
      detectedAt: 42,
    };
    signalMocks.drainIdentityKeyChanges.mockReturnValueOnce([change]);

    vi.resetModules();
    const fresh = await import("./e2eeStore");

    expect(signalMocks.drainIdentityKeyChanges).toHaveBeenCalled();
    expect(fresh.useE2EEStore.getState().peerTrustAlerts["u9:d9"]).toEqual({
      userId: "u9",
      deviceId: "d9",
      kind: "identity_changed",
      previousKey: "prevKey",
      newKey: "nextKey",
      detectedAt: 42,
    });
  });

  it("should register itself as a listener so later changes are drained too", async () => {
    // The load-time drain only covers what accumulated before the store
    // existed; without the subscription, every change after startup would sit
    // in the queue forever — the same silent-consumer failure, delayed.
    signalMocks.onIdentityKeyChange.mockClear();
    vi.resetModules();
    await import("./e2eeStore");

    expect(signalMocks.onIdentityKeyChange).toHaveBeenCalled();
  });
});

describe("fetchDevices", () => {
  it("tells a failure from an empty list and keeps the known devices", async () => {
    const device = { id: "1", device_id: "d1" } as never;
    vi.mocked(e2eeApi.listMyDevices).mockResolvedValueOnce({ success: true, data: [device] });
    await useE2EEStore.getState().fetchDevices();
    expect(useE2EEStore.getState()).toMatchObject({ devicesStatus: "ready", devices: [device] });
    vi.mocked(e2eeApi.listMyDevices).mockResolvedValueOnce({ success: false });
    await useE2EEStore.getState().fetchDevices();
    expect(useE2EEStore.getState()).toMatchObject({ devicesStatus: "error", devices: [device] });
    vi.mocked(e2eeApi.listMyDevices).mockRejectedValueOnce(new Error("offline"));
    await useE2EEStore.getState().fetchDevices();
    expect(useE2EEStore.getState().devicesStatus).toBe("error");
  });
});
