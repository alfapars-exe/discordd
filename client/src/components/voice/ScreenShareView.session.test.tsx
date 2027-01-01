import { render, screen } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import ScreenShareView from "./ScreenShareView";
import { createScreenShareSessionName, screenShareSessionId } from "../../webrtc/screenShareSession";

const fixture = vi.hoisted(() => ({
  tracks: [] as Array<{ participant: { identity: string; isLocal?: boolean }; publication: { trackSid: string; trackName: string } }>,
  state: { watchingScreenShares: { publisher: true }, watchingScreenShareSessions: {} as Record<string, string> },
}));
vi.mock("@livekit/components-react", () => ({ useTracks: () => fixture.tracks }));
vi.mock("../../stores/voiceStore", () => ({ useVoiceStore: (select: (state: typeof fixture.state) => unknown) => select(fixture.state) }));
vi.mock("react-i18next", () => ({ useTranslation: () => ({ t: (key: string) => key }) }));
vi.mock("./ScreenSharePanel", () => ({ default: ({ trackRef }: { trackRef: { publication: { trackSid: string } } }) => <div>{trackRef.publication.trackSid}</div> }));
vi.mock("./ScreenShareResizeHandle", () => ({ default: () => null }));

it("does not render an old subscribed capture while its unsubscribe is pending", () => {
  const previous = createScreenShareSessionName(), selected = createScreenShareSessionName();
  fixture.state.watchingScreenShareSessions = { publisher: screenShareSessionId(selected)! };
  fixture.tracks = [
    { participant: { identity: "publisher" }, publication: { trackSid: "old-video", trackName: previous } },
    { participant: { identity: "publisher" }, publication: { trackSid: "selected-video", trackName: selected } },
  ];
  const view = render(<ScreenShareView />);
  expect(screen.queryByText("old-video")).toBeNull();
  expect(screen.getByText("selected-video")).toBeInTheDocument();
  fixture.state.watchingScreenShareSessions = {};
  view.rerender(<ScreenShareView />);
  expect(screen.queryByText("old-video")).toBeNull();
  expect(screen.queryByText("selected-video")).toBeNull();
});

it("keeps local placeholders and unmarked legacy broadcasts visible after opt-in", () => {
  fixture.state.watchingScreenShareSessions = {};
  fixture.tracks = [{ participant: { identity: "publisher" }, publication: { trackSid: "legacy-video", trackName: "screen" } }];
  const view = render(<ScreenShareView />);
  expect(screen.getByText("legacy-video")).toBeInTheDocument();
  fixture.tracks = [{ participant: { identity: "publisher", isLocal: true }, publication: { trackSid: "local-video", trackName: createScreenShareSessionName() } }];
  view.rerender(<ScreenShareView />);
  expect(screen.getByText("local-video")).toBeInTheDocument();
});
