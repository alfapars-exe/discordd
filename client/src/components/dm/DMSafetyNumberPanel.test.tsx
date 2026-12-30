import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import type { PublicUser } from "../../types";

const mocks = vi.hoisted(() => ({
  own: vi.fn(), trusted: vi.fn(), verify: vi.fn(), toast: vi.fn(), clear: vi.fn(),
}));
vi.mock("react-i18next", () => {
  const t = (key: string) => key;
  return { useTranslation: () => ({ t }) };
});
vi.mock("../../crypto/keyStorage", () => ({
  getIdentityKeyPair: mocks.own,
  getAllTrustedIdentities: mocks.trusted,
  setTrustedIdentityVerified: mocks.verify,
}));
vi.mock("../../crypto/safetyNumber", () => ({ computeSafetyNumber: () => "12345" }));
vi.mock("../../stores/e2eeStore", () => {
  const state = { peerTrustAlerts: {}, clearPeerTrustAlert: mocks.clear };
  return { useE2EEStore: (select: (value: typeof state) => unknown) => select(state) };
});
vi.mock("../../stores/toastStore", () => {
  const state = { addToast: mocks.toast };
  return { useToastStore: (select: (value: typeof state) => unknown) => select(state) };
});
import DMSafetyNumberPanel from "./DMSafetyNumberPanel";

const peer = (id: string) => ({ id, username: id }) as unknown as PublicUser;
const device = { userId: "peer", deviceId: "device-1", identityKey: new Uint8Array(), firstSeen: 1, verified: false };

beforeEach(() => {
  vi.clearAllMocks();
  mocks.own.mockResolvedValue({ publicKey: new Uint8Array() });
  mocks.trusted.mockResolvedValue([device]);
});
afterEach(cleanup);

it("reports unreadable keys instead of claiming there is nothing to verify", async () => {
  mocks.trusted.mockRejectedValue(new Error("db"));
  render(<DMSafetyNumberPanel otherUser={peer("peer")} onClose={() => {}} />);
  expect((await screen.findByRole("alert")).textContent).toBe("trustPanelLoadError");
  expect(screen.queryByText("trustPanelEmpty")).toBeNull();
});

it("drops the previous peer's devices when the next peer cannot be loaded", async () => {
  const view = render(<DMSafetyNumberPanel otherUser={peer("peer")} onClose={() => {}} />);
  await screen.findByText("device-1");
  mocks.trusted.mockRejectedValue(new Error("db"));
  view.rerender(<DMSafetyNumberPanel otherUser={peer("other")} onClose={() => {}} />);
  await screen.findByRole("alert");
  expect(screen.queryByText("device-1")).toBeNull();
});

it.each([
  ["a rejected write", () => mocks.verify.mockRejectedValue(new Error("db"))],
  ["a missing device", () => mocks.verify.mockResolvedValue(false)],
])("keeps the device unverified and says so after %s", async (_name, arrange) => {
  arrange();
  render(<DMSafetyNumberPanel otherUser={peer("peer")} onClose={() => {}} />);
  fireEvent.click(await screen.findByText("markVerified"));
  await waitFor(() => expect(mocks.toast).toHaveBeenCalledWith("error", "markVerifiedError"));
  expect(mocks.clear).not.toHaveBeenCalled();
  expect(screen.getByText("unverified")).toBeTruthy();
});
