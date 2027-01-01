import { expect, it } from "vitest";
import { createScreenShareSessionName, matchesScreenShareSession, screenShareSessionId, screenShareWatchScope } from "./screenShareSession";

it("creates one strictly versioned UUID per capture and rejects legacy or malformed names", () => {
  const first = createScreenShareSessionName(), second = createScreenShareSessionName();
  expect(first).not.toBe(second);
  expect(screenShareSessionId(first)).toMatch(/^[0-9a-f-]{36}$/);
  for (const name of [null, "screen", "hichat-screen-v2:foo", "hichat-screen-v1:foo", `${first}junk`]) expect(screenShareSessionId(name)).toBeNull();
});

it("binds scope to exact room plus join/key/account identity", () => {
  const room = {}, fields = ["channel", 1, "key", 2, "owner", 3];
  expect(screenShareWatchScope(room, fields)).toBe(screenShareWatchScope(room, [...fields]));
  expect(screenShareWatchScope({}, fields)).not.toBe(screenShareWatchScope(room, fields));
  expect(screenShareWatchScope(room, [...fields, 4])).not.toBe(screenShareWatchScope(room, fields));
});

it("only presents the selected tagged session and preserves unbound legacy playback", () => {
  const name = createScreenShareSessionName(), selected = screenShareSessionId(name)!;
  expect(matchesScreenShareSession(name, selected)).toBe(true);
  expect(matchesScreenShareSession(name, undefined)).toBe(false);
  expect(matchesScreenShareSession(createScreenShareSessionName(), selected)).toBe(false);
  expect(matchesScreenShareSession("legacy", selected)).toBe(false);
  expect(matchesScreenShareSession("legacy", undefined)).toBe(true);
});
