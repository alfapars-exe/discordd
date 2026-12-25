import { contains } from '../client/contains';

type Named = { username: string; display_name?: string | null; nickname?: string | null };

/** What a server calls someone, else what they call themselves. */
export const memberName = (person: Named) =>
  person.nickname || person.display_name || person.username;

export function matches(person: Named, query: string) {
  return [person.nickname, person.display_name, person.username].some((name) =>
    contains(name, query),
  );
}
