import { render, screen } from "@testing-library/react";
import { ConnectionState } from "livekit-client";
import { beforeEach, describe, expect, it, vi } from "vitest";

let state: string = ConnectionState.Connected;
vi.mock("@livekit/components-react", () => ({
  useMaybeRoomContext: () => ({}),
  useConnectionState: () => state,
}));
vi.mock("react-i18next", () => ({ useTranslation: () => ({ t: (key: string) => key }) }));
vi.mock("../../utils/nativePlugins", () => ({ isNativeVoice: () => false }));

import VoiceConnectionStatus from "./VoiceConnectionStatus";
import { useVoiceRecoveryStore } from "../../stores/voiceRecoveryStore";

describe("VoiceConnectionStatus", () => {
  beforeEach(() => { useVoiceRecoveryStore.setState({ phase: "idle" } as never); });

  it.each([
    [ConnectionState.Connecting, "connectingToVoice"],
    [ConnectionState.Reconnecting, "reconnectingToVoice"],
    [ConnectionState.SignalReconnecting, "reconnectingToVoice"],
    [ConnectionState.Disconnected, "voiceDisconnectedHint"],
  ])("shows a translated message for %s", (value, key) => {
    state = value;
    render(<VoiceConnectionStatus />);
    expect(screen.getByRole("status")).toHaveTextContent(key);
  });

  it("never shows a raw state name for an unknown state", () => {
    state = "someFutureState";
    render(<VoiceConnectionStatus />);
    expect(screen.getByRole("status")).toHaveTextContent("connectingToVoice");
    expect(screen.getByRole("status")).not.toHaveTextContent("someFutureState");
  });

  it("stays hidden once connected unless asked to show it", () => {
    state = ConnectionState.Connected;
    const { container } = render(<VoiceConnectionStatus />);
    expect(container).toBeEmptyDOMElement();
  });
});
