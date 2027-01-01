import { describe, it, expect, beforeEach, afterEach, vi } from "vitest";

import { useVoiceStore } from "../../stores/voiceStore";
import * as voiceApi from "../../api/voice";
import { handleVoiceEvent } from "./voiceEventHandlers";
import type { WSHandlerContext } from "./types";
import type { WSPayloadMap } from "../../types/ws";
import { playJoinSound, playLeaveSound } from "../../utils/sounds";
import { publishAuthGenerationChange, publishAuthOwnerChange } from "../../api/authSessionEvents";

// vi.hoisted: the toastStore factory below runs before top-level consts are
// initialised, so the spy must be created in the hoisted scope (§4 TDZ trap).
const addToast = vi.hoisted(() => vi.fn());
const openTab = vi.hoisted(() => vi.fn());

vi.mock("../../api/voice", () => ({ getVoiceToken: vi.fn() }));
vi.mock("../../api/client", () => ({ ensureFreshToken: vi.fn(), getAuthGeneration: () => 1 }));
vi.mock("../../utils/sounds", () => ({
  playJoinSound: vi.fn(),
  playVoiceEventSound: vi.fn(),
  playWatchStartSound: vi.fn(),
  playWatchStopSound: vi.fn(),
  playLeaveSound: vi.fn(),
  prepareAudioContext: vi.fn(),
  releaseAudioContextWhenIdle: vi.fn(),
}));
vi.mock("../../stores/preferencesStore", () => ({
  usePreferencesStore: { getState: () => ({ set: vi.fn() }) },
}));
vi.mock("../../stores/serverStore", () => ({
  useServerStore: { getState: () => ({ activeServerId: "srv1", servers: [] }) },
}));
vi.mock("../../stores/channelStore", () => ({
  useChannelStore: { getState: () => ({ categories: [] }) },
}));
vi.mock("../../stores/uiStore", () => ({
  useUIStore: { getState: () => ({ panels: {}, openTab, setActiveTab: vi.fn() }) },
}));
vi.mock("../../stores/toastStore", () => ({
  useToastStore: { getState: () => ({ addToast }) },
}));
vi.mock("../../stores/authStore", () => ({
  useAuthStore: { getState: () => ({ user: { id: "me" } }) },
}));
// Echoes the key plus its interpolation options so tests can assert which
// key was used and what was interpolated into it.
vi.mock("../../i18n", () => ({
  default: {
    t: (k: string, o?: Record<string, unknown>) => (o ? `${k}|${JSON.stringify(o)}` : k),
  },
}));
vi.mock("../../stores/shared/voiceRecovery", () => ({
  isVoiceRecoveryAllowed: () => false,
  // Partial-mock trap (PROJECT_MEMORY §4): the force-move path also calls
  // clearVoiceRecoveryMark; a factory missing it fails at collect time.
  clearVoiceRecoveryMark: vi.fn(),
  // Same trap for the tests that run the real joinVoiceChannel commit.
  markVoiceActive: vi.fn(),
}));

const ctx: WSHandlerContext = { sendVoiceJoin: vi.fn() };

function resetStore() {
  useVoiceStore.setState({
    voiceStates: {},
    currentVoiceChannelId: null,
    pendingVoiceChannelId: null,
    watchingScreenShares: {},
    screenShareQualityGradeByPublisher: {},
    screenShareQualityHistoryByPublisher: {},
    screenShareViewers: {},
    isStreaming: false,
    _wsSend: null,
  });
}

const baseStateUpdate = {
  user_id: "streamer1",
  channel_id: "ch1",
  username: "alice",
  display_name: "Alice",
  avatar_url: "",
  is_muted: false,
  is_deafened: false,
  is_server_muted: false,
  is_server_deafened: false,
};

describe("handleVoiceEvent — voice_state_update stream-stop cleanup", () => {
  beforeEach(() => {
    resetStore();
  });

  it("clears watchingScreenShares[userId] when a streamer's is_streaming flips true→false", async () => {
    useVoiceStore.setState({
      currentVoiceChannelId: "ch1",
      voiceStates: {
        ch1: [{ ...baseStateUpdate, is_streaming: true }],
      },
      watchingScreenShares: { streamer1: true },
      screenShareQualityGradeByPublisher: { streamer1: "good" },
    });

    await handleVoiceEvent(
      {
        op: "voice_state_update",
        d: { ...baseStateUpdate, action: "update", is_streaming: false },
      },
      ctx,
    );

    const state = useVoiceStore.getState();
    expect(state.watchingScreenShares.streamer1).toBeUndefined();
    expect(state.screenShareQualityGradeByPublisher.streamer1).toBeUndefined();
  });

  it("also clears for the local user's own stop (drops the !isMe guard)", async () => {
    useVoiceStore.setState({
      currentVoiceChannelId: "ch1",
      voiceStates: {
        ch1: [{ ...baseStateUpdate, user_id: "me", is_streaming: true }],
      },
      screenShareQualityGradeByPublisher: { me: "fair" },
    });

    await handleVoiceEvent(
      {
        op: "voice_state_update",
        d: { ...baseStateUpdate, user_id: "me", action: "update", is_streaming: false },
      },
      ctx,
    );

    expect(useVoiceStore.getState().screenShareQualityGradeByPublisher.me).toBeUndefined();
  });

  it("does NOT clear on a join action — prevStates is empty, no false-positive cleanup", async () => {
    useVoiceStore.setState({
      currentVoiceChannelId: "ch1",
      voiceStates: {},
      watchingScreenShares: { streamer1: true },
    });

    await handleVoiceEvent(
      {
        op: "voice_state_update",
        d: { ...baseStateUpdate, action: "join", is_streaming: false },
      },
      ctx,
    );

    expect(useVoiceStore.getState().watchingScreenShares.streamer1).toBe(true);
  });

  it("does NOT clear when is_streaming stays true (no transition)", async () => {
    useVoiceStore.setState({
      currentVoiceChannelId: "ch1",
      voiceStates: {
        ch1: [{ ...baseStateUpdate, is_streaming: true }],
      },
      watchingScreenShares: { streamer1: true },
    });

    await handleVoiceEvent(
      {
        op: "voice_state_update",
        d: { ...baseStateUpdate, action: "update", is_streaming: true, is_muted: true },
      },
      ctx,
    );

    expect(useVoiceStore.getState().watchingScreenShares.streamer1).toBe(true);
  });

  it("does NOT clear for a streamer in a different channel", async () => {
    useVoiceStore.setState({
      currentVoiceChannelId: "ch1",
      voiceStates: {
        ch2: [{ ...baseStateUpdate, channel_id: "ch2", is_streaming: true }],
      },
      watchingScreenShares: { streamer1: true },
    });

    await handleVoiceEvent(
      {
        op: "voice_state_update",
        d: {
          ...baseStateUpdate,
          channel_id: "ch2",
          action: "update",
          is_streaming: false,
        },
      },
      ctx,
    );

    expect(useVoiceStore.getState().watchingScreenShares.streamer1).toBe(true);
  });

  it("clears at once when the watched streamer leaves our channel", async () => {
    useVoiceStore.setState({
      currentVoiceChannelId: "ch1",
      voiceStates: {
        ch1: [{ ...baseStateUpdate, is_streaming: true }],
      },
      watchingScreenShares: { streamer1: true },
    });

    await handleVoiceEvent(
      {
        op: "voice_state_update",
        d: { ...baseStateUpdate, action: "leave", is_streaming: true },
      },
      ctx,
    );

    expect(useVoiceStore.getState().watchingScreenShares.streamer1).toBeUndefined();
  });
});

describe("self channel notification ownership", () => {
  const token = { token: "token", url: "wss://voice.example", channel_id: "ch2" };
  let joinSpy: ReturnType<typeof vi.spyOn>;

  beforeEach(() => {
    resetStore();
    vi.clearAllMocks();
    publishAuthOwnerChange("me");
    publishAuthGenerationChange(1);
    useVoiceStore.setState({
      currentVoiceChannelId: "ch1", isMuted: true, isDeafened: true,
      isServerMuted: true, isServerDeafened: true, wasReplaced: false,
    });
    joinSpy = vi.spyOn(useVoiceStore.getState(), "joinVoiceChannel").mockImplementation(async channelId => {
      useVoiceStore.setState({ _joinGeneration: useVoiceStore.getState()._joinGeneration + 1, currentVoiceChannelId: channelId });
      return { ...token, channel_id: channelId };
    });
  });

  afterEach(() => joinSpy.mockRestore());

  const selfFanout = async () => {
    for (const [channelId, action] of [["ch1", "leave"], ["ch2", "join"]] as const) {
      await handleVoiceEvent({ op: "voice_state_update", d: {
        ...baseStateUpdate, user_id: "me", channel_id: channelId, action,
        is_streaming: false, is_muted: true, is_deafened: true, is_server_muted: true, is_server_deafened: true,
      } }, ctx);
    }
  };

  it.each(["before", "after"])("announces a forced move once when self fanout arrives %s it", async order => {
    if (order === "before") await selfFanout();
    await handleVoiceEvent({ op: "voice_force_move", d: { channel_id: "ch2" } }, ctx);
    if (order === "after") await selfFanout();
    expect(playJoinSound).toHaveBeenCalledOnce();
    expect(playLeaveSound).not.toHaveBeenCalled();
    expect(ctx.sendVoiceJoin).toHaveBeenCalledExactlyOnceWith("ch2");
    expect(useVoiceStore.getState()).toMatchObject({ currentVoiceChannelId: "ch2", isMuted: true, isDeafened: true, isServerMuted: true, isServerDeafened: true });
    await handleVoiceEvent({ op: "voice_force_move", d: { channel_id: "ch2" } }, ctx);
    expect(joinSpy).toHaveBeenCalledOnce();
    expect(playJoinSound).toHaveBeenCalledOnce();
  });

  it("ignores a duplicate move while its token is pending and emits no premature cue", async () => {
    let resolve!: (value: typeof token) => void;
    joinSpy.mockImplementation(() => {
      useVoiceStore.setState({ _joinGeneration: useVoiceStore.getState()._joinGeneration + 1, pendingVoiceChannelId: "ch2" });
      return new Promise(done => { resolve = done; });
    });
    await handleVoiceEvent({ op: "voice_force_move", d: { channel_id: "ch2" } }, ctx);
    await selfFanout();
    await handleVoiceEvent({ op: "voice_force_move", d: { channel_id: "ch2" } }, ctx);
    expect(joinSpy).toHaveBeenCalledOnce();
    expect(playJoinSound).not.toHaveBeenCalled();
    useVoiceStore.setState({ currentVoiceChannelId: "ch2", pendingVoiceChannelId: null });
    resolve(token);
    await vi.waitFor(() => expect(playJoinSound).toHaveBeenCalledOnce());
    expect(playLeaveSound).not.toHaveBeenCalled();
  });

  it("keeps a failed move silent and reconciles membership", async () => {
    const send = vi.fn();
    useVoiceStore.setState({ _wsSend: send });
    joinSpy.mockResolvedValue(null);
    await handleVoiceEvent({ op: "voice_force_move", d: { channel_id: "ch2" } }, ctx);
    expect(send).toHaveBeenCalledWith("voice_leave", {});
    expect(playJoinSound).not.toHaveBeenCalled();
    expect(playLeaveSound).not.toHaveBeenCalled();
  });

  it.each(["newer-move", "auth-change"])("ignores an old token after %s", async change => {
    let resolve!: (value: typeof token) => void;
    joinSpy.mockImplementationOnce(() => {
      useVoiceStore.setState({ _joinGeneration: useVoiceStore.getState()._joinGeneration + 1, pendingVoiceChannelId: "ch2" });
      return new Promise(done => { resolve = done; });
    });
    await handleVoiceEvent({ op: "voice_force_move", d: { channel_id: "ch2" } }, ctx);
    if (change === "newer-move") {
      await handleVoiceEvent({ op: "voice_force_move", d: { channel_id: "ch3" } }, ctx);
    } else publishAuthGenerationChange(2);
    const cueCount = vi.mocked(playJoinSound).mock.calls.length;
    resolve(token);
    await Promise.resolve();
    expect(playJoinSound).toHaveBeenCalledTimes(cueCount);
    expect(ctx.sendVoiceJoin).not.toHaveBeenCalledWith("ch2");
    expect(playLeaveSound).not.toHaveBeenCalled();
  });

  it.each(["voice_force_disconnect", "voice_afk_kick"] as const)("announces %s once after cleanup, independently of self fanout", async op => {
    const event = op === "voice_force_disconnect"
      ? { op, d: {} } as const
      : { op, d: { channel_name: "General", server_name: "Server" } } as const;
    await selfFanout();
    await handleVoiceEvent(event, ctx);
    expect(useVoiceStore.getState().currentVoiceChannelId).toBeNull();
    expect(playLeaveSound).toHaveBeenCalledOnce();
    expect(playJoinSound).not.toHaveBeenCalled();
    await handleVoiceEvent(event, ctx);
    expect(playLeaveSound).toHaveBeenCalledOnce();
  });

  it("keeps session replacement and self snapshot synchronization silent", async () => {
    await handleVoiceEvent({ op: "voice_replaced", d: {} }, ctx);
    await handleVoiceEvent({ op: "voice_states_sync", d: { states: [] } }, ctx);
    await selfFanout();
    expect(playJoinSound).not.toHaveBeenCalled();
    expect(playLeaveSound).not.toHaveBeenCalled();
  });
});

describe("handleVoiceEvent — voice_states_sync streaming re-assert", () => {
  beforeEach(() => {
    resetStore();
  });

  it("re-asserts is_streaming=true via WS when client is streaming locally but server lost the flag", async () => {
    const wsSend = vi.fn();
    useVoiceStore.setState({
      currentVoiceChannelId: "ch1",
      isStreaming: true,
      livekitToken: "tok",
      _wsSend: wsSend,
    });

    await handleVoiceEvent(
      {
        op: "voice_states_sync",
        d: {
          states: [
            {
              ...baseStateUpdate,
              user_id: "me",
              channel_id: "ch1",
              is_streaming: false,
            },
          ],
        },
      },
      ctx,
    );

    expect(wsSend).toHaveBeenCalledWith("voice_state_update_request", { is_streaming: true });
  });

  it("does NOT re-assert when server already has is_streaming=true", async () => {
    const wsSend = vi.fn();
    useVoiceStore.setState({
      currentVoiceChannelId: "ch1",
      isStreaming: true,
      livekitToken: "tok",
      _wsSend: wsSend,
    });

    await handleVoiceEvent(
      {
        op: "voice_states_sync",
        d: {
          states: [
            {
              ...baseStateUpdate,
              user_id: "me",
              channel_id: "ch1",
              is_streaming: true,
            },
          ],
        },
      },
      ctx,
    );

    expect(wsSend).not.toHaveBeenCalled();
  });

  it("does NOT re-assert when client is not streaming locally", async () => {
    const wsSend = vi.fn();
    useVoiceStore.setState({
      currentVoiceChannelId: "ch1",
      isStreaming: false,
      livekitToken: "tok",
      _wsSend: wsSend,
    });

    await handleVoiceEvent(
      {
        op: "voice_states_sync",
        d: {
          states: [
            {
              ...baseStateUpdate,
              user_id: "me",
              channel_id: "ch1",
              is_streaming: false,
            },
          ],
        },
      },
      ctx,
    );

    expect(wsSend).not.toHaveBeenCalled();
  });

  it("does NOT re-assert when channels mismatch — sendVoiceJoin handles that path instead", async () => {
    const wsSend = vi.fn();
    const sendVoiceJoin = vi.fn();
    useVoiceStore.setState({
      currentVoiceChannelId: "ch1",
      isStreaming: true,
      livekitToken: "tok",
      _wsSend: wsSend,
    });

    await handleVoiceEvent(
      {
        op: "voice_states_sync",
        d: {
          states: [
            {
              ...baseStateUpdate,
              user_id: "me",
              channel_id: "ch2",
              is_streaming: false,
            },
          ],
        },
      },
      { sendVoiceJoin },
    );

    expect(sendVoiceJoin).toHaveBeenCalledWith("ch1");
    expect(wsSend).not.toHaveBeenCalled();
  });
});

// Cross-channel switch consistency: the server now carries IsServerMuted/
// IsServerDeafened forward to the new channel on a same-server channel
// switch (Discord-like — a moderator's server-mute survives the muted user
// changing channels, it doesn't silently lift). These tests pin the client
// side of that contract.
describe("handleVoiceEvent — voice_state_update self server-mute/deafen enforcement", () => {
  beforeEach(() => {
    resetStore();
  });

  it("applies is_server_muted/is_server_deafened to self on a JOIN broadcast (not just 'update') — this is what restores the flags after a cross-channel switch", async () => {
    useVoiceStore.setState({
      currentVoiceChannelId: "ch2",
      isServerMuted: false,
      isServerDeafened: false,
    });

    await handleVoiceEvent(
      {
        op: "voice_state_update",
        d: {
          ...baseStateUpdate,
          user_id: "me",
          channel_id: "ch2",
          action: "join",
          is_streaming: false,
          is_server_muted: true,
          is_server_deafened: true,
        },
      },
      ctx,
    );

    const state = useVoiceStore.getState();
    expect(state.isServerMuted).toBe(true);
    expect(state.isServerDeafened).toBe(true);
  });

  it("still applies on an UPDATE broadcast (regression guard for the pre-existing behavior)", async () => {
    useVoiceStore.setState({
      currentVoiceChannelId: "ch1",
      isServerMuted: false,
      isServerDeafened: false,
    });

    await handleVoiceEvent(
      {
        op: "voice_state_update",
        d: {
          ...baseStateUpdate,
          user_id: "me",
          action: "update",
          is_streaming: false,
          is_server_muted: true,
          is_server_deafened: false,
        },
      },
      ctx,
    );

    const state = useVoiceStore.getState();
    expect(state.isServerMuted).toBe(true);
    expect(state.isServerDeafened).toBe(false);
  });

  it("does not apply for another user's join/update — only self enforcement", async () => {
    useVoiceStore.setState({
      currentVoiceChannelId: "ch1",
      isServerMuted: false,
      isServerDeafened: false,
    });

    await handleVoiceEvent(
      {
        op: "voice_state_update",
        d: { ...baseStateUpdate, user_id: "someone-else", action: "join", is_streaming: false, is_server_muted: true, is_server_deafened: true },
      },
      ctx,
    );

    const state = useVoiceStore.getState();
    expect(state.isServerMuted).toBe(false);
    expect(state.isServerDeafened).toBe(false);
  });
});

describe("handleVoiceEvent — voice_force_move preserves server-mute/deafen across the move", () => {
  let joinSpy: ReturnType<typeof vi.spyOn>;

  beforeEach(() => {
    resetStore();
    // Isolate from joinVoiceChannel's real network/device side effects
    // (token fetch, mic permission, native plugins) — the fix under test
    // runs synchronously right after leaveVoiceChannel(), before this
    // promise needs to settle either way.
    joinSpy = vi
      .spyOn(useVoiceStore.getState(), "joinVoiceChannel")
      .mockResolvedValue(null);
  });

  afterEach(() => {
    joinSpy.mockRestore();
  });

  it("restores isServerMuted/isServerDeafened immediately after the leave+join cycle starts — before the async join even settles", async () => {
    useVoiceStore.setState({
      currentVoiceChannelId: "ch1",
      isServerMuted: true,
      isServerDeafened: true,
    });

    await handleVoiceEvent(
      { op: "voice_force_move", d: { channel_id: "ch2", channel_name: "General" } },
      ctx,
    );

    // leaveVoiceChannel() resets these to false; the fix restores them
    // synchronously right after, well before joinVoiceChannel() resolves.
    const state = useVoiceStore.getState();
    expect(state.isServerMuted).toBe(true);
    expect(state.isServerDeafened).toBe(true);
    expect(joinSpy).toHaveBeenCalledWith("ch2", expect.any(Object));
  });

  it("does not fabricate a server-mute that wasn't there before the move", async () => {
    useVoiceStore.setState({
      currentVoiceChannelId: "ch1",
      isServerMuted: false,
      isServerDeafened: false,
    });

    await handleVoiceEvent(
      { op: "voice_force_move", d: { channel_id: "ch2", channel_name: "General" } },
      ctx,
    );

    const state = useVoiceStore.getState();
    expect(state.isServerMuted).toBe(false);
    expect(state.isServerDeafened).toBe(false);
  });
});

// The moved user's side of a moderator move, run against the REAL
// joinVoiceChannel (only its token API is mocked): the event reaches every
// session of the user, must be scoped to the voice session's server rather
// than the viewed one ("srv1" in the serverStore mock), and may carry the
// target room's credentials.
describe("handleVoiceEvent — voice_force_move ownership, server and embedded credentials", () => {
  const tokenFor = (sub: string) => `h.${btoa(JSON.stringify({ sub }))}.s`;
  const embedded = {
    token: tokenFor("me"), url: "wss://embedded.test", channel_id: "ch2",
    e2ee_passphrase: "embedded-key", e2ee_key_index: 3, e2ee_key_epoch: 3, e2ee_key_context: "room-3",
  };
  const http = { token: "http-token", url: "wss://http.test", channel_id: "ch2" };
  const tokens = vi.mocked(voiceApi.getVoiceToken);
  const send = vi.fn();
  const moved = () => vi.waitFor(() => expect(ctx.sendVoiceJoin).toHaveBeenCalled());

  beforeEach(() => {
    resetStore();
    vi.clearAllMocks();
    publishAuthOwnerChange("me");
    publishAuthGenerationChange(1);
    tokens.mockReset().mockResolvedValue({ success: true, data: http });
    useVoiceStore.setState({
      currentVoiceChannelId: "ch1", currentVoiceServerId: "srv1", livekitUrl: "wss://old.test", livekitToken: "old-token",
      isMuted: false, isDeafened: false, isServerMuted: false, isServerDeafened: false,
      inputMode: "voice_activity", wasReplaced: false, _wsSend: send,
    });
  });

  afterEach(() => {
    useVoiceStore.getState().leaveVoiceChannel();
    useVoiceStore.setState({ _wsSend: null });
  });

  it("is ignored by a session that is not in voice — no leave, no join, nothing sent", async () => {
    // A failing token request is what used to make an idle session send
    // voice_leave and remove the real session from voice.
    tokens.mockResolvedValue({ success: false, status: 403, error: "forbidden" });
    useVoiceStore.setState({ currentVoiceChannelId: null, currentVoiceServerId: null, livekitUrl: null, livekitToken: null });
    const before = useVoiceStore.getState();
    const leave = vi.spyOn(before, "leaveVoiceChannel");
    const join = vi.spyOn(before, "joinVoiceChannel");
    try {
      await expect(handleVoiceEvent({ op: "voice_force_move", d: { channel_id: "ch2", server_id: "srv1", voice: embedded } }, ctx)).resolves.toBe(true);
      await handleVoiceEvent({ op: "voice_force_move", d: { channel_id: "ch2" } }, ctx);
      await new Promise(done => setTimeout(done, 0));
      expect(leave).not.toHaveBeenCalled();
      expect(join).not.toHaveBeenCalled();
    } finally {
      leave.mockRestore();
      join.mockRestore();
    }
    expect(tokens).not.toHaveBeenCalled();
    expect(send).not.toHaveBeenCalled();
    expect(ctx.sendVoiceJoin).not.toHaveBeenCalled();
    expect(playJoinSound).not.toHaveBeenCalled();
    expect(openTab).not.toHaveBeenCalled();
    expect(addToast).not.toHaveBeenCalled();
    expect(useVoiceStore.getState()).toMatchObject({
      currentVoiceChannelId: null, pendingVoiceChannelId: null, livekitToken: null, _joinGeneration: before._joinGeneration,
    });
  });

  it("joins through the voice session's server while the user views another one", async () => {
    useVoiceStore.setState({ currentVoiceServerId: "srv-voice" });
    await handleVoiceEvent({ op: "voice_force_move", d: { channel_id: "ch2" } }, ctx);
    await moved();
    expect(tokens).toHaveBeenCalledExactlyOnceWith("srv-voice", "ch2", expect.anything());
    expect(useVoiceStore.getState()).toMatchObject({ currentVoiceChannelId: "ch2", currentVoiceServerId: "srv-voice", livekitToken: "http-token" });
    expect(ctx.sendVoiceJoin).toHaveBeenCalledExactlyOnceWith("ch2");
    expect(playJoinSound).toHaveBeenCalledOnce();
    expect(send).not.toHaveBeenCalledWith("voice_leave", {});
    // Opening the tab would navigate the user away from the server in view.
    expect(openTab).not.toHaveBeenCalled();
  });

  it("prefers the event's server_id over the locally tracked voice server", async () => {
    useVoiceStore.setState({ currentVoiceServerId: "srv-local" });
    await handleVoiceEvent({ op: "voice_force_move", d: { channel_id: "ch2", server_id: "srv-event" } }, ctx);
    await moved();
    expect(tokens).toHaveBeenCalledExactlyOnceWith("srv-event", "ch2", expect.anything());
    expect(useVoiceStore.getState().currentVoiceServerId).toBe("srv-event");
  });

  it("falls back to the viewed server when neither the event nor the session names one, and opens the tab", async () => {
    useVoiceStore.setState({ currentVoiceServerId: null });
    await handleVoiceEvent({ op: "voice_force_move", d: { channel_id: "ch2", channel_name: "General" } }, ctx);
    await moved();
    expect(tokens).toHaveBeenCalledExactlyOnceWith("srv1", "ch2", expect.anything());
    expect(openTab).toHaveBeenCalledExactlyOnceWith("ch2", "voice", "General", undefined);
  });

  it("commits embedded credentials without a token request and then announces the move", async () => {
    useVoiceStore.setState({ isMuted: true, isDeafened: true, isServerMuted: true, isServerDeafened: true });
    let committedAtJoinFrame: string | null = null;
    vi.mocked(ctx.sendVoiceJoin).mockImplementationOnce(() => { committedAtJoinFrame = useVoiceStore.getState().livekitToken; });
    await handleVoiceEvent({ op: "voice_force_move", d: { channel_id: "ch2", channel_name: "General", server_id: "srv1", voice: embedded } }, ctx);
    await moved();
    expect(tokens).not.toHaveBeenCalled();
    const state = useVoiceStore.getState();
    expect(state).toMatchObject({
      currentVoiceChannelId: "ch2", currentVoiceServerId: "srv1", pendingVoiceChannelId: null,
      livekitUrl: "wss://embedded.test", livekitToken: embedded.token,
      e2eePassphrase: "embedded-key", e2eeKeyIndex: 3, e2eeKeyEpoch: 3, e2eeKeyContext: "room-3",
      isMuted: true, isDeafened: true, isServerMuted: true, isServerDeafened: true,
    });
    expect(state._joinCommit?.generation).toBe(state._joinGeneration);
    expect(committedAtJoinFrame).toBe(embedded.token);
    expect(ctx.sendVoiceJoin).toHaveBeenCalledExactlyOnceWith("ch2");
    expect(playJoinSound).toHaveBeenCalledOnce();
    expect(playLeaveSound).not.toHaveBeenCalled();
    expect(openTab).toHaveBeenCalledExactlyOnceWith("ch2", "voice", "General", undefined);
    expect(send).not.toHaveBeenCalledWith("voice_leave", {});
  });

  it.each([
    ["another channel", { ...embedded, channel_id: "ch9" }],
    ["another account", { ...embedded, token: tokenFor("someone-else") }],
    ["an empty token", { ...embedded, token: "" }],
    ["an empty url", { ...embedded, url: "" }],
  ])("falls back to the token request when the embedded credentials are for %s", async (_label, voice) => {
    await handleVoiceEvent({ op: "voice_force_move", d: { channel_id: "ch2", server_id: "srv1", voice } }, ctx);
    await moved();
    expect(tokens).toHaveBeenCalledExactlyOnceWith("srv1", "ch2", expect.anything());
    expect(useVoiceStore.getState()).toMatchObject({
      currentVoiceChannelId: "ch2", livekitToken: "http-token", livekitUrl: "wss://http.test", e2eePassphrase: null,
    });
    expect(ctx.sendVoiceJoin).toHaveBeenCalledExactlyOnceWith("ch2");
  });

  it("reconciles with voice_leave when the owning session cannot join the target", async () => {
    tokens.mockResolvedValue({ success: false, status: 403, error: "forbidden" });
    await handleVoiceEvent({ op: "voice_force_move", d: { channel_id: "ch2", server_id: "srv1" } }, ctx);
    await vi.waitFor(() => expect(send).toHaveBeenCalledWith("voice_leave", {}));
    expect(ctx.sendVoiceJoin).not.toHaveBeenCalled();
    expect(playJoinSound).not.toHaveBeenCalled();
    expect(openTab).not.toHaveBeenCalled();
    expect(useVoiceStore.getState().currentVoiceChannelId).toBeNull();
  });

  it("lets a newer move supersede embedded credentials that were not committed yet", async () => {
    const first = handleVoiceEvent({ op: "voice_force_move", d: { channel_id: "ch2", server_id: "srv1", voice: embedded } }, ctx);
    const second = handleVoiceEvent({ op: "voice_force_move", d: {
      channel_id: "ch3", server_id: "srv1", voice: { ...embedded, channel_id: "ch3", url: "wss://newer.test" },
    } }, ctx);
    await Promise.all([first, second]);
    await moved();
    await new Promise(done => setTimeout(done, 0));
    expect(ctx.sendVoiceJoin).toHaveBeenCalledExactlyOnceWith("ch3");
    expect(playJoinSound).toHaveBeenCalledOnce();
    expect(useVoiceStore.getState()).toMatchObject({ currentVoiceChannelId: "ch3", livekitUrl: "wss://newer.test" });
    expect(tokens).not.toHaveBeenCalled();
    expect(send).not.toHaveBeenCalledWith("voice_leave", {});
  });
});

describe("handleVoiceEvent — music_bot_error", () => {
  type MusicBotErrorPayload = WSPayloadMap["music_bot_error"];

  const basePayload: MusicBotErrorPayload = {
    channel_id: "ch1",
    server_id: "srv1",
    track_title: "Song",
    reason: "forbidden",
    failures: 1,
    fatal: false,
  };

  // Sends the event with an arbitrary (possibly off-contract) payload — the
  // wire is untrusted, so the handler must cope with missing/odd fields.
  async function send(d: Partial<Record<keyof MusicBotErrorPayload, unknown>>) {
    await handleVoiceEvent({ op: "music_bot_error", d: d as MusicBotErrorPayload }, ctx);
  }

  function toastMessages(): string[] {
    return addToast.mock.calls.map((call) => String(call[1]));
  }

  beforeEach(() => {
    resetStore();
    addToast.mockClear();
    useVoiceStore.setState({ currentVoiceChannelId: "ch1" });
  });

  it("ignores an event for a different voice channel than the one we're in", async () => {
    await send({ ...basePayload, channel_id: "ch2" });
    expect(addToast).not.toHaveBeenCalled();
  });

  it("ignores the event when we're not in any voice channel", async () => {
    useVoiceStore.setState({ currentVoiceChannelId: null });
    await send(basePayload);
    expect(addToast).not.toHaveBeenCalled();
  });

  it("ignores an event with no channel_id even when we're not in voice (null vs missing)", async () => {
    useVoiceStore.setState({ currentVoiceChannelId: null });
    await send({ ...basePayload, channel_id: undefined });
    expect(addToast).not.toHaveBeenCalled();
  });

  it.each(["forbidden", "bot_check", "stalled"])(
    "maps reason %s to its own music:reason_ key",
    async (reason) => {
      await send({ ...basePayload, reason });
      expect(addToast).toHaveBeenCalledTimes(1);
      const [variant, message, duration] = addToast.mock.calls[0];
      expect(variant).toBe("error");
      expect(duration).toBe(8000);
      expect(message).toContain("music:playbackFailedWithReason");
      expect(message).toContain(`"reason":"music:reason_${reason}"`);
      expect(message).toContain(`"title":"Song"`);
    },
  );

  it.each([
    ["an unknown future code", "something_new"],
    ["a missing reason", undefined],
    ["a key-injection attempt", "../x"],
    ["a non-string reason", 42],
  ])("falls back to music:reason_unknown for %s", async (_label, reason) => {
    await send({ ...basePayload, reason });
    expect(addToast).toHaveBeenCalledTimes(1);
    const message = toastMessages()[0];
    expect(message).toContain(`"reason":"music:reason_unknown"`);
    expect(message).not.toContain("something_new");
    expect(message).not.toContain("../x");
  });

  it.each([
    ["empty", ""],
    ["whitespace-only", "   "],
    ["missing", undefined],
    ["non-string", 42],
  ])("uses music:unknownTrack for a %s track_title", async (_label, track_title) => {
    await send({ ...basePayload, track_title });
    expect(toastMessages()[0]).toContain(`"title":"music:unknownTrack"`);
  });

  it("shows exactly one toast for a non-fatal failure", async () => {
    await send({ ...basePayload, fatal: false, failures: 2 });
    expect(addToast).toHaveBeenCalledTimes(1);
    expect(toastMessages()[0]).not.toContain("music:botStoppedAfterFailures");
  });

  it("adds a second 'bot stopped' toast with the failure count when fatal", async () => {
    await send({ ...basePayload, fatal: true, failures: 3 });
    expect(addToast).toHaveBeenCalledTimes(2);
    expect(toastMessages()[0]).toContain("music:playbackFailedWithReason");
    const [variant, message, duration] = addToast.mock.calls[1];
    expect(variant).toBe("error");
    expect(duration).toBe(10000);
    expect(message).toContain("music:botStoppedAfterFailures");
    expect(message).toContain(`"count":3`);
  });
});

it("watcher cues require applied current events owned by the local streamer and use the dedicated catalog",async()=>{
 const sounds=await import("../../utils/sounds");vi.mocked(sounds.playWatchStartSound).mockClear();vi.mocked(sounds.playWatchStopSound).mockClear();vi.mocked(sounds.playJoinSound).mockClear();const applied=vi.spyOn(useVoiceStore.getState(),"handleScreenShareViewerUpdate").mockReturnValue(true);
 const data={streamer_user_id:"other",viewer_user_id:"viewer",viewer_count:1,action:"join" as const,channel_id:"ch1"};await handleVoiceEvent({op:"screen_share_viewer_update",d:data},ctx);expect(sounds.playWatchStartSound).not.toHaveBeenCalled();applied.mockReturnValueOnce(false);await handleVoiceEvent({op:"screen_share_viewer_update",d:{...data,streamer_user_id:"me"}},ctx);expect(sounds.playWatchStartSound).not.toHaveBeenCalled();await handleVoiceEvent({op:"screen_share_viewer_update",d:{...data,streamer_user_id:"me"}},ctx);expect(sounds.playWatchStartSound).toHaveBeenCalledOnce();await handleVoiceEvent({op:"screen_share_viewer_update",d:{...data,streamer_user_id:"me",action:"leave"}},ctx);expect(sounds.playWatchStopSound).toHaveBeenCalledOnce();expect(sounds.playJoinSound).not.toHaveBeenCalled();applied.mockRestore();
});

 describe("recorded voice event routing", () => {
 beforeEach(() => { resetStore(); vi.clearAllMocks(); useVoiceStore.setState({currentVoiceChannelId: "ch1"}); });
 it("plays stream transitions once, separately from channel membership", async () => {
  const sounds = await import("../../utils/sounds");
  useVoiceStore.setState({voiceStates: {ch1: [{...baseStateUpdate, is_streaming: false}]}});
  for (const streaming of [true, true, false, false]) await handleVoiceEvent({op:"voice_state_update", d:{...baseStateUpdate, action:"update", is_streaming:streaming}},ctx);
  expect(vi.mocked(sounds.playVoiceEventSound).mock.calls).toEqual([["streamStart"],["streamStop"]]);
  expect(sounds.playJoinSound).not.toHaveBeenCalled(); expect(sounds.playLeaveSound).not.toHaveBeenCalled();
 });
 it("does not announce initial sync or an unknown participant update as a stream start", async () => {
  const sounds = await import("../../utils/sounds");
  await handleVoiceEvent({op:"voice_state_update",d:{...baseStateUpdate,action:"update",is_streaming:true}},ctx);
  await handleVoiceEvent({op:"voice_states_sync",d:{states:[{...baseStateUpdate,is_streaming:true}]}},ctx);
  expect(sounds.playVoiceEventSound).not.toHaveBeenCalled();
 });
 it("membership events never emit a second stream cue", async () => {
  const sounds = await import("../../utils/sounds");
  await handleVoiceEvent({op:"voice_state_update",d:{...baseStateUpdate,action:"join",is_streaming:true}},ctx);
  await handleVoiceEvent({op:"voice_state_update",d:{...baseStateUpdate,action:"leave",is_streaming:false}},ctx);
  expect(sounds.playJoinSound).toHaveBeenCalledOnce(); expect(sounds.playLeaveSound).toHaveBeenCalledOnce();
  expect(sounds.playVoiceEventSound).not.toHaveBeenCalled();
 });
 });
