/** Publication names identify one consented capture across encoder republishes.
 * A new picker/capture gets a new UUID; media authorization still belongs to the room. */
const PREFIX = "hichat-screen-v1:";
const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/i;

export function createScreenShareSessionName(): string {
  return `${PREFIX}${crypto.randomUUID()}`;
}

export function screenShareSessionId(name: unknown): string | null {
  if (typeof name !== "string" || !name.startsWith(PREFIX)) return null;
  const id = name.slice(PREFIX.length);
  return UUID.test(id) ? id.toLowerCase() : null;
}

/** Gate presentation as well as subscription while SDK unsubscribe is pending. */
export function matchesScreenShareSession(name: unknown, selected: string | undefined): boolean {
  const session = screenShareSessionId(name);
  return session ? session === selected : selected === undefined;
}

const roomIds = new WeakMap<object, string>();
export function screenShareWatchScope(room: object, scope: readonly unknown[]): string {
  let roomId = roomIds.get(room);
  if (!roomId) { roomId = crypto.randomUUID(); roomIds.set(room, roomId); }
  return JSON.stringify([roomId, ...scope]);
}
